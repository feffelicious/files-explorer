//! Draws the icon of the app for macOS, at all sizes that `iconutil` wants, into a folder.

#[path = "../src/icon.rs"]
mod icon;

use eframe::egui::IconData;
use eframe::icon_data::IconDataExt;
use std::path::Path;

/// The treemap on a white tile. Icons on a Mac leave some room around the tile.
fn tile(size: u32) -> Vec<u8> {
    let part = |share: f32| (size as f32 * share).round() as u32;
    let edge = if size < 64 { part(0.04) } else { part(100.0 / 1024.0) };
    let radius = (size - 2 * edge) as f32 * 0.225;
    let inner = part(if size < 64 { 0.72 } else { 0.58 });
    let map = icon::rgba(inner);
    let from = (size - inner) / 2;
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for (y, x) in (0..size).flat_map(|y| (0..size).map(move |x| (y, x))) {
        let plate = icon::covers([edge, edge, size - edge, size - edge], radius, x, y);
        let mut colour = [255.0_f32; 3];
        if (from..from + inner).contains(&x) && (from..from + inner).contains(&y) {
            let i = (((y - from) * inner + x - from) * 4) as usize;
            let alpha = f32::from(map[i + 3]) / 255.0;
            for (c, m) in colour.iter_mut().zip(&map[i..i + 3]) {
                *c += (f32::from(*m) - *c) * alpha;
            }
        }
        pixels.extend(colour.map(|c| c.round() as u8));
        pixels.push((plate * 255.0).round() as u8);
    }
    pixels
}

fn main() -> Result<(), String> {
    let folder = std::env::args().nth(1).ok_or("Which folder?")?;
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    for (points, scale) in [16, 32, 128, 256, 512].into_iter().flat_map(|p| [(p, 1), (p, 2)]) {
        let size = points * scale;
        let image = IconData { rgba: tile(size), width: size, height: size };
        let name = format!("icon_{points}x{points}{}.png", if scale == 2 { "@2x" } else { "" });
        std::fs::write(Path::new(&folder).join(name), image.to_png_bytes()?).map_err(|e| e.to_string())?;
    }
    Ok(())
}
