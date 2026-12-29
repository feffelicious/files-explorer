//! Turns a folder into nested rectangles, in physical pixels.
//!
//! Work stops at blocks of a few pixels, so the cost follows the size of the
//! window and not the number of files in the folder.

use crate::disk::{Disk, News};
use crate::kinds;
use fx_index::NONE;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// When this share of a folder looks different, it is arranged anew.
const DRIFT: f64 = 0.25;
/// When a folder is so many times as large as it was, or as small, too.
const GROWTH: f32 = 1.5;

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
    /// The block at depth 0 that this is in.
    pub branch: u32,
    pub what: What,
    row: Row,
    /// The share of its folder that it had when that was arranged.
    share: f32,
}

/// Folders are filled row by row, along the shorter side of what is left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Row {
    number: u32,
    /// From top to bottom, and the next row is to the right of it.
    down: bool,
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
    /// Whether the largest blocks are arranged anew, and not like before.
    pub rearranged: bool,
    groups: Vec<Group>,
}

/// The blocks for what is directly inside one folder.
struct Group {
    folder: u32,
    blocks: Range<usize>,
    /// Pixels of the folder when it was arranged.
    area: f32,
}

/// An earlier layout that the next one is to look like.
struct Earlier<'a> {
    blocks: &'a [Block],
    groups: HashMap<u32, &'a Group>,
}

#[derive(Clone, Copy)]
struct Item {
    node: u32,
    /// How much room it gets, which includes what is gone.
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
    /// How much of the total is there.
    there: u64,
}

impl Contents {
    pub fn forget(&mut self, news: &News) {
        if news.all {
            self.folders.clear();
        } else if self.folders.len() < news.folders.len() {
            self.folders.retain(|f, _| !news.folders.contains(f));
        } else {
            news.folders.iter().for_each(|f| drop(self.folders.remove(f)));
        }
    }

    fn of(&mut self, disk: &Disk, folder: u32) -> &Folder {
        self.folders.entry(folder).or_insert_with(|| {
            let mut there = 0;
            let children = disk.children(folder).map(|node| {
                there += disk.bytes(node);
                Item { node, bytes: disk.room(node) }
            });
            let mut items: Vec<Item> = children.filter(|i| i.bytes > 0).collect();
            items.sort_unstable_by_key(|i| (Reverse(i.bytes), i.node));
            let total = items.iter().map(|i| i.bytes).sum();
            Folder { items: items.into(), total, there }
        })
    }
}

impl Layout {
    pub fn new(disk: &Disk, contents: &mut Contents, location: u32, size: (f32, f32), m: &Metrics) -> Self {
        Self::make(disk, contents, location, size, m, None)
    }

    /// The same with the sizes of today. Everything stays where it is, more or
    /// less, except in folders that have changed too much for that.
    pub fn again(&self, disk: &Disk, contents: &mut Contents, m: &Metrics) -> Self {
        let groups = self.groups.iter().map(|g| (g.folder, g)).collect();
        let earlier = Earlier { blocks: &self.blocks, groups };
        Self::make(disk, contents, self.location, self.size, m, Some(&earlier))
    }

    fn make(
        disk: &Disk,
        contents: &mut Contents,
        location: u32,
        (width, height): (f32, f32),
        m: &Metrics,
        earlier: Option<&Earlier<'_>>,
    ) -> Self {
        let (blocks, groups) = Default::default();
        let mut out = Layout { location, size: (width, height), blocks, rearranged: false, groups };
        if !disk.is_folder(location) || width < 1.0 || height < 1.0 {
            return out;
        }
        let mut todo =
            vec![(follow(disk, location), Rect { x: 0.0, y: 0.0, w: width, h: height }, 0u16, 0u32)];
        while let Some((folder, area, depth, branch)) = todo.pop() {
            let from = out.blocks.len();
            let as_before = earlier.and_then(|e| {
                let group = e.groups.get(&folder)?;
                let old = &e.blocks[group.blocks.clone()];
                let growth = area.area() / group.area;
                let fits = (1.0 / GROWTH..GROWTH).contains(&growth)
                    && refill(disk, contents, folder, area, m, old, &mut out.blocks);
                fits.then_some(group.area)
            });
            out.rearranged |= from == 0 && as_before.is_none();
            let arranged = as_before.unwrap_or_else(|| {
                fill(disk, contents, folder, area, m, &mut out.blocks);
                area.area()
            });
            out.groups.push(Group { folder, blocks: from..out.blocks.len(), area: arranged });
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
                if room < 12.0 * m.gap || disk.children(b.node).next().is_none() {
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
        let mut inside = disk.children(folder);
        match (inside.next(), inside.next()) {
            (Some(only), None) if disk.is_folder(only) => folder = only,
            _ => return folder,
        }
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
            smaller = rest(disk, folder, inside, large);
            items.push(Item { node: NONE, bytes });
        }
        let share = 1.0 / inside.total as f64;
        squarify(&items, &mut Room::new(area), scale, m.gap, |item, rect, row| {
            let (node, what) = if item.node == NONE { (folder, smaller) } else { (item.node, What::Item) };
            let share = (item.bytes as f64 * share) as f32;
            out.push(Block { node, rect, depth: 0, branch: 0, what, row, share });
        });
    }
    contents.items = items;
}

/// Everything in a folder that is not `shown` on its own.
fn rest(disk: &Disk, folder: u32, inside: &Folder, shown: &[Item]) -> What {
    let (mut by_kind, mut by_age) = disk.inside(folder, inside.there);
    for i in shown {
        by_kind.iter_mut().zip(disk.by_kind(i.node)).for_each(|(a, b)| *a -= b);
        by_age.iter_mut().zip(disk.by_age(i.node)).for_each(|(a, b)| *a -= b);
    }
    let bytes = inside.there - shown.iter().map(|i| disk.bytes(i.node)).sum::<u64>();
    What::Smaller { count: (inside.items.len() - shown.len()) as u32, bytes, by_kind, by_age }
}

/// Lays out what is directly inside one folder like the `old` blocks. Does
/// nothing if there is too much of a difference.
fn refill(
    disk: &Disk,
    contents: &mut Contents,
    folder: u32,
    area: Rect,
    m: &Metrics,
    old: &[Block],
    out: &mut Vec<Block>,
) -> bool {
    let inside = contents.of(disk, folder);
    if inside.total == 0 || old.is_empty() || area.w < 1.0 || area.h < 1.0 {
        return false;
    }
    let scale = f64::from(area.area()) / inside.total as f64;
    let least = (f64::from(m.min_area) / scale) as u64;
    let share = |bytes: u64| bytes as f64 / inside.total as f64;
    // What was there and still is. It may be a little small, so that nothing comes and goes all the time.
    let mut items = Vec::with_capacity(old.len() + 1);
    let mut rows = Vec::with_capacity(old.len() + 1);
    let mut drift = 0.0;
    let mut last = None;
    for b in old {
        if matches!(b.what, What::Smaller { .. }) {
            last = Some(b);
            continue;
        }
        let there = disk.tree.parent[b.node as usize] == folder;
        let bytes = if there { disk.room(b.node) } else { 0 };
        let stays = bytes > 0 && bytes >= least / 2;
        drift += (if stays { share(bytes) } else { 0.0 } - f64::from(b.share)).abs();
        if stays {
            items.push(Item { node: b.node, bytes });
            rows.push((b.row, b.share));
        }
    }
    let known = items.len();
    let large = inside.items.partition_point(|i| i.bytes >= least);
    if items.iter().filter(|i| i.bytes >= least).count() < large {
        let there: HashSet<u32> = items.iter().map(|i| i.node).collect();
        items.extend(inside.items[..large].iter().filter(|i| !there.contains(&i.node)));
        drift += items[known..].iter().map(|i| share(i.bytes)).sum::<f64>();
    }
    let bytes = inside.total - items.iter().map(|i| i.bytes).sum::<u64>();
    let enough = if last.is_some() { least / 2 } else { least };
    let smaller = (items.len() < inside.items.len() && bytes > 0 && bytes >= enough)
        .then(|| rest(disk, folder, inside, &items));
    drift += (smaller.map_or(0.0, |_| share(bytes)) - last.map_or(0.0, |b| f64::from(b.share))).abs();
    // What one gains the others lose, so everything counts twice.
    if drift / 2.0 > DRIFT {
        return false;
    }

    let mut room = Room::new(area);
    let mut put = |item: &Item, rect, row, share| {
        let (node, what) = match smaller {
            Some(smaller) if item.node == NONE => (folder, smaller),
            _ => (item.node, What::Item),
        };
        out.push(Block { node, rect, depth: 0, branch: 0, what, row, share });
    };
    let new = items.len() > known || smaller.is_some() && last.is_none();
    if let (Some(b), Some(_), false) = (last, smaller, new) {
        items.push(Item { node: NONE, bytes });
        rows.push((b.row, b.share));
    }
    // Whatever is new goes among the smallest, which are in the last row.
    let last = rows.last().map(|(row, _)| row.number).filter(|_| new);
    let fixed = last.map_or(rows.len(), |last| rows.partition_point(|(row, _)| row.number < last));
    let mut at = 0;
    while at < fixed {
        let row = rows[at].0;
        let end = at + rows[at..fixed].partition_point(|(r, _)| r.number == row.number);
        let sum = items[at..end].iter().map(|i| i.bytes as f64 * scale).sum();
        let mut i = at;
        room.row(&items[at..end], sum, scale, row.down, end == items.len(), m.gap, |item, rect| {
            put(item, rect, row, rows[i].1);
            i += 1;
        });
        at = end;
    }
    if new {
        let mut tail = items.split_off(fixed);
        tail.sort_by_key(|i| Reverse(i.bytes));
        if smaller.is_some() {
            tail.push(Item { node: NONE, bytes });
        }
        room.number = fixed.checked_sub(1).map_or(0, |i| rows[i].0.number + 1);
        squarify(&tail, &mut room, scale, m.gap, |item, rect, row| {
            put(item, rect, row, share(item.bytes) as f32)
        });
    }
    true
}

/// What is left of a folder while it is filled.
struct Room {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    /// Of the next row.
    number: u32,
}

impl Room {
    fn new(area: Rect) -> Self {
        let [x, y, w, h] = [area.x, area.y, area.w, area.h].map(f64::from);
        Self { x, y, w, h, number: 0 }
    }

    /// Fills one row. `sum` is how many pixels its items take. The last row takes
    /// what is left, so that rounding leaves no sliver.
    #[expect(clippy::too_many_arguments)]
    fn row(
        &mut self,
        items: &[Item],
        sum: f64,
        scale: f64,
        down: bool,
        last: bool,
        gap: f32,
        mut place: impl FnMut(&Item, Rect),
    ) {
        let Self { x, y, w, h, .. } = *self;
        let (across, side) = if down { (w, h) } else { (h, w) };
        let thickness = if last { across } else { (sum / side.max(1e-6)).min(across) };
        let mut along = 0.0;
        for item in items {
            let length = item.bytes as f64 * scale / thickness.max(1e-6);
            let (l, t, r, b) = if down {
                (x, y + along, x + thickness, y + along + length)
            } else {
                (x + along, y, x + along + length, y + thickness)
            };
            along += length;
            place(item, snap(l, t, r, b, gap));
        }
        if down {
            self.x += thickness;
            self.w -= thickness;
        } else {
            self.y += thickness;
            self.h -= thickness;
        }
        self.number += 1;
    }
}

/// Squarified treemap after Bruls, Huizing and van Wijk: rows are filled along
/// the shorter side for as long as that makes the blocks squarer.
fn squarify(items: &[Item], room: &mut Room, scale: f64, gap: f32, mut place: impl FnMut(&Item, Rect, Row)) {
    let mut start = 0;
    while start < items.len() {
        let side = room.w.min(room.h).max(1e-6);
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
        let row = Row { number: room.number, down: room.w >= room.h };
        let last = end == items.len();
        room.row(&items[start..end], sum, scale, row.down, last, gap, |item, rect| place(item, rect, row));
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

    /// Blocks are inside the ones they belong to, and next to all others.
    fn check(layout: &Layout) {
        let inside = |a: &Rect, b: &Rect| {
            a.x >= b.x - 0.6
                && a.y >= b.y - 0.6
                && a.x + a.w <= b.x + b.w + 0.6
                && a.y + a.h <= b.y + b.h + 0.6
        };
        let whole = Rect { x: 0.0, y: 0.0, w: layout.size.0, h: layout.size.1 };
        for (i, a) in layout.blocks.iter().enumerate() {
            assert!(inside(&a.rect, &whole), "{a:?}");
            assert!(layout.blocks[a.branch as usize].depth == 0);
            // Blocks at least 2 pixels wide have a visible gap, so no overlap is tolerated there.
            if a.rect.w < 2.0 || a.rect.h < 2.0 {
                continue;
            }
            for b in layout.blocks[i + 1..].iter().filter(|b| b.rect.w >= 2.0 && b.rect.h >= 2.0) {
                if overlap(&a.rect, &b.rect) {
                    assert!(b.depth > a.depth && inside(&b.rect, &a.rect), "{a:?}\n{b:?}");
                }
            }
        }
    }

    #[test]
    fn blocks_nest_without_overlapping() {
        let disk = crate::synthetic::disk(30_000);
        for scale in [1.0, 1.5, 2.0] {
            let m = Metrics::new(scale);
            let layout = Layout::new(&disk, &mut Contents::default(), disk.tree.root, (1200.0, 800.0), &m);
            assert!(layout.blocks.len() > 500);
            check(&layout);
        }
    }

    #[test]
    fn a_drive_in_use_keeps_its_arrangement() {
        for keep in [false, true] {
            use_drive(keep);
        }
    }

    fn use_drive(keep: bool) {
        const SIZE: (f32, f32) = (1200.0, 800.0);
        let mut busy = crate::synthetic::Busy::new(30_000);
        let mut disk = std::sync::Arc::new(crate::synthetic::disk(30_000));
        let mut live = fx_index::Live::new(&disk.tree);
        if keep {
            live.keep_gone();
        }
        let mut shown = disk.clone();
        let (m, root) = (Metrics { gap: 0.0, ..Metrics::new(1.0) }, disk.tree.root);
        let mut contents = Contents::default();
        let mut layout = Layout::new(&disk, &mut contents, root, SIZE, &m);
        let (mut moved, mut arranged, mut appeared) = (0, 0, false);
        for _ in 0..150 {
            let changes = busy.next();
            let news = crate::disk::apply(&mut disk, &mut shown, &mut live, &changes, None).unwrap();
            contents.forget(&news);
            let next = layout.again(&disk, &mut contents, &m);
            check(&next);
            let top = |l: &Layout| -> Vec<(u32, Rect)> {
                l.blocks.iter().take_while(|b| b.depth == 0).map(|b| (b.node, b.rect)).collect()
            };
            let (before, after) = (top(&layout), top(&next));
            // Everything on the drive has its share of the picture.
            let total: u64 = disk.children(root).map(|c| disk.room(c)).sum();
            for (node, rect) in after.iter().filter(|(_, r)| r.area() > 5000.0) {
                let share = disk.room(*node) as f32 / total as f32;
                let drawn = rect.area() / (SIZE.0 * SIZE.1);
                assert!((drawn / share - 1.0).abs() < 0.05, "{} {share} {drawn} {rect:?}", disk.name(*node));
            }
            appeared |= next.blocks.iter().any(|b| disk.name(b.node).starts_with("clip "));
            arranged += usize::from(next.rearranged);
            if !next.rearranged {
                let order = |all: &[(u32, Rect)]| all.iter().map(|(n, _)| *n).collect::<Vec<_>>();
                assert_eq!(order(&before), order(&after));
                moved += before.iter().zip(&after).filter(|(a, b)| (a.1.x - b.1.x).abs() > 60.0).count();
            }
            layout = next;
        }
        assert!(
            appeared && moved == 0 && arranged <= 3,
            "{appeared}, {moved} moved, {arranged} times arranged"
        );
        // Deleted folders are still there, but nothing is in them.
        let gone = |b: &&Block| disk.was(b.node).is_some_and(|w| w.folder);
        let gone: Vec<_> = layout.blocks.iter().filter(gone).collect();
        assert!(gone.iter().all(|b| b.what == What::Item) && gone.is_empty() != keep);
        // Without any changes nothing changes.
        let again = layout.again(&disk, &mut contents, &m);
        let same = |(a, b): (&Block, &Block)| (a.node, a.rect) == (b.node, b.rect);
        assert!(
            layout.blocks.len() == again.blocks.len() && layout.blocks.iter().zip(&again.blocks).all(same)
        );
    }

    #[test]
    fn area_follows_size() {
        let disk = crate::synthetic::disk(30_000);
        let mut m = Metrics::new(1.0);
        m.gap = 0.0;
        let layout = Layout::new(&disk, &mut Contents::default(), disk.tree.root, (2000.0, 1400.0), &m);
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
        let layout = Layout::new(&disk, &mut Contents::default(), disk.tree.root, (1200.0, 800.0), &m);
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
            Layout::new(&disk, &mut Contents::default(), disk.tree.root, (1200.0, 800.0), &Metrics::new(1.0));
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
            println!("{}, {} files", disk.path(at), disk.files(at));
            let mut contents = Contents::default();
            let mut layout =
                |width| Layout::new(&disk, &mut contents, at, (width, 2000.0), &Metrics::new(2.0));
            time("  layout, 3000 x 2000 pixels", &mut || drop(layout(3000.0)));
            time("  layout after resizing", &mut || drop(layout(2900.0)));
            time("  summary", &mut || {
                crate::summary::Summary::default().fill(&disk, &mut crate::View::new(at));
            });
            let folders = disk.children(follow(&disk, at)).filter(|&c| disk.is_folder(c));
            // Towards the many small files, which are the hard case.
            at = folders.max_by_key(|&c| disk.files(c)).unwrap();
        }
    }

    #[test]
    fn empty_and_tiny_areas() {
        let disk = crate::synthetic::disk(30_000);
        for (w, h) in [(0.0, 0.0), (1.0, 1.0), (3.0, 700.0), (700.0, 2.0), (f32::NAN, 5.0)] {
            Layout::new(&disk, &mut Contents::default(), disk.tree.root, (w, h), &Metrics::new(1.0));
        }
    }
}
