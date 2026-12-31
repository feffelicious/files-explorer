//! What uses the space in the current location.

use crate::disk::{AGE_LABELS, Disk, News, count_text, size_text};
use crate::keys::{self, List, Part};
use crate::kinds;
use crate::layout::follow;
use crate::pace::Pace;
use crate::past::in_total;
use crate::theme::{self, Palette};
use crate::treemap::{self, BRANCHES, clipped, percent, text_at};
use crate::words::{BIN, DRIVE};
use crate::{Action, ColorBy, Pane, View, views};
use eframe::egui::{self, Align2, Color32, Key, Rect, Role, Sense, Ui, WidgetInfo, pos2, vec2};
use fx_index::NONE;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::time::{Duration, Instant};

const LISTED: usize = 6;
const LINE: f32 = 24.0;
/// How often the lists change while the drive is in use.
const EVERY: Duration = Duration::from_secs(1);

/// Nothing until it is drawn for the first time.
#[derive(Default)]
pub struct Summary {
    disk: u64,
    location: u32,
    /// The folder that the colours by folder are for.
    inside: u32,
    /// Everything directly inside it that has no colour of its own.
    others: u64,
    folders: Vec<u32>,
    files: Vec<u32>,
    outdated: bool,
    pace: Pace,
    /// The colour that the keyboard is at.
    category: Option<usize>,
}

impl Summary {
    /// The drive has changed.
    pub fn update(&mut self, news: &News) {
        self.outdated |= news.is_about(self.location);
        if self.folders.iter().chain(&self.files).any(|n| news.gone.contains(n)) {
            self.pace = Pace::default();
        }
    }

    pub fn fill(&mut self, disk: &Disk, view: &mut View) {
        let start = Instant::now();
        let inside = follow(disk, view.location);
        let mut branches: Vec<u32> = disk.children(inside).collect();
        branches.sort_unstable_by_key(|&n| (Reverse(disk.bytes(n)), n));
        // Each keeps its colour for as long as it is there, also when others get larger.
        if (self.disk, self.location, self.inside) != (disk.id, view.location, inside) {
            view.branches = [NONE; BRANCHES];
        }
        for colored in &mut view.branches {
            if !branches.contains(colored) {
                *colored = NONE;
            }
        }
        for i in 0..BRANCHES {
            if view.branches[i] == NONE {
                let next = branches.iter().find(|n| !view.branches.contains(n));
                view.branches[i] = next.copied().unwrap_or(NONE);
            }
        }
        let others = branches.iter().filter(|n| !view.branches.contains(n)).map(|&n| disk.bytes(n)).sum();
        let folders = branches.iter().filter(|&&n| disk.is_folder(n) && disk.bytes(n) > 0).take(LISTED);
        self.folders = folders.map(|&n| pass_through(disk, n)).collect();
        self.files = largest_files(disk, view.location, LISTED);
        (self.disk, self.location, self.inside, self.others) = (disk.id, view.location, inside, others);
        self.outdated = false;
        self.pace.done(start, EVERY);
    }

    /// `more`: how much more it is than at an earlier time, and which time that
    /// is. `safe`: how much is probably safe to remove. `bin`: how much is in the
    /// Recycle Bin.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        disk: &Disk,
        view: &mut View,
        more: Option<(i64, String)>,
        safe: Option<u64>,
        bin: u64,
    ) -> Option<Action> {
        let another = (self.location, self.disk) != (view.location, disk.id);
        if another || self.outdated && self.pace.is_due(ui.ctx()) {
            self.fill(disk, view);
        }
        let palette = theme::palette(ui.visuals().dark_mode);
        let scroll = egui::ScrollArea::vertical().auto_shrink(false);
        let shown = scroll.show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 14)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                // What is not always there gets a place of its own. Otherwise what
                // follows would become something else for the keyboard.
                ui.push_id("usage", |ui| self.usage(ui, disk, bin, palette));
                let mut link = |text: Option<String>, about: &str, pane: Pane, list: Part| {
                    let part = ui.push_id(about, |ui| {
                        let text = text?;
                        ui.add_space(6.0);
                        let link = egui::Link::new(palette.link_text(text));
                        let clicked = ui.add(link).on_hover_text(about).clicked();
                        clicked.then(|| {
                            // The keyboard goes along.
                            ui.memory_mut(|m| m.request_focus(list.id()));
                            Action::Show(pane)
                        })
                    });
                    part.inner
                };
                let text = more.map(|(more, since)| format!("{} since {since}", in_total(more)));
                let changes = link(text, "Click to see what has changed", Pane::Changes, Part::Changes);
                // Less is not worth a line of its own.
                let text = safe.filter(|&bytes| bytes >= 1 << 30);
                let text = text.map(|bytes| format!("{} probably safe to remove", size_text(bytes)));
                let cleanup = link(text, "Click to see what it is", Pane::Cleanup, Part::Cleanup);
                ui.add_space(20.0);
                self.legend(ui, disk, view, palette);
                let folder = self.list(ui, disk, view, palette, Part::TopFolders, &self.folders);
                let file = self.list(ui, disk, view, palette, Part::TopFiles, &self.files);
                changes.or(cleanup).or(file).or(folder)
            })
        });
        shown.inner.inner
    }

    fn usage(&self, ui: &mut Ui, disk: &Disk, bin: u64, palette: &Palette) {
        let here = disk.bytes(self.location);
        let whole_drive = self.location == disk.tree.root;
        let width = ui.available_width();
        let name = disk.name(self.location);
        // A folder that was scanned on its own is known by its full path, which is too long here.
        let name = match name.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next() {
            Some(last) if last.ends_with(':') && whole_drive => format!("Drive {last}"),
            Some(last) if whole_drive => last.to_owned(),
            _ => name,
        };
        let g = clipped(ui.painter(), &name, theme::strong(20.0), palette.text, width);
        ui.label(g);
        ui.add_space(4.0);
        let files = count_text(disk.files(self.location).into());
        let quiet = |ui: &mut Ui, text: String| ui.label(egui::RichText::new(text).color(palette.quiet));
        let which = if disk.is_filtered() { "matching files" } else { "files" };
        quiet(ui, format!("{} in {files} {which}", size_text(here)));
        let Some((capacity, used)) = disk.capacity else { return };
        let whole_drive = whole_drive && !disk.is_filtered();
        ui.add_space(12.0);
        // The whole drive, with the part you are looking at picked out.
        let (rect, _) = ui.allocate_exact_size(vec2(width, 10.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 3.0, palette.track());
        let part = |bytes: u64| rect.width() * (bytes as f64 / capacity.max(1) as f64).min(1.0) as f32;
        let bar = |width: f32, color: Color32| {
            painter.rect_filled(Rect::from_min_size(rect.min, vec2(width.max(2.0), 10.0)), 3.0, color);
        };
        bar(part(used), theme::mix(palette.window, palette.text, if whole_drive { 0.75 } else { 0.32 }));
        if !whole_drive {
            bar(part(here), palette.text);
        }
        ui.add_space(6.0);
        let free = capacity.saturating_sub(used);
        quiet(
            ui,
            if whole_drive {
                format!("{} free of {}", size_text(free), size_text(capacity))
            } else {
                format!("{} of the {DRIVE}, {} free", percent(here, capacity), size_text(free))
            },
        );
        // An empty one still has folders.
        if whole_drive && bin >= 1 << 20 {
            quiet(ui, format!("{} in the {BIN}", size_text(bin)));
        }
    }

    /// Doubles as the key to the treemap's colours. Click a row to pick it out.
    fn legend(&mut self, ui: &mut Ui, disk: &Disk, view: &mut View, palette: &Palette) {
        // A fixed height, so that the text lines up with the buttons after it.
        let row = vec2(ui.available_width(), 28.0);
        ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(egui::RichText::new("Colour by").color(palette.quiet));
            ui.add_space(4.0);
            for (by, label) in [(ColorBy::Type, "Type"), (ColorBy::Age, "Age"), (ColorBy::Folder, "Folder")] {
                let on = view.color_by == by;
                let mut text = egui::RichText::new(label);
                if on {
                    text = text.font(theme::strong(13.0));
                }
                let response = ui.add(egui::Button::selectable(on, text).corner_radius(4.0));
                keys::describe(&response, |n| n.set_label(format!("Colour by {}", label.to_lowercase())));
                if response.clicked() {
                    view.color_by = by;
                    view.highlight = None;
                }
            }
        });
        ui.add_space(8.0);
        let mut rows: Vec<(usize, String, u64)> = match view.color_by {
            ColorBy::Type => {
                let t = disk.by_kind(self.location);
                kinds::ALL.iter().map(|&k| (k as usize, k.label().to_owned(), t[k as usize])).collect()
            }
            ColorBy::Age => {
                let t = disk.by_age(self.location);
                AGE_LABELS.iter().enumerate().map(|(i, l)| (i, (*l).to_owned(), t[i])).collect()
            }
            ColorBy::Folder => {
                let own = view.branches.iter().enumerate().filter(|(_, n)| **n != NONE);
                let mut own: Vec<_> = own.map(|(i, &n)| (i, disk.name(n), disk.bytes(n))).collect();
                own.sort_by_key(|(_, _, bytes)| Reverse(*bytes));
                own.push((BRANCHES, "Everything else".to_owned(), self.others));
                own
            }
        };
        rows.retain(|(_, _, bytes)| *bytes > 0);
        if view.color_by == ColorBy::Type {
            // Colours belong to types, so sorting does not change them.
            rows.sort_by_key(|(i, _, bytes)| (*i == kinds::Kind::Other as usize, Reverse(*bytes)));
        }
        let total: u64 = rows.iter().map(|r| r.2).sum();
        self.stack(ui, view, palette, &rows, total);
        ui.add_space(6.0);
        let (list, area) = begin(ui, Part::Colours, rows.len());
        for (key, _) in list.presses(ui, &[&keys::STEPS[..], &[Key::Enter, Key::Space]].concat()) {
            let now = rows.iter().position(|r| Some(r.0) == self.category);
            if let Some(to) = keys::step(key, now, rows.len(), rows.len()) {
                self.category = Some(rows[to].0);
                ui.scroll_to_rect(line(area, to), None);
            } else if now.is_some() {
                view.highlight = self.category.filter(|_| view.highlight != self.category);
            }
        }
        list.show(ui, ui.clip_rect(), Some(rows.len()), |ui, list| {
            for (i, (category, label, bytes)) in rows.into_iter().enumerate() {
                let on = view.highlight == Some(category);
                let faded = view.highlight.is_some() && !on;
                let color = treemap::color(palette, view.color_by, category);
                let row = list.row(ui, category, LINE, self.category == Some(category));
                let texts = [&label, "", &size_text(bytes)];
                let response = entry(ui, palette, row, i, texts, Some(color), on, faded);
                if response.clicked() {
                    view.highlight = if on { None } else { Some(category) };
                    self.category = Some(category);
                }
            }
        });
    }

    fn stack(&self, ui: &mut Ui, view: &View, palette: &Palette, rows: &[(usize, String, u64)], total: u64) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 12.0), Sense::hover());
        let gap = 2.0;
        let shown: Vec<_> = rows.iter().filter(|r| r.2 as f64 / total.max(1) as f64 > 0.004).collect();
        let sum: u64 = shown.iter().map(|r| r.2).sum();
        let room = rect.width() - gap * (shown.len().max(1) - 1) as f32;
        let mut x = rect.left();
        for (category, _, bytes) in shown {
            let width = room * (*bytes as f64 / sum.max(1) as f64) as f32;
            let faded = view.highlight.is_some_and(|h| h != *category);
            let color = treemap::color(palette, view.color_by, *category);
            let color = if faded { theme::mix(palette.window, color, 0.2) } else { color };
            ui.painter().rect_filled(Rect::from_min_size(pos2(x, rect.top()), vec2(width, 12.0)), 2.0, color);
            x += width + gap;
        }
    }

    fn list(
        &self,
        ui: &mut Ui,
        disk: &Disk,
        view: &View,
        palette: &Palette,
        part: Part,
        nodes: &[u32],
    ) -> Option<Action> {
        if nodes.is_empty() {
            return None;
        }
        ui.add_space(20.0);
        ui.label(egui::RichText::new(part.name()).font(theme::strong(14.0)));
        ui.add_space(4.0);
        let mut action = None;
        let (list, area) = begin(ui, part, nodes.len());
        if let Some((to, wanted)) = views::step(ui, &list, view, nodes) {
            action = Some(wanted);
            ui.scroll_to_rect(line(area, to), None);
        }
        let mut draw = |ui: &mut Ui, list: &mut List, i: usize, n: u32| {
            let parent = disk.tree.parent[n as usize];
            // Say where it is, unless that is right here.
            let direct = parent == self.location || parent == fx_index::NONE;
            let place = match disk.ancestors(n).get(1) {
                _ if direct => String::new(),
                // The folder has the number of the account as its name.
                Some(&top) if Some(top) == disk.recycle_bin() => BIN.to_owned(),
                _ => disk.name(parent),
            };
            let row = list.row(ui, n, LINE, view.at() == Some(n));
            let texts = [&disk.name(n), &place[..], &size_text(disk.bytes(n))];
            let response = entry(ui, palette, row, i, texts, None, view.is_selected(n), false);
            let response = response.on_hover_text(disk.path(n));
            if response.secondary_clicked() {
                action = Some(Action::Menu(n));
            } else if response.double_clicked() {
                action = Some(Action::Go(if disk.is_folder(n) { n } else { parent }));
            } else if response.clicked() {
                action = Some(view.pick(nodes.iter().copied(), n, ui.input(|i| i.modifiers)));
            }
        };
        list.show(ui, ui.clip_rect(), Some(nodes.len()), |ui, list| {
            nodes.iter().enumerate().for_each(|(i, &n)| draw(ui, list, i, n));
        });
        action
    }
}

/// Makes room for a list with so many rows, and says where that is.
fn begin(ui: &Ui, part: Part, rows: usize) -> (List, Rect) {
    let area = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), rows as f32 * LINE));
    let list = part.begin(ui, area, false);
    if list.arrived {
        ui.scroll_to_rect(area, None);
    }
    (list, area)
}

fn line(area: Rect, row: usize) -> Rect {
    Rect::from_min_size(area.min + vec2(0.0, row as f32 * LINE), vec2(area.width(), LINE))
}

/// Draws a row: its name, where that is, and its size.
#[expect(clippy::too_many_arguments)]
fn entry(
    ui: &Ui,
    palette: &Palette,
    (rect, response): (Rect, egui::Response),
    row: usize,
    [name, place, size]: [&str; 3],
    color: Option<Color32>,
    on: bool,
    faded: bool,
) -> egui::Response {
    response.widget_info(|| {
        let place = if place.is_empty() { String::new() } else { format!(", in {place}") };
        WidgetInfo::labeled(Role::ListBoxOption, true, format!("{name}, {size}{place}"))
    });
    keys::describe(&response, |n| {
        n.set_selected(on);
        n.set_position_in_set(row);
    });
    let plate = Part::TopFiles.plate(rect);
    let painter = ui.painter();
    theme::plate(painter, plate, 4, on, response.hovered(), palette);
    let ink = if faded { palette.quiet } else { palette.text };
    let mut x = rect.left();
    if let Some(color) = color {
        let swatch = Rect::from_center_size(pos2(x + 5.0, rect.center().y), vec2(10.0, 10.0));
        painter.rect_filled(swatch, 2.0, if faded { theme::mix(palette.window, color, 0.35) } else { color });
        x += 18.0;
    }
    let y = rect.center().y;
    let g = clipped(painter, size, theme::regular(13.0), ink, 100.0);
    let left = rect.right() - g.size().x;
    text_at(painter, pos2(rect.right(), y), Align2::RIGHT_CENTER, g, ink);
    let g = clipped(painter, name, theme::regular(13.0), ink, left - x - 10.0);
    let end = x + g.size().x + 7.0;
    text_at(painter, pos2(x, y), Align2::LEFT_CENTER, g, ink);
    if !place.is_empty() && left - end > 40.0 {
        let g = clipped(painter, place, theme::regular(12.0), palette.quiet, left - end - 10.0);
        text_at(painter, pos2(end, y + 0.5), Align2::LEFT_CENTER, g, palette.quiet);
    }
    response
}

/// Follows a folder down for as long as one folder inside holds nearly all of it.
fn pass_through(disk: &Disk, mut folder: u32) -> u32 {
    let least = 0.9 * disk.bytes(folder) as f64;
    loop {
        let big = disk.children(folder).filter(|&c| disk.is_folder(c)).max_by_key(|&c| disk.bytes(c));
        match big {
            Some(c) if disk.bytes(c) as f64 >= least => folder = c,
            _ => return folder,
        }
    }
}

/// Goes straight down to the largest files, as every folder knows how large its largest one is.
pub fn largest_files(disk: &Disk, folder: u32, count: usize) -> Vec<u32> {
    let mut todo = BinaryHeap::from([(disk.largest_file(folder), folder)]);
    let mut out = Vec::new();
    while let Some((bytes, node)) = todo.pop() {
        if bytes == 0 || out.len() == count {
            break;
        }
        if disk.is_folder(node) {
            todo.extend(disk.children(node).map(|c| (disk.largest_file(c), c)));
        } else {
            out.push(node);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_files_match_a_full_sort() {
        let disk = crate::synthetic::disk(40_000);
        let folders = disk.tree.folders_from_root();
        for &folder in folders.iter().take(40).chain(folders.iter().step_by(500)) {
            let mut all: Vec<u64> = Vec::new();
            let mut todo = vec![folder];
            while let Some(n) = todo.pop() {
                for c in disk.children(n) {
                    if disk.is_folder(c) { todo.push(c) } else { all.push(disk.bytes(c)) }
                }
            }
            all.retain(|&b| b > 0);
            all.sort_unstable_by(|a, b| b.cmp(a));
            all.truncate(6);
            let found: Vec<u64> = largest_files(&disk, folder, 6).iter().map(|&n| disk.bytes(n)).collect();
            assert_eq!(found, all, "{}", disk.path(folder));
        }
    }

    #[test]
    fn top_folders_skip_the_ones_that_only_lead_on() {
        let disk = crate::synthetic::disk(40_000);
        let (mut summary, mut view) = (Summary::default(), View::new(disk.tree.root));
        summary.fill(&disk, &mut view);
        let names: Vec<String> = summary.folders.iter().map(|&n| disk.name(n)).collect();
        assert!(
            names.contains(&"Game Library".to_owned()) && names.contains(&"Anna".to_owned()),
            "{names:?}"
        );
        assert!(!names.contains(&"Users".to_owned()));
    }
}
