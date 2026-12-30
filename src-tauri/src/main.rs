#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use lumen_core::audio::AudioSpectrum;
use lumen_core::capture::{ColorSmoother, DxgiCapturer};
use lumen_core::config::{load_config, save_config, AppConfig};
use lumen_core::effects::{self, EffectMeta};
use lumen_core::openrgb::{OpenRgbClient, OpenRgbDevice};
use lumen_core::protocol::{
    self, AsrockPolychrome, EneDramRgb, GigabyteGpuRgb, LedConnection, SerialPortInfo,
};
use lumen_core::zones::{build_zones, CropBounds};
use parking_lot::Mutex;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, State};

#[derive(Debug, Clone, Serialize)]
struct EngineStatus {
    connected: bool,
    port: Option<String>,
    protocol: String,
    device_id: Option<String>,
    last_error: Option<String>,
    asrock_connected: bool,
    openrgb_connected: bool,
    openrgb_devices: Vec<OpenRgbDevice>,
}

struct SharedEngine {
    config: AppConfig,
    config_path: PathBuf,
    status: EngineStatus,
    test_led_until: Option<Instant>,
    /// Live calibration beacon: when `Some(idx)`, lights LED `idx` bright white
    /// so the user can visually locate corners & strip end through a diffuser.
    beacon_led: Option<usize>,
    /// 4-color side verification mode: Top=Blue, Right=Green, Bottom=Yellow, Left=Red.
    side_test_active: bool,
    /// Latest RGB frame actually sent to the strip, for real-time UI preview.
    latest_rgb: Vec<[u8; 3]>,
    /// Live WASAPI audio peak level (0.0..1.0) so music previews stay calm in silence.
    latest_audio_level: f32,
}

struct AppState {
    shared: Arc<Mutex<SharedEngine>>,
    stop_flag: Arc<AtomicBool>,
}

#[derive(Serialize)]
struct UiStatePayload {
    app_version: &'static str,
    config: AppConfig,
    status: EngineStatus,
    effects: &'static [EffectMeta],
    ports: Vec<SerialPortInfo>,
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Lumen").join("config.json")
}

/// Configure Windows autostart via HKCU\...\Run without spawning any visible console window.
#[cfg(windows)]
fn apply_autostart(enabled: bool) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let val = format!("\"{}\" --minimized", exe.display());
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.creation_flags(CREATE_NO_WINDOW);
    if enabled {
        cmd.args([
            "add",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "Lumen",
            "/t",
            "REG_SZ",
            "/d",
            &val,
            "/f",
        ]);
    } else {
        cmd.args([
            "delete",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "Lumen",
            "/f",
        ]);
    }
    let _ = cmd.output();
}

#[cfg(not(windows))]
fn apply_autostart(_enabled: bool) {}

#[tauri::command]
fn get_state(state: State<'_, AppState>) -> UiStatePayload {
    let guard = state.shared.lock();
    UiStatePayload {
        app_version: env!("CARGO_PKG_VERSION"),
        config: guard.config.clone(),
        status: guard.status.clone(),
        effects: effects::catalog(),
        ports: protocol::list_serial_ports(),
    }
}

#[tauri::command]
fn list_ports() -> Vec<SerialPortInfo> {
    protocol::list_serial_ports()
}

/// Generates the unified 32x32 Lumen rounded-square star (`✦`) icon:
/// vibrant blue-violet gradient when ON, clean matte gray when OFF.
fn make_tray_icon(active: bool) -> Image<'static> {
    const S: u32 = 32;
    let mut rgba = vec![0u8; (S * S * 4) as usize];
    let c = (S as f32 - 1.0) * 0.5;
    let half = 13.5f32;
    let rad = 6.0f32;

    for y in 0..S {
        for x in 0..S {
            let px = (x as f32 - c).abs();
            let py = (y as f32 - c).abs();
            // Signed distance to rounded square
            let qx = (px - (half - rad)).max(0.0);
            let qy = (py - (half - rad)).max(0.0);
            let sd = (qx * qx + qy * qy).sqrt() - rad;

            let off = ((y * S + x) * 4) as usize;
            if sd <= 0.8 {
                let aa = (0.8 - sd).clamp(0.0, 1.0);
                // 4-point star `✦` using astroid curve: |dx|^0.65 + |dy|^0.65 <= R^0.65
                let star_d = px.powf(0.65) + py.powf(0.65);
                let is_star = star_d <= 8.2f32.powf(0.65);

                let (r, g, b) = if is_star {
                    if active { (255, 255, 255) } else { (225, 228, 236) }
                } else if active {
                    let t = ((x + y) as f32 / (2.0 * S as f32)).clamp(0.0, 1.0);
                    (
                        (59.0 + (139.0 - 59.0) * t) as u8,
                        (130.0 + (92.0 - 130.0) * t) as u8,
                        (246.0 + (246.0 - 246.0) * t) as u8,
                    )
                } else {
                    (92, 96, 108)
                };
                rgba[off] = r;
                rgba[off + 1] = g;
                rgba[off + 2] = b;
                rgba[off + 3] = (aa * 255.0).round() as u8;
            }
        }
    }
    Image::new_owned(rgba, S, S)
}

fn update_tray_icon(app: &AppHandle, active: bool) {
    let icon = make_tray_icon(active);
    if let Some(tray) = app.tray_by_id("lumen-tray") {
        let _ = tray.set_icon(Some(icon.clone()));
        let tip = if active {
            "Lumen — Подсветка ВКЛ"
        } else {
            "Lumen — Подсветка ВЫКЛ"
        };
        let _ = tray.set_tooltip(Some(tip));
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_icon(icon);
    }
}

#[tauri::command]
fn set_tandem_power(app: AppHandle, state: State<'_, AppState>, on: bool) -> Result<(), String> {
    let mut guard = state.shared.lock();
    guard.config.tandem_on = on;
    guard.config.monitor_on = on;
    guard.config.asrock_on = on;
    guard.config.gpu_on = on;
    if !guard.config.safe_mode_ignore_ram {
        guard.config.ram_on = on;
    }
    let res = save_config(&guard.config_path, &guard.config).map_err(|e| e.to_string());
    drop(guard);
    update_tray_icon(&app, on);
    res
}

#[tauri::command]
fn set_device_power(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    on: bool,
) -> Result<(), String> {
    let mut guard = state.shared.lock();
    match device_id.as_str() {
        "h205" => guard.config.monitor_on = on,
        "mobo" => guard.config.asrock_on = on,
        "gpu" => guard.config.gpu_on = on,
        "ram" => {
            if !guard.config.safe_mode_ignore_ram {
                guard.config.ram_on = on;
            }
        }
        _ => {}
    }
    let any_on = guard.config.monitor_on
        || guard.config.asrock_on
        || guard.config.gpu_on
        || guard.config.ram_on;
    guard.config.tandem_on = any_on;
    let res = save_config(&guard.config_path, &guard.config).map_err(|e| e.to_string());
    drop(guard);
    update_tray_icon(&app, any_on);
    res
}

#[tauri::command]
fn set_effect(app: AppHandle, state: State<'_, AppState>, effect_id: String) -> Result<(), String> {
    let mut guard = state.shared.lock();
    guard.config.tandem_effect = effect_id.clone();
    guard.config.monitor_effect = effect_id.clone();
    guard.config.asrock_effect = effect_id.clone();
    guard.config.gpu_effect = effect_id.clone();
    guard.config.ram_effect = effect_id;
    guard.config.tandem_on = true;
    let res = save_config(&guard.config_path, &guard.config).map_err(|e| e.to_string());
    drop(guard);
    update_tray_icon(&app, true);
    res
}

#[tauri::command]
fn set_device_effect(
    state: State<'_, AppState>,
    device_id: String,
    effect_id: String,
) -> Result<(), String> {
    let mut guard = state.shared.lock();
    match device_id.as_str() {
        "h205" => guard.config.monitor_effect = effect_id,
        "mobo" => guard.config.asrock_effect = effect_id,
        "gpu" => guard.config.gpu_effect = effect_id,
        "ram" => guard.config.ram_effect = effect_id,
        _ => return Ok(()),
    }
    save_config(&guard.config_path, &guard.config).map_err(|e| e.to_string())
}

#[tauri::command]
fn set_brightness(state: State<'_, AppState>, brightness: f32) -> Result<(), String> {
    let mut guard = state.shared.lock();
    let b = brightness.clamp(0.05, 1.0);
    guard.config.effect_params.ambilight.brightness = b;
    guard.config.effect_params.brightness = b;
    save_config(&guard.config_path, &guard.config).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_main_window(app: AppHandle) {
    show_main_window(&app);
}

#[derive(Serialize)]
struct UpdateInfo {
    current_version: String,
    latest_version: String,
    has_update: bool,
    release_url: String,
    download_url: Option<String>,
    notes: String,
}

fn parse_ver(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches('v');
    let mut parts = clean.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

#[tauri::command]
fn check_github_update() -> Result<UpdateInfo, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let out = std::process::Command::new("curl.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "-sSL",
                "--max-time",
                "10",
                "-H",
                "User-Agent: Lumen-Updater",
                "-H",
                "Accept: application/vnd.github+json",
                "https://api.github.com/repos/ivalushin0/Lumen/releases/latest",
            ])
            .output()
            .map_err(|e| format!("Не удалось запустить curl.exe: {e}"))?;

        if !out.status.success() {
            return Err("Не удалось подключиться к GitHub API".into());
        }
        let body: serde_json::Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("Ошибка разбора ответа GitHub: {e}"))?;

        let tag = body
            .get("tag_name")
            .and_then(|v| v.as_str())
            .ok_or("Релизы на GitHub не найдены")?;
        let current = env!("CARGO_PKG_VERSION").to_string();
        let latest = tag.trim_start_matches('v').to_string();
        let has_update = parse_ver(&latest) > parse_ver(&current);
        let release_url = body
            .get("html_url")
            .and_then(|v| v.as_str())
            .unwrap_or("https://github.com/ivalushin0/Lumen/releases")
            .to_string();
        let notes = body
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(400)
            .collect();
        let download_url = body
            .get("assets")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter().find_map(|a| {
                    let name = a.get("name")?.as_str()?;
                    if name.eq_ignore_ascii_case("lumen.exe") {
                        a.get("browser_download_url")?.as_str().map(String::from)
                    } else {
                        None
                    }
                })
            });

        Ok(UpdateInfo {
            current_version: current,
            latest_version: latest,
            has_update,
            release_url,
            download_url,
            notes,
        })
    }
    #[cfg(not(windows))]
    Err("Только для Windows".into())
}

#[tauri::command]
fn install_github_update(
    app: AppHandle,
    state: State<'_, AppState>,
    download_url: String,
) -> Result<(), String> {
    if !download_url.starts_with("https://github.com/ivalushin0/Lumen/releases/download/") {
        return Err("Недопустимый URL обновления".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let cur_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let tmp_exe = std::env::temp_dir().join("lumen_update_new.exe");

        let out = std::process::Command::new("curl.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "-sSL",
                "--max-time",
                "90",
                "-o",
                &tmp_exe.to_string_lossy(),
                &download_url,
            ])
            .output()
            .map_err(|e| format!("Ошибка загрузки обновления: {e}"))?;
        if !out.status.success() {
            return Err("Не удалось скачать новую версию с GitHub".into());
        }
        let bytes = std::fs::read(&tmp_exe).map_err(|e| format!("read tmp: {e}"))?;
        if bytes.len() < 500_000 || !bytes.starts_with(b"MZ") {
            let _ = std::fs::remove_file(&tmp_exe);
            return Err("Скачанный файл повреждён".into());
        }

        let ps_script = format!(
            "Start-Sleep -Seconds 1; for($i=0;$i -lt 20;$i++){{ try {{ Copy-Item -Path '{}' -Destination '{}' -Force; Remove-Item -Path '{}' -Force -ErrorAction SilentlyContinue; Start-Process -FilePath '{}'; break }} catch {{ Start-Sleep -Milliseconds 300 }} }}",
            tmp_exe.display(),
            cur_exe.display(),
            tmp_exe.display(),
            cur_exe.display()
        );
        let _ = std::process::Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_script])
            .spawn();

        // Persist current config + backup before exiting for update so zero settings are ever lost
        {
            let guard = state.shared.lock();
            let _ = save_config(&guard.config_path, &guard.config);
        }
        state.stop_flag.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(200));
        app.exit(0);
        Ok(())
    }
    #[cfg(not(windows))]
    Err("Только для Windows".into())
}

#[tauri::command]
fn quit_app(app: AppHandle, state: State<'_, AppState>) {
    state.stop_flag.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(240));
    app.exit(0);
}

#[tauri::command]
fn update_config(state: State<'_, AppState>, config: AppConfig) -> Result<(), String> {
    let mut guard = state.shared.lock();
    let autostart_changed = guard.config.autostart != config.autostart;
    guard.config = config;
    if autostart_changed {
        apply_autostart(guard.config.autostart);
    }
    save_config(&guard.config_path, &guard.config).map_err(|e| e.to_string())
}

#[tauri::command]
fn test_led_one(state: State<'_, AppState>) {
    let mut guard = state.shared.lock();
    guard.test_led_until = Some(Instant::now() + Duration::from_secs(3));
}

#[tauri::command]
fn set_beacon_led(state: State<'_, AppState>, index: Option<usize>) {
    let mut guard = state.shared.lock();
    guard.beacon_led = index;
    if index.is_some() {
        guard.side_test_active = false;
    }
}

#[tauri::command]
fn set_side_test(state: State<'_, AppState>, enabled: bool) {
    let mut guard = state.shared.lock();
    guard.side_test_active = enabled;
    if enabled {
        guard.beacon_led = None;
    }
}

#[tauri::command]
fn get_live_frame(state: State<'_, AppState>) -> Vec<[u8; 3]> {
    state.shared.lock().latest_rgb.clone()
}

#[tauri::command]
fn get_audio_level(state: State<'_, AppState>) -> f32 {
    state.shared.lock().latest_audio_level
}

fn build_side_test_frame(geom: &lumen_core::config::ZoneGeometry) -> Vec<[u8; 3]> {
    use lumen_core::config::StartCorner;
    let top = vec![[50, 140, 255]; geom.leds_top as usize];    // Blue
    let right = vec![[40, 220, 110]; geom.leds_right as usize]; // Green
    let bot = vec![[255, 200, 30]; geom.leds_bottom as usize];  // Yellow
    let left = vec![[255, 55, 55]; geom.leds_left as usize];    // Red

    let ordered = if geom.clockwise {
        match geom.start_corner {
            StartCorner::Tl => [top, right, bot, left],
            StartCorner::Tr => [right, bot, left, top],
            StartCorner::Br => [bot, left, top, right],
            StartCorner::Bl => [left, top, right, bot],
        }
    } else {
        match geom.start_corner {
            StartCorner::Tr => [top, left, bot, right],
            StartCorner::Tl => [left, bot, right, top],
            StartCorner::Bl => [bot, right, top, left],
            StartCorner::Br => [right, top, left, bot],
        }
    };

    let mut out = Vec::with_capacity(geom.total_leds());
    for side in ordered {
        out.extend(side);
    }
    out
}

fn spawn_led_worker(shared: Arc<Mutex<SharedEngine>>, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        // Run LED worker at BELOW_NORMAL priority so games (Dota 2, etc.) always get 100% CPU priority.
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            extern "system" {
                fn GetCurrentThread() -> *mut std::ffi::c_void;
                fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
            }
            unsafe {
                const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
        }
        let audio = AudioSpectrum::start();
        let mut conn: Option<LedConnection> = None;
        let mut dxgi: Option<DxgiCapturer> = None;
        let mut asrock: Option<AsrockPolychrome> = None;
        let mut gpu: Option<GigabyteGpuRgb> = None;
        let mut ene_dram: Option<EneDramRgb> = None;
        let mut last_asrock_probe = Instant::now() - Duration::from_secs(10);
        let mut last_asrock_send = Instant::now() - Duration::from_secs(1);
        let mut last_gpu_probe = Instant::now() - Duration::from_secs(10);
        let mut last_gpu_send = Instant::now() - Duration::from_secs(1);
        let mut last_ram_probe = Instant::now() - Duration::from_secs(10);
        let mut last_ram_send = Instant::now() - Duration::from_secs(1);
        let mut openrgb: Option<OpenRgbClient> = None;
        let mut last_orgb_probe = Instant::now() - Duration::from_secs(10);
        let mut smoother = ColorSmoother::new();
        let mut crop = CropBounds::default();
        let mut frame_idx: u64 = 0;
        let mut last_frame: Vec<[u8; 3]> = Vec::new();
        let mut last_tick = Instant::now();
        let start = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            let iter_start = Instant::now();
            let audio_bands = audio.snapshot();
            let (cfg, test_active, beacon_led, side_test) = {
                let g = shared.lock();
                let test = g
                    .test_led_until
                    .map(|until| Instant::now() < until)
                    .unwrap_or(false);
                (g.config.clone(), test, g.beacon_led, g.side_test_active)
            };

            let n_leds = cfg.strip.geometry.total_leds().max(1);
            // Physical serial wire pacing prevents CH340 TX buffer queueing (the #1 cause of lag!):
            // At 115200 baud, 1 byte = 10 bits -> 11520 bytes/s -> 420 bytes (138 LEDs) = ~36.5ms.
            let target_ms = (1000 / cfg.strip.fps.clamp(20, 120)) as u64;
            let baud_bps: u64 = match conn.as_ref().map(|c| c.active_protocol) {
                Some(lumen_core::config::ProtocolMode::SkydimoPro) => 1_000_000,
                Some(lumen_core::config::ProtocolMode::AdalightRgbw) => 500_000,
                _ => 115_200,
            };
            let wire_ms = (((6 + n_leds * 3) as u64) * 10_000 / baud_bps) + 3;
            let frame_period = Duration::from_millis(target_ms.max(wire_ms));

            let ram_active = !cfg.safe_mode_ignore_ram && cfg.ram_on;
            let monitor_active = cfg.monitor_on || test_active || beacon_led.is_some() || side_test;
            let any_active = monitor_active || cfg.asrock_on || cfg.gpu_on || ram_active;

            // Only run WASAPI audio capture when at least one active device uses a music effect (0% CPU otherwise!)
            let is_music = |fx: &str| matches!(fx, "music_spec" | "music_hybrid" | "music_bass");
            let need_audio = (cfg.monitor_on && is_music(&cfg.monitor_effect))
                || (cfg.asrock_on && is_music(&cfg.asrock_effect))
                || (cfg.gpu_on && is_music(&cfg.gpu_effect))
                || (ram_active && is_music(&cfg.ram_effect));
            audio.set_active(need_audio);

            let audio_peak = if need_audio {
                audio_bands.iter().copied().fold(0.0f32, f32::max)
            } else {
                0.0
            };
            shared.lock().latest_audio_level = audio_peak;

            if !any_active {
                if let Some(mut c) = conn.take() {
                    c.fade_out(&last_frame, cfg.strip.color_order, cfg.strip.rgb_bal);
                }
                if let Some(asr) = asrock.as_mut() {
                    let _ = asr.set_all_zones([0, 0, 0]);
                }
                if let Some(g) = gpu.as_mut() {
                    let _ = g.set_color([0, 0, 0]);
                }
                if let Some(ram) = ene_dram.as_mut() {
                    if !cfg.safe_mode_ignore_ram {
                        let _ = ram.set_color([0, 0, 0]);
                    }
                }
                dxgi = None;
                last_frame.clear();
                {
                    let mut g = shared.lock();
                    g.status.connected = false;
                    g.latest_rgb.clear();
                }
                std::thread::sleep(Duration::from_millis(120));
                continue;
            }

            if !monitor_active {
                if let Some(mut c) = conn.take() {
                    c.fade_out(&last_frame, cfg.strip.color_order, cfg.strip.rgb_bal);
                }
                shared.lock().status.connected = false;
            } else if conn.is_none() {
                match LedConnection::connect(&cfg.strip.port, cfg.strip.protocol) {
                    Ok(c) => {
                        let mut g = shared.lock();
                        g.status.connected = true;
                        g.status.port = Some(c.port_name.clone());
                        g.status.protocol = format!("{:?}", c.active_protocol);
                        g.status.device_id = c.device_id.clone();
                        g.status.last_error = None;
                        conn = Some(c);
                    }
                    Err(err) => {
                        let mut g = shared.lock();
                        g.status.connected = false;
                        g.status.last_error = Some(err);
                        std::thread::sleep(Duration::from_millis(1200));
                        continue;
                    }
                }
            }

            let dt = last_tick.elapsed().as_secs_f32().clamp(0.001, 0.25);
            last_tick = Instant::now();
            frame_idx = frame_idx.wrapping_add(1);

            let is_screen_mode = matches!(
                cfg.monitor_effect.as_str(),
                "screen_hdr" | "cinema" | "esports" | "music_hybrid"
            );

            let frame = if side_test {
                build_side_test_frame(&cfg.strip.geometry)
            } else if let Some(b_idx) = beacon_led {
                // Light a 150-LED probe buffer so the user can find the exact strip end even if total_leds is smaller
                let probe_len = n_leds.max(b_idx + 1).min(200);
                let mut f = vec![[12u8, 16, 28]; probe_len];
                if b_idx < probe_len {
                    f[b_idx] = [255, 255, 255];
                    if b_idx > 0 {
                        f[b_idx - 1] = [90, 160, 255];
                    }
                    if b_idx + 1 < probe_len {
                        f[b_idx + 1] = [90, 160, 255];
                    }
                }
                f
            } else if test_active {
                let mut f = vec![[0u8; 3]; n_leds];
                f[0] = [255, 255, 255];
                if n_leds > 1 {
                    f[1] = [56, 229, 154];
                }
                f
            } else if is_screen_mode {
                if dxgi.is_none() {
                    dxgi = DxgiCapturer::new().ok();
                }
                let mut captured_rgb: Option<Vec<[u8; 3]>> = None;
                if let Some(cap) = dxgi.as_mut() {
                    if let Ok(Some(cap_frame)) = cap.acquire_frame(16) {
                        let use_crop = cfg.effect_params.ambilight.auto_crop
                            || cfg.monitor_effect == "cinema";
                        if use_crop && frame_idx % 12 == 0 {
                            if let Some(new_crop) = ColorSmoother::detect_crop(&cap_frame) {
                                crop = new_crop;
                            }
                        } else if !use_crop {
                            crop = CropBounds::default();
                        }
                        let zones = build_zones(&cfg.strip.geometry, crop);
                        let mut ambi = cfg.effect_params.ambilight.clone();
                        if cfg.monitor_effect == "cinema" {
                            ambi.smooth = ambi.smooth.max(0.50);
                        } else if cfg.monitor_effect == "esports" {
                            ambi.smooth = ambi.smooth.min(0.18);
                            ambi.saturation = ambi.saturation.max(1.30);
                        }
                        let mut sampled = smoother.sample_frame(&cap_frame, &zones, &ambi, dt);
                        if cfg.monitor_effect == "music_hybrid" {
                            let bass = (audio_bands[0] * 0.6 + audio_bands[1] * 0.4)
                                * cfg.effect_params.music_gain;
                            let pulse = (0.30 + 0.70 * bass.clamp(0.0, 1.0)).clamp(0.25, 1.0);
                            for px in &mut sampled {
                                px[0] = (px[0] as f32 * pulse).round() as u8;
                                px[1] = (px[1] as f32 * pulse).round() as u8;
                                px[2] = (px[2] as f32 * pulse).round() as u8;
                            }
                        }
                        captured_rgb = Some(sampled);
                    }
                }
                if let Some(rgb) = captured_rgb {
                    rgb
                } else if !last_frame.is_empty() && last_frame.len() == n_leds {
                    last_frame.clone()
                } else {
                    effects::render_effect(
                        &cfg.monitor_effect,
                        n_leds,
                        start.elapsed().as_secs_f32(),
                        &cfg.effect_params,
                        &audio_bands,
                    )
                }
            } else {
                dxgi = None;
                effects::render_effect(
                    &cfg.monitor_effect,
                    n_leds,
                    start.elapsed().as_secs_f32(),
                    &cfg.effect_params,
                    &audio_bands,
                )
            };

            if monitor_active {
                if let Some(c) = conn.as_mut() {
                    if let Err(err) = c.send_frame(&frame, cfg.strip.color_order, cfg.strip.rgb_bal) {
                        conn = None;
                        let mut g = shared.lock();
                        g.status.connected = false;
                        g.status.last_error = Some(err);
                        std::thread::sleep(Duration::from_millis(600));
                        continue;
                    }
                    last_frame = frame.clone();
                }
            }

            {
                let mut g = shared.lock();
                g.latest_rgb = frame.clone();
            }

            // Compute smooth average ambient color for PC motherboard/case/GPU sync
            let (mut sr, mut sg, mut sb) = (0u64, 0u64, 0u64);
            for px in &frame {
                sr += px[0] as u64;
                sg += px[1] as u64;
                sb += px[2] as u64;
            }
            let cnt = frame.len().max(1) as u64;
            let avg = [(sr / cnt) as u8, (sg / cnt) as u8, (sb / cnt) as u8];

            // Native ASRock Z790 USB HID sync (uses its own independent `asrock_effect` and `asrock_on`!)
            if asrock.is_none() && last_asrock_probe.elapsed() >= Duration::from_secs(5) {
                last_asrock_probe = Instant::now();
                if let Ok(dev) = AsrockPolychrome::connect() {
                    shared.lock().status.asrock_connected = true;
                    asrock = Some(dev);
                }
            }
            if let Some(asr) = asrock.as_mut() {
                if last_asrock_send.elapsed() >= Duration::from_millis(80) {
                    last_asrock_send = Instant::now();
                    let target_col = if !cfg.asrock_on {
                        [0, 0, 0]
                    } else if matches!(cfg.asrock_effect.as_str(), "screen_hdr" | "cinema" | "esports" | "music_hybrid") {
                        avg
                    } else {
                        let fx_frame = effects::render_effect(
                            &cfg.asrock_effect,
                            1,
                            start.elapsed().as_secs_f32(),
                            &cfg.effect_params,
                            &audio_bands,
                        );
                        fx_frame.first().copied().unwrap_or(avg)
                    };
                    if asr.set_all_zones(target_col).is_err() {
                        asrock = None;
                        shared.lock().status.asrock_connected = false;
                    }
                }
            }

            // Native Gigabyte RTX 4080 NvAPI I2C sync (uses its own independent `gpu_effect` and `gpu_on`!)
            if gpu.is_none() && last_gpu_probe.elapsed() >= Duration::from_secs(5) {
                last_gpu_probe = Instant::now();
                if let Ok(gdev) = GigabyteGpuRgb::connect() {
                    gpu = Some(gdev);
                }
            }
            if let Some(gdev) = gpu.as_mut() {
                if last_gpu_send.elapsed() >= Duration::from_millis(100) {
                    last_gpu_send = Instant::now();
                    let target_col = if !cfg.gpu_on {
                        [0, 0, 0]
                    } else if matches!(cfg.gpu_effect.as_str(), "screen_hdr" | "cinema" | "esports" | "music_hybrid") {
                        avg
                    } else {
                        let fx_frame = effects::render_effect(
                            &cfg.gpu_effect,
                            1,
                            start.elapsed().as_secs_f32(),
                            &cfg.effect_params,
                            &audio_bands,
                        );
                        fx_frame.first().copied().unwrap_or(avg)
                    };
                    if gdev.set_color(target_col).is_err() {
                        gpu = None;
                    }
                }
            }

            // Native ENE DRAM DDR4 via PawnIO (STRICTLY disabled whenever safe_mode_ignore_ram == true!)
            if cfg.safe_mode_ignore_ram {
                ene_dram = None;
            } else {
                if ene_dram.is_none() && last_ram_probe.elapsed() >= Duration::from_secs(5) {
                    last_ram_probe = Instant::now();
                    if let Ok(rdev) = EneDramRgb::connect() {
                        ene_dram = Some(rdev);
                    }
                }
                if let Some(rdev) = ene_dram.as_mut() {
                    if last_ram_send.elapsed() >= Duration::from_millis(120) {
                        last_ram_send = Instant::now();
                        let target_col = if !cfg.ram_on {
                            [0, 0, 0]
                        } else if matches!(
                            cfg.ram_effect.as_str(),
                            "screen_hdr" | "cinema" | "esports" | "music_hybrid"
                        ) {
                            avg
                        } else {
                            let fx_frame = effects::render_effect(
                                &cfg.ram_effect,
                                1,
                                start.elapsed().as_secs_f32(),
                                &cfg.effect_params,
                                &audio_bands,
                            );
                            fx_frame.first().copied().unwrap_or(avg)
                        };
                        if rdev.set_color(target_col).is_err() {
                            ene_dram = None;
                        }
                    }
                }
            }

            // Sync other PC RGB via OpenRGB SDK when running
            if cfg.openrgb_enabled {
                if openrgb.is_none() && last_orgb_probe.elapsed() >= Duration::from_secs(5) {
                    last_orgb_probe = Instant::now();
                    if let Ok(client) = OpenRgbClient::connect_localhost() {
                        let mut g = shared.lock();
                        g.status.openrgb_connected = true;
                        g.status.openrgb_devices = client.devices.clone();
                        openrgb = Some(client);
                    }
                }
                if let Some(orgb) = openrgb.as_mut() {
                    if orgb.update_all(avg, cfg.safe_mode_ignore_ram).is_err() {
                        openrgb = None;
                        let mut g = shared.lock();
                        g.status.openrgb_connected = false;
                        g.status.openrgb_devices.clear();
                    }
                }
            }

            let elapsed = iter_start.elapsed();
            if elapsed < frame_period {
                std::thread::sleep(frame_period - elapsed);
            }
        }

        // Graceful fade-out on application exit
        if let Some(mut c) = conn.take() {
            let cfg = shared.lock().config.clone();
            c.fade_out(&last_frame, cfg.strip.color_order, cfg.strip.rgb_bal);
        }
    });
}

fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn toggle_tray_popup(app: &AppHandle, click_pos: PhysicalPosition<f64>) {
    if let Some(pop) = app.get_webview_window("tray-popup") {
        if pop.is_visible().unwrap_or(false) {
            let _ = pop.hide();
            return;
        }
        let fav_count = app
            .state::<AppState>()
            .shared
            .lock()
            .config
            .favorites
            .len()
            .clamp(1, 7);
        let logical_h = 176.0 + (fav_count as f64) * 29.0;
        let scale = pop.scale_factor().unwrap_or(1.0);
        let w = (244.0 * scale) as i32;
        let h = (logical_h * scale) as i32;
        let _ = pop.set_size(PhysicalSize::new(w as u32, h as u32));

        let mut x = click_pos.x as i32 - w / 2;
        let mut y = click_pos.y as i32 - h - (10.0 * scale) as i32;

        // Clamp strictly inside monitor work_area() so the Windows taskbar NEVER overlaps "Выход"!
        let mon_opt = pop
            .available_monitors()
            .ok()
            .and_then(|list| {
                list.into_iter().find(|m| {
                    let p = m.position();
                    let s = m.size();
                    (click_pos.x as i32) >= p.x
                        && (click_pos.x as i32) < p.x + s.width as i32
                        && (click_pos.y as i32) >= p.y
                        && (click_pos.y as i32) < p.y + s.height as i32
                })
            })
            .or_else(|| pop.current_monitor().ok().flatten());

        if let Some(mon) = mon_opt {
            let wa = mon.work_area();
            let pad = (8.0 * scale) as i32;
            let min_x = wa.position.x + pad;
            let max_x = wa.position.x + wa.size.width as i32 - w - pad;
            let min_y = wa.position.y + pad;
            let max_y = wa.position.y + wa.size.height as i32 - h - pad;
            x = x.clamp(min_x, max_x.max(min_x));
            y = y.clamp(min_y, max_y.max(min_y));
        }

        let _ = pop.set_position(PhysicalPosition::new(x, y));
        let _ = pop.show();
        let _ = pop.set_focus();
    }
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let initial_on = app.state::<AppState>().shared.lock().config.tandem_on;

    TrayIconBuilder::with_id("lumen-tray")
        .icon(make_tray_icon(initial_on))
        .tooltip(if initial_on {
            "Lumen — Подсветка ВКЛ"
        } else {
            "Lumen — Подсветка ВЫКЛ"
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button,
                button_state: MouseButtonState::Up,
                position,
                ..
            } = event
            {
                match button {
                    MouseButton::Left => show_main_window(tray.app_handle()),
                    MouseButton::Right => toggle_tray_popup(tray.app_handle(), position),
                    _ => {}
                }
            }
        })
        .build(app)?;

    Ok(())
}

fn main() {
    let path = config_path();
    let cfg = load_config(&path);
    let start_minimized =
        cfg.start_minimized && std::env::args().any(|a| a == "--minimized");

    let shared = Arc::new(Mutex::new(SharedEngine {
        config: cfg,
        config_path: path,
        status: EngineStatus {
            connected: false,
            port: None,
            protocol: "Auto".into(),
            device_id: None,
            last_error: None,
            asrock_connected: false,
            openrgb_connected: false,
            openrgb_devices: Vec::new(),
        },
        test_led_until: None,
        beacon_led: None,
        side_test_active: false,
        latest_rgb: Vec::new(),
        latest_audio_level: 0.0,
    }));
    let stop_flag = Arc::new(AtomicBool::new(false));
    spawn_led_worker(shared.clone(), stop_flag.clone());

    tauri::Builder::default()
        .manage(AppState {
            shared: shared.clone(),
            stop_flag: stop_flag.clone(),
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            list_ports,
            set_tandem_power,
            set_device_power,
            set_effect,
            set_device_effect,
            set_brightness,
            open_main_window,
            check_github_update,
            install_github_update,
            quit_app,
            update_config,
            test_led_one,
            set_beacon_led,
            set_side_test,
            get_live_frame,
            get_audio_level,
        ])
        .setup(move |app| {
            setup_tray(app.handle())?;
            let on = app.state::<AppState>().shared.lock().config.tandem_on;
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_icon(make_tray_icon(on));
                if start_minimized {
                    let _ = win.hide();
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "tray-popup" {
                if let tauri::WindowEvent::Focused(false) = event {
                    let _ = window.hide();
                }
                return;
            }
            // Closing the main window minimizes to system tray instead of killing backlight
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Lumen");
}
