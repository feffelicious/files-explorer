//! The largest files, and the types of files, as lists in place of the treemap.

use crate::disk::{Disk, News, count_text, date_text, fate_in_full, fate_in_short, size_text, threads};
use crate::keys::{self, List, Part};
use crate::kinds::Kind;
use crate::pace::Pace;
use crate::theme::{self, Palette};
use crate::tree::offset_for;
use crate::treemap::{clipped, clipped_as, percent, text_at};
use crate::window::{Action, View};
use eframe::egui::{self, Align2, Key, Rect, Role, Sense, Stroke, Ui, WidgetInfo, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// How often the lists change while the drive is in use.
const EVERY: Duration = Duration::from_secs(2);
const ROW: f32 = 26.0;
const FILES: usize = 1000;
const LONGEST: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Map,
    Files,
    Types,
}

/// Something worked out in the background. Until it is ready the last one stays.
struct Later<T> {
    key: Option<(u64, u32)>,
    value: Option<T>,
    job: Option<(Receiver<T>, Instant)>,
    /// The drive has changed since.
    outdated: bool,
    pace: Pace,
}

impl<T> Default for Later<T> {
    fn default() -> Self {
        Self { key: None, value: None, job: None, outdated: false, pace: Pace::default() }
    }
}

impl<T: Send + 'static> Later<T> {
    /// `key` tells when to work it out again.
    fn get(
        &mut self,
        ctx: &egui::Context,
        key: (u64, u32),
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<&T> {
        let again = self.outdated && self.job.is_none() && self.pace.is_due(ctx);
        if self.key != Some(key) || again {
            self.key = Some(key);
            self.outdated = false;
            let (send, receive) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = send.send(work());
                ctx.request_repaint();
            });
            self.job = Some((receive, Instant::now()));
        }
        self.receive();
        self.value.as_ref()
    }

    fn receive(&mut self) {
        if let Some((value, started)) = self.job.as_ref().and_then(|(j, s)| Some((j.try_recv().ok()?, *s))) {
            self.value = Some(value);
            self.job = None;
            self.pace.done(started, EVERY);
        }
    }

    fn update(&mut self, news: &News) {
        // Whatever is ready by now is from before.
        self.receive();
        self.outdated |= self.key.is_some_and(|(_, location)| news.is_about(location));
    }
}

#[derive(Debug, Clone, PartialEq)]
struct TypeRow {
    /// In lower case. Empty for files without one.
    extension: String,
    /// What most of it is, as that can depend on the place.
    kind: Kind,
    files: u64,
    bytes: u64,
}

#[derive(Default)]
pub struct Lists {
    files: Later<Vec<u32>>,
    types: Later<Vec<TypeRow>>,
    /// How far the list of files is scrolled.
    offset: f32,
    /// The same for the list of types.
    types_offset: f32,
    /// The type that the keyboard is at.
    extension: Option<String>,
}

pub enum Wish {
    Do(Action),
    /// Show where files with this extension are.
    Find(String),
}

impl Lists {
    /// The drive has changed.
    pub fn update(&mut self, news: &News) {
        self.files.update(news);
        self.types.update(news);
        if let Some(files) = &mut self.files.value {
            if !news.replaced.is_empty() {
                files.iter_mut().for_each(|n| *n = news.replaced.get(n).copied().unwrap_or(*n));
            }
            if !news.gone.is_empty() {
                files.retain(|n| !news.gone.contains(n));
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, disk: &Arc<Disk>, view: &View, pane: Pane) -> Option<Wish> {
        let key = (disk.id, view.location);
        let (shared, location) = (disk.clone(), view.location);
        let palette = theme::palette(ui.visuals().dark_mode);
        ui.spacing_mut().item_spacing.y = 0.0;
        match pane {
            Pane::Map => None,
            Pane::Files => {
                let work = move || with_gone(&shared, location, FILES);
                let rows = self.files.get(ui.ctx(), key, work)?;
                files(ui, disk, view, rows, &mut self.offset, palette)
            }
            Pane::Types => {
                let rows = self.types.get(ui.ctx(), key, move || types_in(&shared, location))?;
                let place = (&mut self.extension, &mut self.types_offset);
                types(ui, rows, disk.bytes(view.location), place, palette)
            }
        }
    }
}

/// Draws the line with the names of the columns.
fn header(ui: &mut Ui, columns: &[(f32, Align2, &str)], palette: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let painter = ui.painter_at(rect);
    for &(x, align, text) in columns {
        let g = clipped(&painter, text, theme::regular(12.0), palette.quiet, 160.0);
        text_at(&painter, pos2(rect.left() + x, rect.center().y), align, g, palette.quiet);
    }
    painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, palette.line));
}

/// Names a row for screen readers and draws its background.
fn plate(ui: &Ui, row: usize, response: &egui::Response, selected: bool, label: &str, palette: &Palette) {
    response.widget_info(|| WidgetInfo::labeled(Role::ListBoxOption, true, label));
    keys::describe(response, |n| {
        n.set_selected(selected);
        n.set_position_in_set(row);
    });
    let plate = Part::Files.plate(response.rect);
    if selected {
        ui.painter().rect_filled(plate, 4.0, palette.selected);
    } else if response.hovered() {
        ui.painter().rect_filled(plate, 4.0, palette.hover);
    }
}

fn swatch(ui: &Ui, rect: Rect, kind: Kind, palette: &Palette) {
    let square = Rect::from_center_size(pos2(rect.left() + 21.0, rect.center().y), vec2(10.0, 10.0));
    ui.painter().rect_filled(square, 2.0, palette.kinds[kind as usize]);
}

fn files(
    ui: &mut Ui,
    disk: &Disk,
    view: &View,
    rows: &[u32],
    offset: &mut f32,
    palette: &Palette,
) -> Option<Wish> {
    let width = ui.available_width() - 14.0;
    let (dates, folders) = (width > 360.0, width > 480.0);
    let (changed, size) = (width, if dates { width - 92.0 } else { width });
    let room = size - 90.0 - 34.0;
    let names = if folders { room * 0.45 } else { room };
    let folder = 34.0 + names;
    let mut columns = vec![(34.0, Align2::LEFT_CENTER, "Name"), (size, Align2::RIGHT_CENTER, "Size on disk")];
    if folders {
        columns.push((folder, Align2::LEFT_CENTER, "Folder"));
    }
    if dates {
        columns.push((changed, Align2::RIGHT_CENTER, "Changed"));
    }
    header(ui, &columns, palette);
    let mut wish = None;
    let mut scrolled = egui::ScrollArea::vertical().auto_shrink(false);
    let area = ui.available_rect_before_wrap();
    let list = Part::Files.begin(ui, area, true);
    let mut to = view.at().filter(|_| list.arrived).and_then(|at| rows.iter().position(|&r| r == at));
    if let Some((row, action)) = step(ui, &list, view, rows) {
        wish = Some(Wish::Do(action));
        to = Some(row);
    }
    if let Some(offset) = to.and_then(|row| offset_for(row, ROW, *offset, ui.available_height())) {
        scrolled = scrolled.vertical_scroll_offset(offset);
    }
    let mut draw = |ui: &mut Ui, list: &mut List, range: Range<usize>| {
        for i in range {
            let node = rows[i];
            let was = disk.was(node);
            let ink = if was.is_some() { palette.quiet } else { palette.text };
            let (name, bytes) = (disk.name(node), size_text(disk.bytes_then(node)));
            let parent = disk.tree.parent[node as usize];
            let label = match was {
                Some(was) => format!("{name}, {}", fate_in_full(was)),
                None => format!("{name}, {bytes}, in {}", disk.path(parent)),
            };
            let (rect, response) = list.row(ui, node, ROW, view.at() == Some(node));
            plate(ui, i, &response, view.is_selected(node), &label, palette);
            if was.is_none() {
                swatch(ui, rect, disk.kind(node), palette);
            }
            let painter = ui.painter_at(rect);
            let y = rect.center().y;
            let put = |x: f32, align, text: &str, color, width| {
                let g = clipped(&painter, text, theme::regular(13.0), color, width);
                text_at(&painter, pos2(rect.left() + x, y), align, g, color);
            };
            let g = clipped_as(&painter, &name, (theme::regular(13.0), was.is_some()), ink, names - 12.0);
            text_at(&painter, pos2(rect.left() + 34.0, y), Align2::LEFT_CENTER, g, ink);
            if folders {
                put(folder, Align2::LEFT_CENTER, &disk.path(parent), palette.quiet, room - names - 12.0);
            }
            put(size, Align2::RIGHT_CENTER, &bytes, ink, 90.0);
            if dates {
                let date = date_text(disk.tree.modified[node as usize]).unwrap_or_default();
                let state = was.map(fate_in_short);
                put(changed, Align2::RIGHT_CENTER, state.unwrap_or(&date), ink, 90.0);
            }
            if response.secondary_clicked() {
                wish = Some(Wish::Do(Action::Menu(node)));
            } else if response.double_clicked() {
                wish = Some(Wish::Do(Action::Go(parent)));
            } else if response.clicked() {
                let held = ui.input(|i| i.modifiers);
                wish = Some(Wish::Do(view.pick(rows.iter().copied(), node, held)));
            }
            response.on_hover_ui(|ui| {
                if let Some(was) = was {
                    ui.label(fate_in_full(was));
                }
                ui.label(disk.path(node));
            });
        }
    };
    let all = |ui: &mut Ui, list: &mut List| {
        scrolled.show_rows(ui, ROW, rows.len(), |ui, range| draw(ui, list, range))
    };
    let out = list.show(ui, area, Some(rows.len()), all);
    *offset = out.state.clamped_offset().y;
    wish
}

/// The largest files, also those that are gone.
fn with_gone(disk: &Disk, location: u32, count: usize) -> Vec<u32> {
    let mut files = crate::summary::largest_files(disk, location, count);
    let gone: Vec<_> = disk.gone_from(location).filter(|(_, was)| !was.folder).collect();
    if gone.is_empty() {
        return files;
    }
    // One in the Recycle Bin is listed only once, by the name that it had.
    let bin = disk.recycle_bin();
    let twice: HashSet<u32> = gone.iter().filter(|(_, w)| w.recycled).map(|(_, w)| w.record()).collect();
    let in_bin = |n: u32| bin.is_some() && disk.ancestors(n).get(1).copied() == bin;
    files.retain(|&n| !twice.contains(&disk.tree.record[n as usize]) || !in_bin(n));
    files.extend(gone.iter().map(|(n, _)| *n));
    files.sort_by_key(|&n| std::cmp::Reverse(disk.bytes_then(n)));
    files.truncate(count);
    files
}

/// The row that the keys ask for in a list of files or folders, and what to do
/// with it.
pub fn step(ui: &Ui, list: &List, view: &View, rows: &[u32]) -> Option<(usize, Action)> {
    let page = keys::page(ui, ROW);
    let at = view.at().and_then(|s| rows.iter().position(|&r| r == s));
    let mut last: Option<(usize, Action)> = None;
    for (key, held) in list.presses(ui, &[&keys::STEPS[..], &[Key::Space]].concat()) {
        let at = last.as_ref().map(|l| l.0).or(at);
        if let Some(to) = keys::step(key, at, rows.len(), page) {
            let action = view.step(rows.iter().copied(), rows[to], held, last.as_ref().map(|l| &l.1));
            last = Some((to, action));
        } else if let Some(at) = at {
            last = Some((at, view.press(rows[at], held)));
        }
    }
    last
}

/// `place`: the type that the keyboard is at, and how far the list is scrolled.
fn types(
    ui: &mut Ui,
    rows: &[TypeRow],
    total: u64,
    (at, offset): (&mut Option<String>, &mut f32),
    palette: &Palette,
) -> Option<Wish> {
    let width = ui.available_width() - 14.0;
    let (counts, kinds) = (width > 360.0, width > 480.0);
    let bar_width = ((width - 480.0) * 0.6).clamp(0.0, 120.0);
    let (share, size, count) = (width, width - 60.0, width - 60.0 - 96.0);
    let bar = if counts { count - 90.0 } else { size - 90.0 } - bar_width;
    let kind = if kinds { 34.0 + (bar - 34.0) * 0.4 } else { bar };
    let mut columns = vec![
        (34.0, Align2::LEFT_CENTER, "Extension"),
        (size, Align2::RIGHT_CENTER, "Size on disk"),
        (share, Align2::RIGHT_CENTER, "Share"),
    ];
    if counts {
        columns.push((count, Align2::RIGHT_CENTER, "Files"));
    }
    if kinds {
        columns.push((kind, Align2::LEFT_CENTER, "Type"));
    }
    header(ui, &columns, palette);
    let most = rows.first().map_or(1, |r| r.bytes).max(1);
    let mut wish = None;
    let find = |r: &TypeRow| (!r.extension.is_empty()).then(|| Wish::Find(r.extension.clone()));
    let mut scrolled = egui::ScrollArea::vertical().auto_shrink(false);
    let area = ui.available_rect_before_wrap();
    let list = Part::Types.begin(ui, area, false);
    let page = keys::page(ui, ROW);
    for (key, _) in list.presses(ui, &[&keys::STEPS[..], &[Key::Enter, Key::Space]].concat()) {
        let now = at.as_ref().and_then(|at| rows.iter().position(|r| r.extension == *at));
        if let Some(to) = keys::step(key, now, rows.len(), page) {
            *at = Some(rows[to].extension.clone());
            if let Some(offset) = offset_for(to, ROW, *offset, ui.available_height()) {
                scrolled = scrolled.vertical_scroll_offset(offset);
            }
        } else if let Some(now) = now {
            wish = find(&rows[now]);
        }
    }
    let mut draw = |ui: &mut Ui, list: &mut List, range: Range<usize>| {
        for i in range {
            let r = &rows[i];
            let none = r.extension.is_empty();
            let name = if none { "No extension".to_owned() } else { format!(".{}", r.extension) };
            let bytes = size_text(r.bytes);
            let part = percent(r.bytes, total);
            let files = count_text(r.files);
            let label = format!("{name}, {}, {bytes}, {part}, {files} files", r.kind.label());
            let (rect, response) = list.row(ui, &r.extension, ROW, at.as_ref() == Some(&r.extension));
            plate(ui, i, &response, false, &label, palette);
            swatch(ui, rect, r.kind, palette);
            let painter = ui.painter_at(rect);
            let y = rect.center().y;
            let put = |x: f32, align, text: &str, color, width| {
                let g = clipped(&painter, text, theme::regular(13.0), color, width);
                text_at(&painter, pos2(rect.left() + x, y), align, g, color);
            };
            put(34.0, Align2::LEFT_CENTER, &name, palette.text, kind - 40.0);
            if kinds {
                put(kind, Align2::LEFT_CENTER, r.kind.label(), palette.quiet, bar - kind - 12.0);
            }
            if counts {
                put(count, Align2::RIGHT_CENTER, &files, palette.text, 90.0);
            }
            put(size, Align2::RIGHT_CENTER, &bytes, palette.text, 90.0);
            put(share, Align2::RIGHT_CENTER, &part, palette.text, 60.0);
            // Longest for the first, so that differences further down can be seen.
            let length = bar_width * (r.bytes as f64 / most as f64) as f32;
            if length >= 1.0 {
                let from = pos2(rect.left() + bar, y - 3.0);
                let filled = Rect::from_min_size(from, vec2(length, 6.0));
                painter.rect_filled(filled, 2.0, palette.kinds[r.kind as usize]);
            }
            if !none && response.on_hover_text("Click to see where they are").clicked() {
                wish = find(r);
            }
        }
    };
    let all = |ui: &mut Ui, list: &mut List| {
        scrolled.show_rows(ui, ROW, rows.len(), |ui, range| draw(ui, list, range))
    };
    let out = list.show(ui, area, Some(rows.len()), all);
    *offset = out.state.clamped_offset().y;
    wish
}

/// The part after the last dot, if it looks like a file type.
fn extension(name: &[u8]) -> &[u8] {
    let after =
        name.iter().rposition(|&b| b == b'.').filter(|&dot| dot > 0).map_or(&[][..], |d| &name[d + 1..]);
    let fits =
        after.len() <= LONGEST && after.iter().all(|b| b.is_ascii_alphanumeric() || b"_-~+$#".contains(b));
    if fits { after } else { &[] }
}

/// Everything below a folder that the filter lets through, by extension, largest first.
fn types_in(disk: &Disk, location: u32) -> Vec<TypeRow> {
    type Key = [u8; LONGEST];
    #[derive(Clone, Copy, Default)]
    struct Sum {
        files: u64,
        bytes: u64,
        kinds: [u64; crate::kinds::COUNT],
    }
    let tree = &disk.tree;
    let mut inside = vec![false; disk.slots()];
    for (i, f) in disk.folders() {
        inside[i] = f == location || disk.slot(tree.parent[f as usize]).is_some_and(|up| inside[up]);
    }
    let chunk = tree.len().div_ceil(threads()).max(1);
    let parts: Vec<HashMap<Key, Sum>> = std::thread::scope(|s| {
        let count = |from: usize| {
            let inside = &inside;
            move || {
                let mut sums = HashMap::<Key, Sum>::new();
                for n in from..(from + chunk).min(tree.len()) {
                    let node = n as u32;
                    if disk.is_folder(node)
                        || !disk.is_shown(node)
                        || !disk.slot(tree.parent[n]).is_some_and(|up| inside[up])
                    {
                        continue;
                    }
                    let ext = extension(tree.name(node));
                    let mut key = [0; LONGEST];
                    key[..ext.len()].copy_from_slice(ext);
                    key.make_ascii_lowercase();
                    let sum = sums.entry(key).or_default();
                    // Another name of a file elsewhere is no file of its own.
                    sum.files += u64::from(tree.files[n]);
                    sum.bytes += tree.allocated[n];
                    sum.kinds[disk.kind(node) as usize] += tree.allocated[n] + 1;
                }
                sums
            }
        };
        let threads: Vec<_> = (0..tree.len()).step_by(chunk).map(|from| s.spawn(count(from))).collect();
        threads.into_iter().map(|t| t.join().expect("no panic")).collect()
    });
    let mut all = HashMap::<Key, Sum>::new();
    for (key, part) in parts.into_iter().flatten() {
        let sum = all.entry(key).or_default();
        sum.files += part.files;
        sum.bytes += part.bytes;
        sum.kinds.iter_mut().zip(part.kinds).for_each(|(a, b)| *a += b);
    }
    let mut rows: Vec<TypeRow> = all
        .into_iter()
        .filter(|(_, sum)| sum.files > 0)
        .map(|(key, sum)| TypeRow {
            extension: String::from_utf8_lossy(&key).trim_end_matches('\0').to_owned(),
            kind: Kind::from_index(crate::disk::largest(&sum.kinds) as u8),
            files: sum.files,
            bytes: sum.bytes,
        })
        .collect();
    rows.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.extension.cmp(&b.extension)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::Query;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn extensions_are_recognised() {
        for (name, ext) in [
            ("a.mp4", "mp4"),
            ("a.b.GZ", "GZ"),
            ("none", ""),
            (".gitignore", ""),
            ("Version 2. final draft", ""),
            ("a.averyveryverylongone", ""),
            ("a.", ""),
        ] {
            assert_eq!(extension(name.as_bytes()), ext.as_bytes(), "{name}");
        }
    }

    #[test]
    fn types_add_up_to_the_files_below() {
        let disk = crate::synthetic::disk(20_000);
        let filtered = disk.filter(&Query::parse("a -type:video").unwrap(), &AtomicBool::new(false)).unwrap();
        for disk in [&disk, &filtered] {
            for (_, folder) in disk.folders().take(40) {
                let rows = types_in(disk, folder);
                assert_eq!(rows.iter().map(|r| r.files).sum::<u64>(), u64::from(disk.files(folder)));
                assert!(rows.is_sorted_by(|a, b| a.bytes >= b.bytes));
                let own = disk.bytes(folder) - rows.iter().map(|r| r.bytes).sum::<u64>();
                // What is left belongs to the folders themselves.
                assert!(own <= u64::from(disk.folders_in(folder) + 1) * (1 << 20), "{own}");
            }
        }
        assert!(types_in(&filtered, filtered.tree.root).iter().all(|r| r.extension != "mp4"));
    }
}
