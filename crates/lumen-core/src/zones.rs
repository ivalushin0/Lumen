//! AmbiBox + AmbiHDR zone geometry calculator with 4-sided auto-crop (Letterbox + Pillarbox),
//! screen insets (e.g. taskbar skip), corner pinning, stand cutout, and zone overlap.

use crate::config::{StartCorner, ZoneGeometry};

/// Normalized screen sampling rectangle `[x1, y1, x2, y2]` in `0.0..=1.0`.
pub type Zone = [f32; 4];

/// Active content rectangle inside the monitor frame (`0.0..=1.0`),
/// supporting 4-sided black-bar auto-crop (21:9 Letterbox, 4:3 Pillarbox, Windowbox).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropBounds {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Default for CropBounds {
    fn default() -> Self {
        Self {
            x0: 0.0,
            y0: 0.0,
            x1: 1.0,
            y1: 1.0,
        }
    }
}

fn build_bottom_intervals(
    count: usize,
    start_x: f32,
    end_x: f32,
    stand_gap_frac: f32,
) -> Vec<(f32, f32)> {
    if count == 0 {
        return Vec::new();
    }
    let span = (end_x - start_x).max(0.02);
    let gap = (stand_gap_frac.clamp(0.0, 0.7) * span).min(span * 0.85);
    if gap <= 1e-4 || count == 1 {
        let step = span / (count as f32);
        return (0..count)
            .map(|i| (start_x + step * (i as f32), start_x + step * ((i + 1) as f32)))
            .collect();
    }

    let left_cnt = count / 2;
    let right_cnt = count - left_cnt;
    let mid = (start_x + end_x) * 0.5;
    let l_end = (mid - gap * 0.5).max(start_x + 0.005);
    let r_start = (mid + gap * 0.5).min(end_x - 0.005);

    let mut out = Vec::with_capacity(count);
    if left_cnt > 0 {
        let step = (l_end - start_x) / (left_cnt as f32);
        for i in 0..left_cnt {
            out.push((start_x + step * (i as f32), start_x + step * ((i + 1) as f32)));
        }
    }
    if right_cnt > 0 {
        let step = (end_x - r_start) / (right_cnt as f32);
        for i in 0..right_cnt {
            out.push((r_start + step * (i as f32), r_start + step * ((i + 1) as f32)));
        }
    }
    out
}

#[inline]
fn widen(a: f32, b: f32, overlap: f32, lo: f32, hi: f32) -> (f32, f32) {
    let extra = (b - a) * overlap.clamp(0.0, 0.5) * 0.5;
    ((a - extra).max(lo), (b + extra).min(hi))
}

pub fn build_zones(geom: &ZoneGeometry, crop: CropBounds) -> Vec<Zone> {
    let x0 = geom.inset_x.clamp(0.0, 0.35).max(crop.x0.clamp(0.0, 0.45));
    let x1 = (1.0 - geom.inset_x.clamp(0.0, 0.35)).min(crop.x1.clamp(0.55, 1.0));
    let y0 = geom.inset_top.clamp(0.0, 0.35).max(crop.y0.clamp(0.0, 0.45));
    let y1 = (1.0 - geom.inset_bottom.clamp(0.0, 0.35)).min(crop.y1.clamp(0.55, 1.0));

    let aw = (x1 - x0).max(0.05);
    let ah = (y1 - y0).max(0.05);
    let dx = (geom.depth_x.clamp(0.02, 0.40) * aw).min(aw * 0.48);
    let dy = (geom.depth_y.clamp(0.02, 0.40) * ah).min(ah * 0.48);

    let cg = if geom.pin_corners {
        0.0
    } else {
        geom.corner_gap.clamp(0.0, 0.25)
    };
    let ex0 = x0 + cg * aw;
    let ex1 = x1 - cg * aw;
    let ey0 = y0 + cg * ah;
    let ey1 = y1 - cg * ah;
    let ovl = geom.zone_overlap;

    let n_top = geom.leds_top as usize;
    let n_right = geom.leds_right as usize;
    let n_bot = geom.leds_bottom as usize;
    let n_left = geom.leds_left as usize;

    let top_cw: Vec<Zone> = (0..n_top)
        .map(|i| {
            let a = ex0 + (ex1 - ex0) * (i as f32 / n_top as f32);
            let b = ex0 + (ex1 - ex0) * ((i + 1) as f32 / n_top as f32);
            let (za, zb) = widen(a, b, ovl, x0, x1);
            [za, y0, zb, (y0 + dy).min(y1)]
        })
        .collect();

    let right_cw: Vec<Zone> = (0..n_right)
        .map(|i| {
            let a = ey0 + (ey1 - ey0) * (i as f32 / n_right as f32);
            let b = ey0 + (ey1 - ey0) * ((i + 1) as f32 / n_right as f32);
            let (za, zb) = widen(a, b, ovl, y0, y1);
            [(x1 - dx).max(x0), za, x1, zb]
        })
        .collect();

    let bot_cw: Vec<Zone> = build_bottom_intervals(n_bot, ex0, ex1, geom.gap_bot_center)
        .into_iter()
        .rev()
        .map(|(a, b)| {
            let (za, zb) = widen(a, b, ovl, x0, x1);
            [za, (y1 - dy).max(y0), zb, y1]
        })
        .collect();

    let left_cw: Vec<Zone> = (0..n_left)
        .map(|i| {
            let rev_i = n_left - 1 - i;
            let a = ey0 + (ey1 - ey0) * (rev_i as f32 / n_left as f32);
            let b = ey0 + (ey1 - ey0) * ((rev_i + 1) as f32 / n_left as f32);
            let (za, zb) = widen(a, b, ovl, y0, y1);
            [x0, za, (x0 + dx).min(x1), zb]
        })
        .collect();

    let ordered: [Vec<Zone>; 4] = if geom.clockwise {
        match geom.start_corner {
            StartCorner::Tl => [top_cw, right_cw, bot_cw, left_cw],
            StartCorner::Tr => [right_cw, bot_cw, left_cw, top_cw],
            StartCorner::Br => [bot_cw, left_cw, top_cw, right_cw],
            StartCorner::Bl => [left_cw, top_cw, right_cw, bot_cw],
        }
    } else {
        let top_ccw: Vec<Zone> = top_cw.into_iter().rev().collect();
        let right_ccw: Vec<Zone> = right_cw.into_iter().rev().collect();
        let bot_ccw: Vec<Zone> = bot_cw.into_iter().rev().collect();
        let left_ccw: Vec<Zone> = left_cw.into_iter().rev().collect();
        match geom.start_corner {
            StartCorner::Tr => [top_ccw, left_ccw, bot_ccw, right_ccw],
            StartCorner::Tl => [left_ccw, bot_ccw, right_ccw, top_ccw],
            StartCorner::Bl => [bot_ccw, right_ccw, top_ccw, left_ccw],
            StartCorner::Br => [right_ccw, top_ccw, left_ccw, bot_ccw],
        }
    };

    let mut zones = Vec::with_capacity(n_top + n_right + n_bot + n_left);
    for side in ordered {
        zones.extend(side);
    }
    zones
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_skb132_builds_138_valid_zones() {
        let geom = ZoneGeometry::default();
        let zones = build_zones(&geom, CropBounds::default());
        assert_eq!(zones.len(), 138);
        for z in zones {
            assert!(z[0] >= 0.0 && z[2] <= 1.0 && z[0] < z[2]);
            assert!(z[1] >= 0.0 && z[3] <= 1.0 && z[1] < z[3]);
        }
    }

    #[test]
    fn crop_4_sided_shifts_zones_inward() {
        let geom = ZoneGeometry::default();
        let crop = CropBounds {
            x0: 0.125,
            y0: 0.135,
            x1: 0.875,
            y1: 0.865,
        };
        let zones = build_zones(&geom, crop);
        for z in zones {
            assert!(z[0] >= 0.1249 && z[2] <= 0.8751);
            assert!(z[1] >= 0.1349 && z[3] <= 0.8651);
        }
    }
}
