//! 18 procedural 60 FPS ambient, dynamic, audio-reactive, and static effects.

use crate::config::EffectParams;
use serde::Serialize;
use std::f32::consts::TAU;

#[derive(Debug, Clone, Serialize)]
pub struct EffectMeta {
    pub id: &'static str,
    pub category: &'static str,
    pub name: &'static str,
}

const CATALOG: &[EffectMeta] = &[
    EffectMeta { id: "screen_hdr",   category: "screen",  name: "Захват экрана" },
    EffectMeta { id: "cinema",       category: "screen",  name: "Кинотеатр 21:9" },
    EffectMeta { id: "esports",      category: "screen",  name: "Киберспорт (Быстр.)" },
    EffectMeta { id: "aurora",       category: "ambient", name: "Северное сияние" },
    EffectMeta { id: "fire",         category: "ambient", name: "Камин / Угли" },
    EffectMeta { id: "sunset",       category: "ambient", name: "Закат над океаном" },
    EffectMeta { id: "biorhythm",    category: "ambient", name: "Биоритм (День/Ночь)" },
    EffectMeta { id: "lava",         category: "ambient", name: "Лава-лампа" },
    EffectMeta { id: "storm",        category: "ambient", name: "Гроза в ночи" },
    EffectMeta { id: "stars",        category: "ambient", name: "Звёздное небо" },
    EffectMeta { id: "rainbow",      category: "dynamic", name: "Плавная радуга" },
    EffectMeta { id: "cyberpunk",    category: "dynamic", name: "Киберпанк-волна" },
    EffectMeta { id: "meteor",       category: "dynamic", name: "Метеорный дождь" },
    EffectMeta { id: "matrix",       category: "dynamic", name: "Матрица" },
    EffectMeta { id: "music_spec",   category: "music",   name: "Музыка: Спектр" },
    EffectMeta { id: "music_hybrid", category: "music",   name: "Музыка + Экран" },
    EffectMeta { id: "music_bass",   category: "music",   name: "Бас-пульс" },
    EffectMeta { id: "solid",        category: "static",  name: "Статика / Градиент" },
];

pub fn catalog() -> &'static [EffectMeta] {
    CATALOG
}

#[inline]
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    [r + m, g + m, b + m]
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn to_u8(rgb: [f32; 3], bri: f32) -> [u8; 3] {
    let b = bri.clamp(0.0, 1.0);
    [
        (rgb[0].clamp(0.0, 1.0) * b * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * b * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * b * 255.0).round() as u8,
    ]
}

pub fn render_effect(
    effect_id: &str,
    n_leds: usize,
    t: f32,
    params: &EffectParams,
    audio_bands: &[f32],
) -> Vec<[u8; 3]> {
    if n_leds == 0 {
        return Vec::new();
    }
    let bri = params.brightness.clamp(0.0, 1.0);
    let spd = (0.2 + params.speed * 2.4).max(0.05);
    let den = (0.4 + params.density * 2.2).max(0.2);
    let mut out = Vec::with_capacity(n_leds);

    for i in 0..n_leds {
        let mut pos = (i as f32) / (n_leds as f32);
        if params.reverse {
            pos = 1.0 - pos;
        }
        if params.mirror {
            pos = (pos * 2.0 - 1.0).abs();
        }

        let col = match effect_id {
            "aurora" => {
                let w1 = ((pos * den * TAU + t * spd * 0.7).sin() + 1.0) * 0.5;
                let w2 = ((pos * den * TAU * 1.7 - t * spd * 0.5).cos() + 1.0) * 0.5;
                let c1 = lerp_rgb([0.05, 0.75, 0.65], [0.22, 0.48, 0.96], w1);
                lerp_rgb(c1, [0.55, 0.28, 0.92], w2 * 0.65)
            }
            "fire" => {
                let flicker = ((pos * 19.0 + t * spd * 4.5).sin()
                    + (pos * 37.0 - t * spd * 7.2).cos())
                    * 0.25
                    + 0.5;
                let heat = (0.35 + flicker * 0.65).clamp(0.0, 1.0);
                if heat < 0.5 {
                    lerp_rgb([0.42, 0.04, 0.0], [0.95, 0.28, 0.02], heat * 2.0)
                } else {
                    lerp_rgb([0.95, 0.28, 0.02], [1.0, 0.78, 0.22], (heat - 0.5) * 2.0)
                }
            }
            "sunset" => {
                let w = ((pos * TAU + t * spd * 0.35).sin() + 1.0) * 0.5;
                let warm = lerp_rgb([0.96, 0.25, 0.37], [0.98, 0.60, 0.24], w);
                lerp_rgb(warm, [0.39, 0.40, 0.95], (1.0 - w) * 0.45)
            }
            "biorhythm" => {
                let warm_f = ((params.temp_kelvin as f32 - 2700.0) / 3800.0).clamp(0.0, 1.0);
                lerp_rgb([1.0, 0.62, 0.30], [0.88, 0.94, 1.0], warm_f)
            }
            "lava" => {
                let blob = ((pos * den * TAU * 1.3 + t * spd * 0.45).sin()
                    * (pos * den * TAU * 0.7 - t * spd * 0.3).cos()
                    + 1.0)
                    * 0.5;
                lerp_rgb([0.48, 0.08, 0.42], [0.92, 0.16, 0.45], blob)
            }
            "storm" => {
                let flash = ((t * spd * 1.7).sin().powi(24)) * ((pos * 7.0 + t * 9.0).sin().abs());
                let base = [0.06, 0.14, 0.36];
                lerp_rgb(base, [0.88, 0.95, 1.0], flash.clamp(0.0, 1.0))
            }
            "stars" => {
                let h = ((i as f32 * 12.9898).sin() * 43758.5453).fract().abs();
                let twinkle = ((t * spd * (1.2 + h * 2.5) + h * TAU).sin() + 1.0) * 0.5;
                let spark = twinkle.powf(6.0);
                lerp_rgb([0.04, 0.06, 0.14], [0.85, 0.92, 1.0], spark)
            }
            "rainbow" => hsv_to_rgb(pos * 360.0 * den + t * spd * 60.0, 0.95, 1.0),
            "cyberpunk" => {
                let w = ((pos * den * TAU + t * spd * 1.3).sin() + 1.0) * 0.5;
                lerp_rgb([0.95, 0.12, 0.58], [0.04, 0.82, 0.96], w)
            }
            "meteor" => {
                let head = (t * spd * 0.55).fract();
                let dist = (head - pos).rem_euclid(1.0);
                let tail = (1.0 - (dist / (0.28 / den.max(0.5))).clamp(0.0, 1.0)).powf(2.4);
                let ca = [
                    params.color_a[0] as f32 / 255.0,
                    params.color_a[1] as f32 / 255.0,
                    params.color_a[2] as f32 / 255.0,
                ];
                [ca[0] * tail, ca[1] * tail, ca[2] * tail]
            }
            "matrix" => {
                let pulse = ((pos * den * 9.0 - t * spd * 2.6).sin() + 1.0) * 0.5;
                let v = pulse.powf(3.0);
                [0.04 * v, 0.92 * v, 0.42 * v]
            }
            "music_spec" | "music_hybrid" => {
                let level = if audio_bands.is_empty() {
                    ((pos * TAU * 2.0 + t * 3.0).sin().abs() * 0.7).clamp(0.05, 1.0)
                } else {
                    let idx = ((pos * (audio_bands.len().saturating_sub(1) as f32)).round()
                        as usize)
                        .min(audio_bands.len() - 1);
                    (audio_bands[idx] * params.music_gain).clamp(0.0, 1.0)
                };
                hsv_to_rgb(200.0 + pos * 130.0, 0.88, level)
            }
            "music_bass" => {
                let bass = if audio_bands.is_empty() {
                    ((t * 3.2).sin().abs().powf(3.0)).clamp(0.08, 1.0)
                } else {
                    (audio_bands[0] * params.music_gain).clamp(0.0, 1.0)
                };
                lerp_rgb([0.35, 0.08, 0.65], [0.96, 0.24, 0.42], bass)
                    .map(|c| c * (0.15 + 0.85 * bass))
            }
            "solid" => {
                let ca = [
                    params.color_a[0] as f32 / 255.0,
                    params.color_a[1] as f32 / 255.0,
                    params.color_a[2] as f32 / 255.0,
                ];
                if params.dual_gradient {
                    let cb = [
                        params.color_b[0] as f32 / 255.0,
                        params.color_b[1] as f32 / 255.0,
                        params.color_b[2] as f32 / 255.0,
                    ];
                    lerp_rgb(ca, cb, pos)
                } else {
                    ca
                }
            }
            // Screen-based modes fallback when rendered procedurally without a captured frame
            _ => hsv_to_rgb(210.0 + (pos * 60.0 + t * 18.0).sin() * 25.0, 0.55, 0.55),
        };

        out.push(to_u8(col, bri));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_18_effects_render_and_respect_zero_brightness() {
        assert_eq!(catalog().len(), 18);
        let mut params = EffectParams::default();
        for meta in catalog() {
            let frame = render_effect(meta.id, 95, 1.23, &params, &[0.5, 0.4, 0.3]);
            assert_eq!(frame.len(), 95);
        }
        params.brightness = 0.0;
        for meta in catalog() {
            let frame = render_effect(meta.id, 95, 1.23, &params, &[0.8]);
            assert!(frame.iter().all(|&p| p == [0, 0, 0]));
        }
    }
}
