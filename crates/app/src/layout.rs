//! Turns a folder into nested rectangles, in physical pixels.
//!
//! Work stops at blocks of a few pixels, so the cost follows the size of the
//! window and not the number of files in the folder.

use crate::disk::Disk;
use crate::kinds;
use fx_index::NONE;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    pub fn area(&self) -> f32 {
        self.w * self.h
    }

    fn inset(self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Rect { x: self.x + left, y: self.y + top, w: self.w - left - right, h: self.h - top - bottom }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum What {
    /// A frame with its contents drawn inside. When a folder holds nothing but
    /// one other folder they share a frame, and `inner` is the last of them.
    Folder { inner: u32, header: f32 },
    /// A file, or a folder too small to look into.
    Item,
    /// Everything in a folder that is too small to draw. `node` is the folder.
    Smaller { count: u32, bytes: u64, by_kind: [u64; kinds::COUNT], by_age: [u64; crate::disk::AGES] },
}

#[derive(Debug, Clone, Copy)]
pub struct Block {
    pub node: u32,
    pub rect: Rect,
    pub depth: u16,
    /// Which of the location's own children this belongs to, largest first.
    pub branch: u32,
    pub what: What,
}

/// Header heights and paddings, in pixels.
#[derive(Debug, Clone, Copy)]
pub struct Metrics {
    pub gap: f32,
    pub pad: f32,
    pub min_area: f32,
    /// Smallest width and height to get this header height, largest first.
    pub headers: [(f32, f32, f32); 3],
}

impl Metrics {
    pub fn new(scale: f32) -> Self {
        let px = |v: f32| (v * scale).round();
        Self {
            gap: px(1.0).max(1.0),
            pad: px(3.0),
            // Finer detail where the screen can show it.
            min_area: 14.0 * scale,
            headers: [
                (px(300.0), px(200.0), px(32.0)),
                (px(130.0), px(84.0), px(24.0)),
                (px(52.0), px(40.0), px(18.0)),
            ],
        }
    }
}

pub struct Layout {
    pub location: u32,
    pub size: (f32, f32),
    /// Parents come before their contents.
    pub blocks: Vec<Block>,
}

#[derive(Clone, Copy)]
struct Item {
    node: u32,
    bytes: u64,
}

/// What is directly inside each folder drawn so far, largest first. Going
/// through a large folder is slow, and resizing would do it for every frame.
/// Valid for one disk.
#[derive(Default)]
pub struct Contents {
    folders: HashMap<u32, Folder>,
    items: Vec<Item>,
}

struct Folder {
    items: Box<[Item]>,
    total: u64,
}

impl Contents {
    fn of(&mut self, disk: &Disk, folder: u32) -> &Folder {
        self.folders.entry(folder).or_insert_with(|| {
            let children = disk.tree.children(folder).map(|node| Item { node, bytes: disk.bytes(node) });
            let mut items: Vec<Item> = children.filter(|i| i.bytes > 0).collect();
            items.sort_unstable_by_key(|i| (std::cmp::Reverse(i.bytes), i.node));
            let total = items.iter().map(|i| i.bytes).sum();
            Folder { items: items.into(), total }
        })
    }
}

impl Layout {
    pub fn new(
        disk: &Disk,
        contents: &mut Contents,
        location: u32,
        width: f32,
        height: f32,
        m: &Metrics,
    ) -> Self {
        let mut out = Layout { location, size: (width, height), blocks: Vec::new() };
        if !disk.is_folder(location) || width < 1.0 || height < 1.0 {
            return out;
        }
        let mut todo =
            vec![(follow(disk, location), Rect { x: 0.0, y: 0.0, w: width, h: height }, 0u16, 0u32)];
        while let Some((folder, area, depth, branch)) = todo.pop() {
            let from = out.blocks.len();
            fill(disk, contents, folder, area, m, &mut out.blocks);
            for (i, b) in out.blocks[from..].iter_mut().enumerate() {
                b.depth = depth;
                b.branch = if depth == 0 { i as u32 } else { branch };
                if b.what != What::Item || !disk.is_folder(b.node) {
                    continue;
                }
                // Smaller headers further in, so that a long chain of folders leaves room for its contents.
                let allowed = match depth {
                    0..2 => &m.headers[..],
                    2..4 => &m.headers[1..],
                    4..10 => &m.headers[2..],
                    _ => &[],
                };
                let header = allowed.iter().find(|(w, h, _)| b.rect.w >= *w && b.rect.h >= *h);
                let header = header.map_or(0.0, |(_, _, height)| *height);
                let room = b.rect.w.min(b.rect.h);
                // Without room for a header, padding would only eat into the contents.
                let pad = if header > 0.0 { m.pad } else { 0.0 };
                // Too small to show what is inside.
                if room < 12.0 * m.gap || disk.tree.first_child[b.node as usize] == NONE {
                    continue;
                }
                let inner = follow(disk, b.node);
                b.what = What::Folder { inner, header };
                let top = if header > 0.0 { header } else { pad };
                // Blocks leave their gap on the right and at the bottom.
                let content = b.rect.inset(pad, top, pad - m.gap, pad - m.gap);
                todo.push((inner, content, depth + 1, b.branch));
            }
        }
        out
    }

    /// The innermost block at a position.
    pub fn at(&self, x: f32, y: f32) -> Option<&Block> {
        self.blocks.iter().filter(|b| b.rect.contains(x, y)).max_by_key(|b| b.depth)
    }
}

/// Goes down as long as a folder holds nothing but one other folder.
pub fn follow(disk: &Disk, mut folder: u32) -> u32 {
    loop {
        let only = disk.tree.first_child[folder as usize];
        if only == NONE || disk.tree.next_sibling[only as usize] != NONE || !disk.is_folder(only) {
            return folder;
        }
        folder = only;
    }
}

/// Lays out what is directly inside one folder.
fn fill(disk: &Disk, contents: &mut Contents, folder: u32, area: Rect, m: &Metrics, out: &mut Vec<Block>) {
    let mut items = std::mem::take(&mut contents.items);
    let inside = contents.of(disk, folder);
    if inside.total > 0 && area.w >= 1.0 && area.h >= 1.0 {
        let scale = f64::from(area.area()) / inside.total as f64;
        let least = (f64::from(m.min_area) / scale) as u64;
        let (large, small) = inside.items.split_at(inside.items.partition_point(|i| i.bytes >= least));
        items.clear();
        items.extend_from_slice(large);
        let bytes: u64 = inside.total - large.iter().map(|i| i.bytes).sum::<u64>();
        let mut smaller = What::Item;
        if !small.is_empty() && bytes >= least {
            let (mut by_kind, mut by_age) = disk.inside(folder, inside.total);
            for i in large {
                by_kind.iter_mut().zip(disk.by_kind(i.node)).for_each(|(a, b)| *a -= b);
                by_age.iter_mut().zip(disk.by_age(i.node)).for_each(|(a, b)| *a -= b);
            }
            smaller = What::Smaller { count: small.len() as u32, bytes, by_kind, by_age };
            items.push(Item { node: NONE, bytes });
        }
        squarify(&items, area, scale, m.gap, |item, rect| {
            let (node, what) = if item.node == NONE { (folder, smaller) } else { (item.node, What::Item) };
            out.push(Block { node, rect, depth: 0, branch: 0, what });
        });
    }
    contents.items = items;
}

/// Squarified treemap after Bruls, Huizing and van Wijk: rows are filled along
/// the shorter side for as long as that makes the blocks squarer.
fn squarify(items: &[Item], area: Rect, scale: f64, gap: f32, mut place: impl FnMut(&Item, Rect)) {
    let (mut x, mut y) = (f64::from(area.x), f64::from(area.y));
    let (mut w, mut h) = (f64::from(area.w), f64::from(area.h));
    let mut start = 0;
    while start < items.len() {
        let side = w.min(h).max(1e-6);
        let mut sum = 0.0;
        let (mut most, mut least) = (0.0f64, f64::MAX);
        let mut worst = f64::MAX;
        let mut end = start;
        while let Some(item) = items.get(end) {
            let a = item.bytes as f64 * scale;
            let s = sum + a;
            let (hi, lo) = (most.max(a), least.min(a));
            let ratio = (side * side * hi / (s * s)).max(s * s / (side * side * lo));
            if ratio > worst {
                break;
            }
            (sum, most, least, worst) = (s, hi, lo, ratio);
            end += 1;
        }
        // The last row takes what is left, so that rounding leaves no sliver.
        let last = end == items.len();
        let across = w >= h;
        let thickness = if last { if across { w } else { h } } else { sum / side };
        let mut along = 0.0;
        for item in &items[start..end] {
            let length = item.bytes as f64 * scale / thickness.max(1e-6);
            let (l, t, r, b) = if across {
                (x, y + along, x + thickness, y + along + length)
            } else {
                (x + along, y, x + along + length, y + thickness)
            };
            along += length;
            place(item, snap(l, t, r, b, gap));
        }
        if across {
            x += thickness;
            w -= thickness;
        } else {
            y += thickness;
            h -= thickness;
        }
        start = end;
    }
}

/// Whole pixels, so that edges are sharp, with the gap taken from the right and bottom.
fn snap(l: f64, t: f64, r: f64, b: f64, gap: f32) -> Rect {
    let (x, y) = (l.round() as f32, t.round() as f32);
    let less = |size: f32| (size - gap).max(1.0);
    Rect { x, y, w: less(r.round() as f32 - x), h: less(b.round() as f32 - y) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn blocks_nest_without_overlapping() {
        let disk = crate::synthetic::disk(30_000);
        for scale in [1.0, 1.5, 2.0] {
            let m = Metrics::new(scale);
            let layout = Layout::new(&disk, &mut Contents::default(), disk.tree.root, 1200.0, 800.0, &m);
            assert!(layout.blocks.len() > 500);
            let inside = |a: &Rect, b: &Rect| {
                a.x >= b.x - 0.6
                    && a.y >= b.y - 0.6
                    && a.x + a.w <= b.x + b.w + 0.6
                    && a.y + a.h <= b.y + b.h + 0.6
            };
            let whole = Rect { x: 0.0, y: 0.0, w: 1200.0, h: 800.0 };
            for (i, a) in layout.blocks.iter().enumerate() {
                assert!(inside(&a.rect, &whole), "{a:?}");
                // Blocks at least 2 pixels wide have a visible gap, so no overlap is tolerated there.
                if a.rect.w < 2.0 || a.rect.h < 2.0 {
                    continue;
                }
                for b in layout.blocks[i + 1..].iter().filter(|b| b.rect.w >= 2.0 && b.rect.h >= 2.0) {
                    if overlap(&a.rect, &b.rect) {
                        assert!(b.depth > a.depth && inside(&b.rect, &a.rect), "scale {scale}\n{a:?}\n{b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn area_follows_size() {
        let disk = crate::synthetic::disk(30_000);
        let mut m = Metrics::new(1.0);
        m.gap = 0.0;
        let layout = Layout::new(&disk, &mut Contents::default(), disk.tree.root, 2000.0, 1400.0, &m);
        let top: Vec<_> = layout.blocks.iter().filter(|b| b.depth == 0).collect();
        let total: u64 = disk.tree.children(disk.tree.root).map(|c| disk.bytes(c)).sum();
        for b in top.iter().filter(|b| b.rect.area() > 5000.0) {
            let share = disk.bytes(b.node) as f64 / total as f64;
            let drawn = f64::from(b.rect.area()) / (2000.0 * 1400.0);
            assert!((share - drawn).abs() < 0.02 * share, "{} {share} {drawn}", disk.name(b.node));
        }
        let covered: f32 = top.iter().map(|b| b.rect.area()).sum();
        assert!((covered / (2000.0 * 1400.0) - 1.0).abs() < 0.002);
    }

    #[test]
    fn small_things_are_counted_not_dropped() {
        let disk = crate::synthetic::disk(30_000);
        let m = Metrics::new(1.0);
        let layout = Layout::new(&disk, &mut Contents::default(), disk.tree.root, 1200.0, 800.0, &m);
        let mut seen = 0;
        for b in &layout.blocks {
            let What::Smaller { count, bytes, by_kind, by_age } = b.what else { continue };
            seen += 1;
            assert!(count > 0 && bytes > 0);
            assert_eq!(by_kind.iter().sum::<u64>(), bytes);
            assert_eq!(by_age.iter().sum::<u64>(), bytes);
        }
        assert!(seen > 5);
    }

    #[test]
    fn hit_test_finds_the_innermost_block() {
        let disk = crate::synthetic::disk(30_000);
        let layout =
            Layout::new(&disk, &mut Contents::default(), disk.tree.root, 1200.0, 800.0, &Metrics::new(1.0));
        let deep = layout
            .blocks
            .iter()
            .filter(|b| b.rect.w > 4.0 && b.rect.h > 4.0)
            .max_by_key(|b| b.depth)
            .unwrap();
        let hit = layout.at(deep.rect.x + 2.0, deep.rect.y + 2.0).unwrap();
        assert_eq!(hit.node, deep.node);
        assert!(layout.at(-1.0, 5.0).is_none());
    }

    /// `cargo test --release -p files-explorer -- --ignored --nocapture timing`
    #[test]
    #[ignore = "prints how long the steps take with three million files"]
    fn timing() {
        let time = |name: &str, f: &mut dyn FnMut()| {
            let start = std::time::Instant::now();
            f();
            println!("{name:<44}{:8.2} ms", start.elapsed().as_secs_f64() * 1000.0);
        };
        let mut tree = Some(crate::synthetic::tree(3_000_000));
        let mut disk = None;
        time("totals by type and age", &mut || {
            disk = Some(Disk::new("C:".into(), tree.take().unwrap(), crate::synthetic::NOW));
        });
        let disk = disk.unwrap();
        let mut at = disk.tree.root;
        for _ in 0..5 {
            println!("{}, {} files", disk.path(at), disk.tree.files[at as usize]);
            let mut contents = Contents::default();
            let mut layout = |width| Layout::new(&disk, &mut contents, at, width, 2000.0, &Metrics::new(2.0));
            time("  layout, 3000 x 2000 pixels", &mut || drop(layout(3000.0)));
            time("  layout after resizing", &mut || drop(layout(2900.0)));
            time("  summary", &mut || {
                crate::summary::Summary::new(&disk, at);
            });
            let folders = disk.tree.children(follow(&disk, at)).filter(|&c| disk.is_folder(c));
            // Towards the many small files, which are the hard case.
            at = folders.max_by_key(|&c| disk.tree.files[c as usize]).unwrap();
        }
    }

    #[test]
    fn empty_and_tiny_areas() {
        let disk = crate::synthetic::disk(30_000);
        for (w, h) in [(0.0, 0.0), (1.0, 1.0), (3.0, 700.0), (700.0, 2.0), (f32::NAN, 5.0)] {
            Layout::new(&disk, &mut Contents::default(), disk.tree.root, w, h, &Metrics::new(1.0));
        }
    }
}
