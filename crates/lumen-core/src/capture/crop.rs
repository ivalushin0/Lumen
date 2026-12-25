//! 4-sided black-bar detector (21:9 Letterbox + 4:3 Pillarbox + Windowbox)
//! with subtitle immunity and fade-to-black freeze protection.

use crate::zones::CropBounds;

/// Detects symmetric or independent black bars on all 4 sides of an RGBA/BGRA8 frame.
/// Returns `None` if the center of the frame is dark (fade-to-black), so callers keep
/// the previous `CropBounds` instead of flickering.
pub fn detect_4sided_crop_bgra8(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
) -> Option<CropBounds> {
    if width < 64 || height < 64 || stride < width * 4 || data.len() < stride * height {
        return None;
    }

    let px_max = |x: usize, y: usize| -> u8 {
        let off = y * stride + x * 4;
        data[off].max(data[off + 1]).max(data[off + 2])
    };

    // 1. Center brightness check (avoid resetting crop during fade-to-black scenes)
    let mut sum = 0u64;
    let mut cnt = 0u64;
    let step_y = (height / 18).max(1);
    let step_x = (width / 24).max(1);
    let mut y = height / 3;
    while y < (height * 2) / 3 {
        let mut x = width / 3;
        while x < (width * 2) / 3 {
            sum += px_max(x, y) as u64;
            cnt += 1;
            x += step_x;
        }
        y += step_y;
    }
    if cnt == 0 || (sum / cnt) <= 6 {
        return None;
    }

    let bar_thresh: u8 = 11;

    // 2. Top & Bottom bars: scan left (6%..26%) and right (74%..94%) to ignore centered subtitles
    let max_bar_y = (height * 26) / 100;
    let row_active = |row_y: usize| -> bool {
        let mut bright = 0usize;
        let mut total = 0usize;
        let lx0 = width / 16;
        let lx1 = (width * 26) / 100;
        let rx0 = (width * 74) / 100;
        let rx1 = (width * 15) / 16;
        let step = ((lx1 - lx0) / 24).max(1);
        let mut x = lx0;
        while x < lx1 {
            if px_max(x, row_y) > bar_thresh {
                bright += 1;
            }
            total += 1;
            x += step;
        }
        x = rx0;
        while x < rx1 {
            if px_max(x, row_y) > bar_thresh {
                bright += 1;
            }
            total += 1;
            x += step;
        }
        total > 0 && (bright * 100) >= (total * 8)
    };

    let mut top_y = 0usize;
    for ry in 1..max_bar_y {
        if row_active(ry) {
            top_y = ry;
            break;
        }
    }
    let mut bot_y = height;
    for ry in ((height - max_bar_y)..height.saturating_sub(1)).rev() {
        if row_active(ry) {
            bot_y = ry + 1;
            break;
        }
    }

    // 3. Left & Right bars (Pillarbox 4:3 / 16:9 on ultrawide)
    let max_bar_x = (width * 26) / 100;
    let col_active = |col_x: usize| -> bool {
        let mut bright = 0usize;
        let mut total = 0usize;
        let sy0 = height / 6;
        let sy1 = (height * 5) / 6;
        let step = ((sy1 - sy0) / 32).max(1);
        let mut cy = sy0;
        while cy < sy1 {
            if px_max(col_x, cy) > bar_thresh {
                bright += 1;
            }
            total += 1;
            cy += step;
        }
        total > 0 && (bright * 100) >= (total * 8)
    };

    let mut left_x = 0usize;
    for cx in 1..max_bar_x {
        if col_active(cx) {
            left_x = cx;
            break;
        }
    }
    let mut right_x = width;
    for cx in ((width - max_bar_x)..width.saturating_sub(1)).rev() {
        if col_active(cx) {
            right_x = cx + 1;
            break;
        }
    }

    let mut y0 = top_y as f32 / height as f32;
    let mut y1 = bot_y as f32 / height as f32;
    if !(y0 > 0.03 && (1.0 - y1) > 0.03 && (y0 - (1.0 - y1)).abs() <= 0.08) {
        y0 = 0.0;
        y1 = 1.0;
    }

    let mut x0 = left_x as f32 / width as f32;
    let mut x1 = right_x as f32 / width as f32;
    if !(x0 > 0.03 && (1.0 - x1) > 0.03 && (x0 - (1.0 - x1)).abs() <= 0.08) {
        x0 = 0.0;
        x1 = 1.0;
    }

    Some(CropBounds { x0, y0, x1, y1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_21_9_letterbox_with_subtitles() {
        let (w, h) = (160, 90);
        let mut buf = vec![0u8; w * h * 4];
        // Fill active cinema area y=12..78 with bright pixels
        for y in 12..78 {
            for x in 0..w {
                let off = (y * w + x) * 4;
                buf[off] = 80;
                buf[off + 1] = 140;
                buf[off + 2] = 200;
            }
        }
        // Put bright white subtitles in the center of the bottom black bar (y=80..85, x=55..105)
        for y in 80..85 {
            for x in 55..105 {
                let off = (y * w + x) * 4;
                buf[off] = 255;
                buf[off + 1] = 255;
                buf[off + 2] = 255;
            }
        }

        let crop = detect_4sided_crop_bgra8(&buf, w, h, w * 4).expect("should detect");
        assert!(crop.y0 > 0.10 && crop.y0 < 0.16);
        assert!(crop.y1 > 0.84 && crop.y1 < 0.90);
        assert_eq!(crop.x0, 0.0);
        assert_eq!(crop.x1, 1.0);
    }

    #[test]
    fn detects_4_3_pillarbox() {
        let (w, h) = (160, 90);
        let mut buf = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 20..140 {
                let off = (y * w + x) * 4;
                buf[off] = 120;
                buf[off + 1] = 100;
                buf[off + 2] = 180;
            }
        }
        let crop = detect_4sided_crop_bgra8(&buf, w, h, w * 4).expect("should detect");
        assert!(crop.x0 > 0.10 && crop.x0 < 0.15);
        assert!(crop.x1 > 0.85 && crop.x1 < 0.90);
        assert_eq!(crop.y0, 0.0);
        assert_eq!(crop.y1, 1.0);
    }
}
