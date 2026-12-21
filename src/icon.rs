//! The app icon: a small blob in the middle of a cream-white tile. Drawn in code
//! at any size, both for the tray and, by `build.rs`, for the exe file.

pub const BLACK: [f32; 3] = [7.0, 7.0, 8.0];
pub const CREAM: [f32; 3] = [250.0, 246.0, 236.0];

/// Rows from the top, four bytes per pixel: blue, green, red, opacity.
pub fn draw(size: usize, blob: [f32; 3]) -> Vec<u8> {
    let n = size as f32;
    let corner = 0.23 * n;
    // Tiny icons need a slightly larger blob to read as one.
    let radius = n * if size < 48 { 0.23 } else { 0.175 };
    let mut pixels = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5 - n / 2.0, y as f32 + 0.5 - n / 2.0);
            let (qx, qy) = (px.abs() - n / 2.0 + corner, py.abs() - n / 2.0 + corner);
            let tile = length(qx.max(0.0), qy.max(0.0)) + qx.max(qy).min(0.0) - corner;

            // A circle pushed gently out of round.
            let angle = py.atan2(px);
            let (two, three) = (2.0 * angle + 0.9, 3.0 * angle - 0.6);
            let bulge = 1.0 + 0.09 * two.cos() + 0.05 * three.cos();
            let slope = (0.18 * two.sin() + 0.15 * three.sin()) / bulge;
            let ink = inside((length(px, py) - radius * bulge) / length(1.0, slope));
            for c in [2, 1, 0] {
                pixels.push((CREAM[c] + (blob[c] - CREAM[c]) * ink).round() as u8);
            }
            pixels.push((inside(tile) * 255.0).round() as u8);
        }
    }
    pixels
}

fn length(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

fn inside(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}
