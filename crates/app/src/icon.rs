//! The icon of the app: a small treemap. For `build.rs`, which puts it into the program file.

/// Those of the map, a bit stronger, as they have to work on light and on dark.
const COLOURS: [[u8; 3]; 4] =
    [[0x2d, 0x82, 0xd1], [0xf0, 0x82, 0x4a], [0x25, 0xa8, 0x8e], [0x9c, 0x78, 0xdc]];

/// Left, top, right and bottom of each block. In whole pixels, for sharp edges at
/// every size, and with fewer blocks where there is little room.
fn blocks(size: u32) -> Vec<[u32; 4]> {
    let part = |of: u32, share: f32| (of as f32 * share).round() as u32;
    let gap = part(size, 1.0 / 24.0).max(1);
    let (middle, half) = (part(size - gap, 0.58), part(size - gap, 0.56));
    let (right, low) = (middle + gap, half + gap);
    let mut all = vec![[0, 0, middle, size], [right, 0, size, half]];
    if size < 24 {
        all.push([right, low, size, size]);
    } else {
        let split = right + part(size - right - gap, 0.6);
        all.extend([[right, low, split, size], [split + gap, low, size, size]]);
    }
    all
}

/// How much of a pixel a shape with round corners covers.
pub fn covers([left, top, right, bottom]: [u32; 4], radius: f32, x: u32, y: u32) -> f32 {
    // How far the middle of the pixel is into the corner, if it is in one.
    let into = |at: u32, from: u32, to: u32| {
        let at = at as f32 + 0.5;
        (from as f32 + radius - at).max(at - (to as f32 - radius)).max(0.0)
    };
    (radius + 0.5 - into(x, left, right).hypot(into(y, top, bottom))).clamp(0.0, 1.0)
}

/// Red, green, blue and alpha of each pixel, from the top left on.
pub fn rgba(size: u32) -> Vec<u8> {
    let mut pixels = vec![0; (size * size * 4) as usize];
    let (whole, around, inside) = ([0, 0, size, size], size as f32 * 0.17, (size as f32 * 0.025).max(0.5));
    for (block, [r, g, b]) in blocks(size).into_iter().zip(COLOURS) {
        let [left, top, right, bottom] = block;
        for (y, x) in (top..bottom).flat_map(|y| (left..right).map(move |x| (y, x))) {
            let covered = covers(whole, around, x, y).min(covers(block, inside, x, y));
            let i = ((y * size + x) * 4) as usize;
            pixels[i..i + 4].copy_from_slice(&[r, g, b, (covered * 255.0).round() as u8]);
        }
    }
    pixels
}
