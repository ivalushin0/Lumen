pub mod crop;
#[cfg(windows)]
pub mod dxgi;

use crate::config::AmbilightParams;
use crate::zones::{CropBounds, Zone};

#[cfg(windows)]
pub use dxgi::{CaptureFormat, CapturedFrame, DxgiCapturer};

/// Linear Ambilight color pipeline (Black-level floor -> HDR gain -> ACES tonemapping
/// -> Saturation -> Gamma -> Time-independent exponential smoothing).
pub struct ColorSmoother {
    prev: Vec<[f32; 3]>,
}

impl Default for ColorSmoother {
    fn default() -> Self {
        Self::new()
    }
}

impl ColorSmoother {
    pub fn new() -> Self {
        Self { prev: Vec::new() }
    }

    #[cfg(windows)]
    pub fn sample_frame(
        &mut self,
        frame: &CapturedFrame,
        zones: &[Zone],
        params: &AmbilightParams,
        dt: f32,
    ) -> Vec<[u8; 3]> {
        match frame.format {
            CaptureFormat::SdrBgra8 => self.sample_bgra8(
                &frame.data,
                frame.width,
                frame.height,
                frame.stride,
                zones,
                params,
                dt,
            ),
            CaptureFormat::HdrFloat16 => self.sample_hdr_f16(
                &frame.data,
                frame.width,
                frame.height,
                frame.stride,
                zones,
                params,
                dt,
            ),
        }
    }

    #[cfg(windows)]
    pub fn detect_crop(frame: &CapturedFrame) -> Option<CropBounds> {
        match frame.format {
            CaptureFormat::SdrBgra8 => {
                crop::detect_4sided_crop_bgra8(&frame.data, frame.width, frame.height, frame.stride)
            }
            CaptureFormat::HdrFloat16 => {
                // Convert 160x90 f16 downscale to quick 8-bit luma view for 4-sided crop
                let mut tmp = vec![0u8; frame.width * frame.height * 4];
                for y in 0..frame.height {
                    for x in 0..frame.width {
                        let src = y * frame.stride + x * 8;
                        let dst = (y * frame.width + x) * 4;
                        if src + 5 < frame.data.len() {
                            let r = (dxgi::read_f16_channel(&frame.data, src)
                                .clamp(0.0, 1.0)
                                .powf(1.0 / 2.2)
                                * 255.0) as u8;
                            let g = (dxgi::read_f16_channel(&frame.data, src + 2)
                                .clamp(0.0, 1.0)
                                .powf(1.0 / 2.2)
                                * 255.0) as u8;
                            let b = (dxgi::read_f16_channel(&frame.data, src + 4)
                                .clamp(0.0, 1.0)
                                .powf(1.0 / 2.2)
                                * 255.0) as u8;
                            tmp[dst] = b;
                            tmp[dst + 1] = g;
                            tmp[dst + 2] = r;
                        }
                    }
                }
                crop::detect_4sided_crop_bgra8(&tmp, frame.width, frame.height, frame.width * 4)
            }
        }
    }

    #[cfg(windows)]
    fn sample_hdr_f16(
        &mut self,
        data: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        zones: &[Zone],
        params: &AmbilightParams,
        dt: f32,
    ) -> Vec<[u8; 3]> {
        self.sample_generic(zones, params, dt, true, |z| {
            let x1 = ((z[0] * width as f32) as usize).min(width.saturating_sub(1));
            let y1 = ((z[1] * height as f32) as usize).min(height.saturating_sub(1));
            let x2 = ((z[2] * width as f32) as usize).max(x1 + 1).min(width);
            let y2 = ((z[3] * height as f32) as usize).max(y1 + 1).min(height);
            let mut sum = [0.0f32; 3];
            let mut cnt = 0u32;
            let step_x = ((x2 - x1) / 8).max(1);
            let step_y = ((y2 - y1) / 8).max(1);
            let mut y = y1;
            while y < y2 {
                let row = y * stride;
                let mut x = x1;
                while x < x2 {
                    let off = row + x * 8;
                    if off + 5 < data.len() {
                        sum[0] += dxgi::read_f16_channel(data, off);
                        sum[1] += dxgi::read_f16_channel(data, off + 2);
                        sum[2] += dxgi::read_f16_channel(data, off + 4);
                        cnt += 1;
                    }
                    x += step_x;
                }
                y += step_y;
            }
            if cnt > 0 {
                let inv = 1.0 / (cnt as f32);
                [sum[0] * inv, sum[1] * inv, sum[2] * inv]
            } else {
                [0.0; 3]
            }
        })
    }

    pub fn sample_bgra8(
        &mut self,
        data: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        zones: &[Zone],
        params: &AmbilightParams,
        dt: f32,
    ) -> Vec<[u8; 3]> {
        // Sample EVERY pixel in each zone in perceptual sRGB (matching Skydimo / OpenRGB Ambient).
        // Averaging in linear light (pow 2.2) gives a single bright red pixel ~14x the weight of
        // surrounding gray pixels; perceptual sRGB averaging keeps gray areas accurately neutral!
        self.sample_generic(zones, params, dt, false, |z| {
            let x1 = ((z[0] * width as f32) as usize).min(width.saturating_sub(1));
            let y1 = ((z[1] * height as f32) as usize).min(height.saturating_sub(1));
            let x2 = ((z[2] * width as f32) as usize).max(x1 + 1).min(width);
            let y2 = ((z[3] * height as f32) as usize).max(y1 + 1).min(height);
            let mut sum = [0.0f32; 3];
            let mut cnt = 0u32;
            for y in y1..y2 {
                let row = y * stride;
                for x in x1..x2 {
                    let off = row + x * 4;
                    if off + 2 < data.len() {
                        sum[0] += data[off + 2] as f32 / 255.0;
                        sum[1] += data[off + 1] as f32 / 255.0;
                        sum[2] += data[off] as f32 / 255.0;
                        cnt += 1;
                    }
                }
            }
            if cnt > 0 {
                let inv = 1.0 / (cnt as f32);
                [sum[0] * inv, sum[1] * inv, sum[2] * inv]
            } else {
                [0.0; 3]
            }
        })
    }

    fn sample_generic<F>(
        &mut self,
        zones: &[Zone],
        params: &AmbilightParams,
        dt: f32,
        is_hdr: bool,
        mut read_zone: F,
    ) -> Vec<[u8; 3]>
    where
        F: FnMut(&Zone) -> [f32; 3],
    {
        let n = zones.len();
        if self.prev.len() != n {
            self.prev.resize(n, [0.0; 3]);
        }
        if n == 0 {
            return Vec::new();
        }

        let black_thr = params.black_level.clamp(0.0, 0.25);
        let hdr_mult = params.hdr_gain.clamp(0.2, 3.0);
        let gamma_exp = params.gamma.clamp(0.6, 2.8);
        let bri = params.brightness.clamp(0.0, 1.0);

        // 1. Extract raw zone colors and apply HDR tone-mapping + black cutoff BEFORE spatial blur
        // so bright areas NEVER bleed color into adjacent black bars / dark edges!
        let mut raw: Vec<[f32; 3]> = zones.iter().map(&mut read_zone).collect();
        let mut is_black = vec![false; n];
        for (i, c) in raw.iter_mut().enumerate() {
            if is_hdr {
                for ch in c.iter_mut() {
                    let mut v = (*ch * hdr_mult).max(0.0);
                    if params.aces {
                        v = (v * (2.51 * v + 0.03)) / (v * (2.43 * v + 0.59) + 0.14);
                        v = (v / 1.033).clamp(0.0, 1.0);
                    } else {
                        v = v.clamp(0.0, 1.0);
                    }
                    *ch = v.powf(1.0 / 2.2);
                }
            }
            let peak = c[0].max(c[1]).max(c[2]);
            let lum = c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
            if peak <= black_thr || lum <= black_thr * 0.85 {
                *c = [0.0; 3];
                is_black[i] = true;
            } else if black_thr > 1e-6 {
                let scale = ((peak - black_thr) / (1.0 - black_thr).max(0.1)) / peak;
                *c = [c[0] * scale, c[1] * scale, c[2] * scale];
            }
        }

        // 2. Dark-preserving 5-tap circular spatial Gaussian smoothing around the perimeter:
        // black zones stay strictly [0, 0, 0] (no light bleed from bright neighbors).
        if n >= 5 {
            const W: [f32; 5] = [0.12, 0.22, 0.32, 0.22, 0.12];
            let src = raw.clone();
            for i in 0..n {
                if is_black[i] {
                    raw[i] = [0.0; 3];
                    continue;
                }
                let mut acc = [0.0f32; 3];
                let mut wsum = 0.0f32;
                for (k, &w) in W.iter().enumerate() {
                    let idx = (i + n + k - 2) % n;
                    if !is_black[idx] {
                        acc[0] += src[idx][0] * w;
                        acc[1] += src[idx][1] * w;
                        acc[2] += src[idx][2] * w;
                        wsum += w;
                    }
                }
                if wsum > 1e-5 {
                    raw[i] = [acc[0] / wsum, acc[1] / wsum, acc[2] / wsum];
                }
            }
        }

        let alpha = if params.smooth <= 1e-4 {
            1.0
        } else {
            1.0 - params.smooth.clamp(0.0, 0.96).powf((dt * 30.0).max(0.15))
        };

        let mut out = Vec::with_capacity(n);
        for (idx, mut c) in raw.into_iter().enumerate() {
            // Natural saturation + optional perceptual gamma + brightness
            if !is_black[idx] {
                let lum = c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722;
                for ch in &mut c {
                    *ch = (lum + (*ch - lum) * params.saturation).clamp(0.0, 1.0);
                    if (gamma_exp - 1.0).abs() > 0.01 {
                        *ch = ch.powf(gamma_exp);
                    }
                    *ch *= bri;
                }
            }

            // Temporal exponential smoothing (with clean snap-to-zero for black zones)
            let p = &mut self.prev[idx];
            for ch in 0..3 {
                p[ch] = c[ch] * alpha + p[ch] * (1.0 - alpha);
                if p[ch] < 0.008 {
                    p[ch] = 0.0;
                }
            }
            out.push([
                (p[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (p[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (p[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            ]);
        }
        out
    }
}

#[cfg(test)]
mod black_tests {
    use super::*;

    #[test]
    fn black_zones_stay_pure_black_without_neighbor_bleed() {
        // 100x50 BGRA8 frame: left & right 30% are dark YouTube gray (RGB 14,14,14), center is bright sky blue (120,210,255)
        let (w, h) = (100usize, 50usize);
        let mut data = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let off = (y * w + x) * 4;
                if x < 30 || x >= 70 {
                    data[off] = 14;
                    data[off + 1] = 14;
                    data[off + 2] = 14;
                } else {
                    data[off] = 255;
                    data[off + 1] = 210;
                    data[off + 2] = 120;
                }
                data[off + 3] = 255;
            }
        }
        let zones: Vec<Zone> = vec![
            [0.0, 0.2, 0.1, 0.8],   // black left
            [0.05, 0.2, 0.15, 0.8], // black left
            [0.4, 0.2, 0.6, 0.8],   // bright center
            [0.45, 0.2, 0.65, 0.8], // bright center
            [0.85, 0.2, 0.95, 0.8], // black right
            [0.9, 0.2, 1.0, 0.8],   // black right
        ];
        let mut params = AmbilightParams::default();
        params.smooth = 0.0;
        let mut sm = ColorSmoother::new();
        let out = sm.sample_bgra8(&data, w, h, w * 4, &zones, &params, 0.033);
        assert_eq!(out[0], [0, 0, 0]);
        assert_eq!(out[1], [0, 0, 0]);
        assert!(out[2][2] > 180, "center sky must remain bright blue");
        assert_eq!(out[4], [0, 0, 0]);
        assert_eq!(out[5], [0, 0, 0]);
    }
}

#[cfg(all(test, windows))]
mod bench_tests {
    use super::*;
    use crate::config::{ColorOrder, ZoneGeometry};
    use crate::protocol::build_skydimo_pro_frame;
    use crate::zones::build_zones;
    use std::time::Instant;

    /// Real-hardware gaming load test: runs 200 live DXGI GPU-downscale frames +
    /// 4-sided auto-crop + 95-LED color pipeline + Skydimo packet encoding.
    #[test]
    #[ignore]
    fn bench_gaming_load() {
        let mut cap = DxgiCapturer::new().expect("DXGI init failed");
        let geom = ZoneGeometry::default();
        let params = AmbilightParams::default();
        let mut smoother = ColorSmoother::new();
        let mut crop = CropBounds::default();
        let mut zones = build_zones(&geom, crop);

        let mut gpu_us = Vec::with_capacity(200);
        let mut cpu_us = Vec::with_capacity(200);
        let mut captured_count = 0usize;
        let bench_start = Instant::now();

        for i in 0..200 {
            if let Ok(Some(frame)) = cap.acquire_frame(16) {
                captured_count += 1;
                gpu_us.push(frame.gpu_copy_us);
                let t_cpu = Instant::now();
                if i % 10 == 0 {
                    if let Some(new_crop) = ColorSmoother::detect_crop(&frame) {
                        if new_crop != crop {
                            crop = new_crop;
                            zones = build_zones(&geom, crop);
                        }
                    }
                }
                let rgb = smoother.sample_frame(&frame, &zones, &params, 1.0 / 60.0);
                let pkt = build_skydimo_pro_frame(&rgb, ColorOrder::Rgb, [1.0, 0.94, 0.88]);
                std::hint::black_box(pkt);
                cpu_us.push(t_cpu.elapsed().as_micros());
            }
        }

        let total_ms = bench_start.elapsed().as_secs_f64() * 1000.0;
        gpu_us.sort_unstable();
        cpu_us.sort_unstable();
        if !cpu_us.is_empty() {
            let gpu_avg = (gpu_us.iter().sum::<u128>() as f64) / (gpu_us.len() as f64) / 1000.0;
            let gpu_p95 = gpu_us[(gpu_us.len() * 95 / 100).min(gpu_us.len() - 1)] as f64 / 1000.0;
            let cpu_avg = (cpu_us.iter().sum::<u128>() as f64) / (cpu_us.len() as f64) / 1000.0;
            let cpu_p95 = cpu_us[(cpu_us.len() * 95 / 100).min(cpu_us.len() - 1)] as f64 / 1000.0;
            println!(
                "GAMING_BENCH: format={:?} live_frames={} gpu_downscale_avg={:.3}ms (p95={:.3}ms) cpu_pipeline_avg={:.3}ms (p95={:.3}ms) total_work_avg={:.3}ms wall={:.1}ms",
                cap.format(), captured_count, gpu_avg, gpu_p95, cpu_avg, cpu_p95, gpu_avg + cpu_avg, total_ms
            );
            assert!(gpu_avg + cpu_avg < 3.0, "Total processing time too high for gaming: {:.3}ms", gpu_avg + cpu_avg);
        } else {
            println!("GAMING_BENCH: desktop static (0 redraws) in {total_ms:.1}ms");
        }
    }

    /// Live end-to-end calibration & hardware diagnostic test:
    /// verifies live DXGI capture -> 138 zones -> 4-side color averages + ASRock HID probe.
    #[test]
    #[ignore]
    fn verify_live_calibration() {
        let mut cap = DxgiCapturer::new().expect("DXGI init failed");
        let geom = ZoneGeometry::default();
        let params = AmbilightParams::default();
        let mut smoother = ColorSmoother::new();
        let zones = build_zones(&geom, CropBounds::default());
        assert_eq!(zones.len(), 138);

        let mut got_frame = false;
        for _ in 0..30 {
            if let Ok(Some(frame)) = cap.acquire_frame(30) {
                let rgb = smoother.sample_frame(&frame, &zones, &params, 1.0 / 30.0);
                assert_eq!(rgb.len(), 138);
                let avg = |slice: &[[u8; 3]]| -> [u8; 3] {
                    let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
                    for p in slice { r += p[0] as u64; g += p[1] as u64; b += p[2] as u64; }
                    let n = slice.len().max(1) as u64;
                    [(r / n) as u8, (g / n) as u8, (b / n) as u8]
                };
                // Default BL + CCW: Bottom(0..44), Right(44..69), Top(69..113), Left(113..138)
                println!(
                    "LIVE_CALIBRATION: format={:?} Bottom={:?} Right={:?} Top={:?} Left={:?}",
                    frame.format,
                    avg(&rgb[0..44]),
                    avg(&rgb[44..69]),
                    avg(&rgb[69..113]),
                    avg(&rgb[113..138])
                );
                got_frame = true;
                break;
            }
        }
        println!("LIVE_CALIBRATION: dxgi_captured={got_frame}");

        match crate::protocol::AsrockPolychrome::connect() {
            Ok(_) => println!("LIVE_CALIBRATION: ASRock Polychrome USB (26CE:01A2) = CONNECTED"),
            Err(e) => println!("LIVE_CALIBRATION: ASRock Polychrome USB = {e}"),
        }
    }
}
