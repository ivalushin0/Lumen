//! Real-time Windows WASAPI Loopback audio capture for music-reactive RGB effects.
//! Captures system playback audio (Spotify, YouTube, games, etc.) with zero microphone access,
//! computes a 16-band logarithmic spectrum (55 Hz .. 12 kHz) with AGC, and never blocks the LED thread.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

pub struct AudioSpectrum {
    bands: Arc<Mutex<[f32; 16]>>,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl AudioSpectrum {
    pub fn start() -> Self {
        let bands = Arc::new(Mutex::new([0.0f32; 16]));
        let active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        {
            let b_clone = bands.clone();
            let a_clone = active.clone();
            let s_clone = stop.clone();
            std::thread::spawn(move || {
                win_impl::capture_loop(b_clone, a_clone, s_clone);
            });
        }
        Self { bands, active, stop }
    }

    pub fn set_active(&self, enabled: bool) {
        self.active.store(enabled, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> [f32; 16] {
        self.bands.lock().map(|g| *g).unwrap_or([0.0; 16])
    }
}

impl Drop for AudioSpectrum {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(windows)]
mod win_impl {
    use std::f32::consts::TAU;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    use std::time::Duration;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
        WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };

    // 16 logarithmically spaced center frequencies from sub-bass (55 Hz) to air (11 kHz)
    const BAND_FREQS: [f32; 16] = [
        55.0, 85.0, 130.0, 195.0, 290.0, 420.0, 620.0, 900.0, 1300.0, 1900.0, 2750.0, 3900.0,
        5400.0, 7200.0, 9200.0, 11500.0,
    ];

    pub fn capture_loop(
        bands_out: Arc<Mutex<[f32; 16]>>,
        active: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
    ) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            while !stop.load(Ordering::Relaxed) {
                if !active.load(Ordering::Relaxed) {
                    if let Ok(mut g) = bands_out.lock() {
                        *g = [0.0; 16];
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                if let Err(_e) = run_session(&bands_out, &active, &stop) {
                    if let Ok(mut g) = bands_out.lock() {
                        *g = [0.0; 16];
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            CoUninitialize();
        }
    }

    unsafe fn run_session(
        bands_out: &Arc<Mutex<[f32; 16]>>,
        active: &Arc<AtomicBool>,
        stop: &Arc<AtomicBool>,
    ) -> Result<(), String> {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate IAudioClient: {e}"))?;

        let mix_ptr: *mut WAVEFORMATEX = client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat: {e}"))?;
        let fmt = *mix_ptr;
        let sample_rate = fmt.nSamplesPerSec.max(8000) as f32;
        let channels = fmt.nChannels.max(1) as usize;
        let bits = fmt.wBitsPerSample;
        let is_float = fmt.wFormatTag == 3 || fmt.wFormatTag == 0xFFFE;

        // 40ms shared loopback buffer (in 100ns units)
        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            400_000,
            0,
            mix_ptr,
            None,
        );
        CoTaskMemFree(Some(mix_ptr as *const _));
        init_res.map_err(|e| format!("IAudioClient::Initialize: {e}"))?;

        let capture: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| format!("GetService IAudioCaptureClient: {e}"))?;
        client
            .Start()
            .map_err(|e| format!("IAudioClient::Start: {e}"))?;

        const WIN: usize = 512;
        let mut ring = [0.0f32; WIN];
        let mut ring_pos = 0usize;
        let mut smoothed = [0.0f32; 16];
        let mut agc_peak = 0.08f32;

        // Precompute Hann window and Goertzel coefficients
        let mut hann = [0.0f32; WIN];
        for (i, h) in hann.iter_mut().enumerate() {
            *h = 0.5 * (1.0 - (TAU * i as f32 / (WIN as f32 - 1.0)).cos());
        }
        let mut coeff = [0.0f32; 16];
        for (b, &freq) in BAND_FREQS.iter().enumerate() {
            let k = (freq * WIN as f32 / sample_rate).clamp(1.0, (WIN / 2 - 1) as f32);
            coeff[b] = 2.0 * (TAU * k / WIN as f32).cos();
        }

        while !stop.load(Ordering::Relaxed) && active.load(Ordering::Relaxed) {
            let mut got_audio = false;
            loop {
                let pkt_len = capture
                    .GetNextPacketSize()
                    .map_err(|e| format!("GetNextPacketSize: {e}"))?;
                if pkt_len == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .map_err(|e| format!("GetBuffer: {e}"))?;

                let silent = (flags & 0x2) != 0; // AUDCLNT_BUFFERFLAGS_SILENT
                if !silent && !data_ptr.is_null() && num_frames > 0 {
                    got_audio = true;
                    let frames = num_frames as usize;
                    if is_float && bits == 32 {
                        let floats =
                            std::slice::from_raw_parts(data_ptr as *const f32, frames * channels);
                        for f in 0..frames {
                            let mut sum = 0.0f32;
                            for c in 0..channels {
                                sum += floats[f * channels + c];
                            }
                            ring[ring_pos] = sum / channels as f32;
                            ring_pos = (ring_pos + 1) % WIN;
                        }
                    } else if bits == 16 {
                        let shorts =
                            std::slice::from_raw_parts(data_ptr as *const i16, frames * channels);
                        for f in 0..frames {
                            let mut sum = 0.0f32;
                            for c in 0..channels {
                                sum += shorts[f * channels + c] as f32 / 32768.0;
                            }
                            ring[ring_pos] = sum / channels as f32;
                            ring_pos = (ring_pos + 1) % WIN;
                        }
                    }
                }
                let _ = capture.ReleaseBuffer(num_frames);
            }

            if got_audio {
                // Compute 16-band Goertzel magnitudes
                let mut raw = [0.0f32; 16];
                let mut frame_max = 0.0f32;
                for (b, &c) in coeff.iter().enumerate() {
                    let (mut q1, mut q2) = (0.0f32, 0.0f32);
                    for i in 0..WIN {
                        let s = ring[(ring_pos + i) % WIN] * hann[i];
                        let q0 = c * q1 - q2 + s;
                        q2 = q1;
                        q1 = q0;
                    }
                    let power = (q1 * q1 + q2 * q2 - c * q1 * q2).max(0.0);
                    // Perceptual tilt so highs aren't drowned by bass
                    let tilt = 1.0 + (b as f32 * 0.14);
                    let mag = (power.sqrt() / (WIN as f32 * 0.25)) * tilt;
                    raw[b] = mag;
                    if mag > frame_max {
                        frame_max = mag;
                    }
                }

                // Smooth AGC (fast attack, slow release)
                if frame_max > agc_peak {
                    agc_peak = agc_peak * 0.7 + frame_max * 0.3;
                } else {
                    agc_peak = (agc_peak * 0.992).max(0.04);
                }

                for b in 0..16 {
                    let norm = (raw[b] / agc_peak).clamp(0.0, 1.0).powf(0.85);
                    if norm > smoothed[b] {
                        smoothed[b] = smoothed[b] * 0.35 + norm * 0.65; // snappy attack
                    } else {
                        smoothed[b] = smoothed[b] * 0.82 + norm * 0.18; // smooth decay
                    }
                }
            } else {
                // Smooth decay to zero during silence
                for v in &mut smoothed {
                    *v *= 0.85;
                    if *v < 0.005 {
                        *v = 0.0;
                    }
                }
            }

            if let Ok(mut g) = bands_out.lock() {
                *g = smoothed;
            }
            std::thread::sleep(Duration::from_millis(14));
        }

        let _ = client.Stop();
        Ok(())
    }
}
