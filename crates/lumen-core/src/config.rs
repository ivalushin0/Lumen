use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolMode {
    #[default]
    Auto,
    SkydimoPro,
    SkydimoClassic,
    Adalight,
    AdalightRgbw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum ColorOrder {
    #[default]
    Rgb,
    Grb,
    Bgr,
    Rbg,
    Gbr,
    Brg,
}

impl ColorOrder {
    #[inline]
    pub fn reorder(self, [r, g, b]: [u8; 3]) -> [u8; 3] {
        match self {
            ColorOrder::Rgb => [r, g, b],
            ColorOrder::Grb => [g, r, b],
            ColorOrder::Bgr => [b, g, r],
            ColorOrder::Rbg => [r, b, g],
            ColorOrder::Gbr => [g, b, r],
            ColorOrder::Brg => [b, r, g],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum StartCorner {
    Tl,
    Tr,
    #[default]
    Bl,
    Br,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneGeometry {
    pub leds_top: u16,
    pub leds_right: u16,
    pub leds_bottom: u16,
    pub leds_left: u16,
    pub inset_x: f32,
    pub inset_top: f32,
    pub inset_bottom: f32,
    pub depth_x: f32,
    pub depth_y: f32,
    pub gap_bot_center: f32,
    pub pin_corners: bool,
    pub corner_gap: f32,
    pub zone_overlap: f32,
    pub start_corner: StartCorner,
    pub clockwise: bool,
}

impl Default for ZoneGeometry {
    fn default() -> Self {
        // Exact layout for Skydimo SKB132 32" (138 LEDs: 44 top + 25 right + 44 bottom + 25 left)
        Self {
            leds_top: 44,
            leds_right: 25,
            leds_bottom: 44,
            leds_left: 25,
            inset_x: 0.02,
            inset_top: 0.02,
            inset_bottom: 0.05,
            depth_x: 0.10,
            depth_y: 0.14,
            gap_bot_center: 0.0,
            pin_corners: true,
            corner_gap: 0.0,
            zone_overlap: 0.20,
            start_corner: StartCorner::Bl,
            clockwise: false,
        }
    }
}

impl ZoneGeometry {
    pub fn total_leds(&self) -> usize {
        (self.leds_top as usize)
            + (self.leds_right as usize)
            + (self.leds_bottom as usize)
            + (self.leds_left as usize)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AmbilightParams {
    pub brightness: f32,
    pub smooth: f32,
    pub saturation: f32,
    pub gamma: f32,
    pub black_level: f32,
    pub hdr_gain: f32,
    pub aces: bool,
    pub dominant: bool,
    pub auto_crop: bool,
    pub auto_context: bool,
    pub hide_capture: bool,
}

impl Default for AmbilightParams {
    fn default() -> Self {
        Self {
            brightness: 0.85,
            smooth: 0.45,
            saturation: 1.05,
            gamma: 1.0,
            black_level: 0.07,
            hdr_gain: 1.0,
            aces: true,
            dominant: false,
            auto_crop: false,
            auto_context: true,
            hide_capture: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectParams {
    pub brightness: f32,
    pub speed: f32,
    pub density: f32,
    pub mirror: bool,
    pub reverse: bool,
    pub color_a: [u8; 3],
    pub color_b: [u8; 3],
    pub dual_gradient: bool,
    pub temp_kelvin: u16,
    pub music_gain: f32,
    pub music_release: f32,
    pub music_agc: bool,
    pub ambilight: AmbilightParams,
}

impl Default for EffectParams {
    fn default() -> Self {
        Self {
            brightness: 0.80,
            speed: 0.45,
            density: 0.60,
            mirror: true,
            reverse: false,
            color_a: [255, 157, 92],
            color_b: [110, 168, 254],
            dual_gradient: false,
            temp_kelvin: 4000,
            music_gain: 1.3,
            music_release: 0.30,
            music_agc: true,
            ambilight: AmbilightParams::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StripConfig {
    pub port: String,
    pub protocol: ProtocolMode,
    pub fps: u32,
    pub color_order: ColorOrder,
    pub rgb_bal: [f32; 3],
    pub rgbw: bool,
    pub geometry: ZoneGeometry,
}

impl Default for StripConfig {
    fn default() -> Self {
        Self {
            port: "auto".into(),
            protocol: ProtocolMode::Auto,
            fps: 60,
            color_order: ColorOrder::Rgb,
            rgb_bal: [1.0, 0.94, 0.88],
            rgbw: false,
            geometry: ZoneGeometry::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: String,
    pub autostart: bool,
    pub start_minimized: bool,
    pub fade_on_sleep: bool,
    pub hotkeys_enabled: bool,
    pub openrgb_enabled: bool,
    /// Safety guard: never write to DDR4/DDR5 RAM over SMBus to prevent SPD EEPROM corruption.
    pub safe_mode_ignore_ram: bool,
    pub tandem_on: bool,
    pub monitor_on: bool,
    pub asrock_on: bool,
    pub gpu_on: bool,
    pub ram_on: bool,
    pub tandem_effect: String,
    pub monitor_effect: String,
    pub asrock_effect: String,
    pub gpu_effect: String,
    pub ram_effect: String,
    pub favorites: Vec<String>,
    pub strip: StripConfig,
    pub effect_params: EffectParams,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: "dark".into(),
            autostart: true,
            start_minimized: true,
            fade_on_sleep: true,
            hotkeys_enabled: true,
            openrgb_enabled: true,
            safe_mode_ignore_ram: true,
            tandem_on: true,
            monitor_on: true,
            asrock_on: true,
            gpu_on: true,
            ram_on: false,
            tandem_effect: "screen_hdr".into(),
            monitor_effect: "screen_hdr".into(),
            asrock_effect: "screen_hdr".into(),
            gpu_effect: "screen_hdr".into(),
            ram_effect: "screen_hdr".into(),
            favorites: vec![
                "screen_hdr".into(),
                "aurora".into(),
                "fire".into(),
                "music_hybrid".into(),
                "music_spec".into(),
            ],
            strip: StripConfig::default(),
            effect_params: EffectParams::default(),
        }
    }
}

pub fn load_config(path: &Path) -> AppConfig {
    let try_load = |p: &Path| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|raw| serde_json::from_str::<AppConfig>(&raw).ok())
    };
    if let Some(cfg) = try_load(path) {
        return cfg;
    }
    let bak = path.with_extension("json.bak");
    if let Some(cfg) = try_load(&bak) {
        let _ = save_config(path, &cfg);
        return cfg;
    }
    AppConfig::default()
}

pub fn save_config(path: &Path, cfg: &AppConfig) -> io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let bak = path.with_extension("json.bak");
    let data = serde_json::to_string_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data.as_bytes())?;
        f.sync_all()?;
    }
    if path.exists() {
        let _ = std::fs::copy(path, &bak);
    }
    std::fs::rename(&tmp, path)
}
