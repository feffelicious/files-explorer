//! The folder tree: only the rows on screen are laid out.

use crate::date::date_text;
use crate::disk::{Disk, News, count_text, fate_in_full, fate_in_short, size_text};
use crate::keys::{self, List, Part};
use crate::pace::Pace;
use crate::theme::{self, Palette};
use crate::treemap::{clipped, clipped_as, text_at};
use crate::{Action, View};
use eframe::egui::{self, Align2, Key, Role, Sense, Stroke, Ui, WidgetInfo, accesskit, pos2, vec2};
use std::collections::HashSet;
use std::time::{Duration, Instant};

const ROW: f32 = 26.0;
/// How often rows change places while the drive is in use.
const EVERY: Duration = Duration::from_secs(1);
/// Less if a name would not fit otherwise.
const INDENT: f32 = 14.0;
const BAR: f32 = 52.0;

pub struct Tree {
    /// Which disk the rows are from.
    disk: u64,
    /// Sorted by this, and whether the largest comes first.
    order: (Column, bool),
    expanded: HashSet<u32>,
    rows: Vec<Row>,
    /// Where the keyboard was in the last frame.
    at: Option<u32>,
    scroll_to: Option<usize>,
    offset: f32,
    /// Scroll to `offset` once.
    restore: bool,
    /// The largest depth among the rows.
    deepest: u16,
    /// The rows are from before the last change.
    outdated: bool,
    pace: Pace,
    /// Under the pointer.
    hovered: Option<u32>,
}

struct Row {
    node: u32,
    depth: u16,
}

impl Tree {
    pub fn new(disk: &Disk) -> Self {
        let expanded = HashSet::from([disk.tree.root]);
        let mut tree = Self {
            disk: disk.id,
            order: (Column::Bytes, true),
            expanded,
            rows: Vec::new(),
            at: None,
            scroll_to: None,
            offset: 0.0,
            deepest: 0,
            restore: false,
            outdated: false,
            pace: Pace::default(),
            hovered: None,
        };
        tree.list(disk);
        tree
    }

    /// Puts what is inside one folder in the chosen order.
    fn sort(&self, disk: &Disk, nodes: &mut [u32]) {
        let (column, downwards) = self.order;
        let number = |n: u32| match column {
            Column::Name => 0,
            Column::Bytes => disk.room(n),
            Column::Files => u64::from(disk.files(n)),
            Column::Folders => u64::from(disk.folders_in(n)),
            Column::Size => disk.size(n),
            // Not shown for folders.
            Column::Changed if disk.is_folder(n) => 0,
            Column::Changed => disk.tree.modified[n as usize],
        };
        if column == Column::Name {
            nodes.sort_by_cached_key(|&n| String::from_utf8_lossy(disk.tree.name(n)).to_lowercase());
        } else {
            nodes.sort_by_cached_key(|&n| (number(n), std::cmp::Reverse(n)));
        }
        if downwards {
            nodes.reverse();
        }
        if column == Column::Name {
            // Folders first, as in Explorer. This keeps the order within both groups.
            nodes.sort_by_key(|&n| !disk.is_folder(n));
        }
    }

    /// Rebuilds the list of rows from what is expanded.
    fn list(&mut self, disk: &Disk) {
        self.disk = disk.id;
        self.rows.clear();
        self.deepest = 0;
        let mut todo = vec![Row { node: disk.tree.root, depth: 0 }];
        let mut children = Vec::new();
        while let Some(row) = todo.pop() {
            if self.expanded.contains(&row.node) {
                children.extend(disk.children(row.node));
                self.sort(disk, &mut children);
                // The last one pushed is the next one listed.
                children.reverse();
                todo.extend(children.drain(..).map(|node| Row { node, depth: row.depth + 1 }));
            }
            self.deepest = self.deepest.max(row.depth);
            self.rows.push(row);
        }
    }

    /// The drive has changed.
    pub fn update(&mut self, news: &News) {
        if !(news.gone.is_empty() && news.replaced.is_empty()) {
            self.expanded.retain(|n| !news.gone.contains(n) && !news.replaced.contains_key(n));
            let mut lost = false;
            for r in &mut self.rows {
                if let Some(&mark) = news.replaced.get(&r.node) {
                    r.node = mark;
                    lost = true;
                }
                lost |= news.gone.contains(&r.node);
            }
            if lost {
                self.pace = Pace::default();
            }
        }
        self.outdated |= self.expanded.iter().any(|&n| news.is_about(n));
    }

    /// Lists everything again, without moving the row that the user looks at.
    fn list_in_place(&mut self, disk: &Disk) {
        let start = Instant::now();
        let first = (self.offset / ROW).ceil() as usize;
        let hovered = self.hovered.and_then(|n| self.rows.iter().position(|r| r.node == n));
        let old: Vec<u32> = self.rows.iter().map(|r| r.node).collect();
        self.list(disk);
        self.outdated = false;
        self.pace.done(start, EVERY);
        let Some(from) = hovered.or((self.offset > 0.0).then_some(first)) else { return };
        // The next one if that one is gone.
        let new = |node: &u32| self.rows.iter().position(|r| r.node == *node);
        if let Some((i, to)) = old.iter().enumerate().skip(from).find_map(|(i, n)| Some((i, new(n)?)))
            && i != to
        {
            self.offset = (self.offset + (to as f32 - i as f32) * ROW).max(0.0);
            self.restore = true;
        }
    }

    pub fn expand(&mut self, disk: &Disk, nodes: impl IntoIterator<Item = u32>) {
        let before = self.expanded.len();
        self.expanded.extend(nodes.into_iter().filter(|&n| disk.is_folder(n)));
        if self.expanded.len() != before {
            self.list(disk);
        }
    }

    /// The open folders, in no particular order.
    pub fn expanded(&self) -> impl Iterator<Item = u32> {
        self.expanded.iter().copied()
    }

    /// Takes the place of `old`, which showed another scan of the same drive.
    pub fn continue_from(
        &mut self,
        old: &Self,
        disk: &Disk,
        open: impl Iterator<Item = u32>,
        at: Option<u32>,
    ) {
        self.expanded.extend(open);
        self.at = at;
        self.order = old.order;
        self.offset = old.offset;
        self.restore = true;
        self.list(disk);
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    fn toggle(&mut self, disk: &Disk, node: u32) {
        if !self.expanded.remove(&node) {
            self.expanded.insert(node);
        }
        self.list(disk);
    }

    /// Opens the way to a node selected elsewhere and scrolls to it.
    fn reveal(&mut self, disk: &Disk, node: u32) {
        let mut path = disk.ancestors(node);
        path.pop();
        self.expand(disk, path);
        self.scroll_to = self.rows.iter().position(|r| r.node == node);
    }

    fn keys(&mut self, ui: &Ui, list: &List, disk: &Disk, view: &View) -> Option<Action> {
        const OTHERS: [Key; 3] = [Key::ArrowLeft, Key::ArrowRight, Key::Space];
        let page = keys::page(ui, ROW);
        let mut at = view.at();
        let mut action = None;
        for (key, held) in list.presses(ui, &[&keys::STEPS[..], &OTHERS].concat()) {
            let row = at.and_then(|s| self.rows.iter().position(|r| r.node == s));
            let to = keys::step(key, row, self.rows.len(), page);
            if let Some(node) = to.map(|i| self.rows[i].node) {
                at = Some(node);
                action = Some(view.step(self.rows.iter().map(|r| r.node), node, held, action.as_ref()));
                continue;
            }
            let Some(node) = row.map(|i| self.rows[i].node) else { continue };
            let is_open = self.expanded.contains(&node);
            if key == Key::Space {
                action = Some(view.press(node, held));
            } else if is_open == (key == Key::ArrowLeft) && disk.is_folder(node) {
                self.toggle(disk, node);
            } else if key == Key::ArrowLeft && node != disk.tree.root {
                let up = disk.tree.parent[node as usize];
                at = Some(up);
                action = Some(view.step(std::iter::empty(), up, held, None));
            }
        }
        action
    }

    /// `usual`: whether the keys are for the tree if nothing has the focus.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        disk: &Disk,
        view: &View,
        scroll: Option<f32>,
        usual: bool,
    ) -> Option<Action> {
        let palette = theme::palette(ui.visuals().dark_mode);
        if self.disk != disk.id {
            self.list(disk);
        } else if self.outdated && self.pace.is_due(ui.ctx()) {
            self.list_in_place(disk);
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let width = ui.available_width();
        self.header(ui, &Columns::new(width - 12.0, self.deepest), disk, palette);
        let area = ui.available_rect_before_wrap();
        let list = Part::Tree.begin(ui, area, usual);
        let mut action = self.keys(ui, &list, disk, view);
        let columns = Columns::new(width - 12.0, self.deepest);
        if self.at != view.at() || list.arrived {
            self.at = view.at();
            if let Some(node) = self.at {
                self.reveal(disk, node);
            }
        }
        let mut scrolled = egui::ScrollArea::vertical().auto_shrink(false);
        if std::mem::take(&mut self.restore) {
            scrolled = scrolled.vertical_scroll_offset(self.offset);
        } else if let Some(offset) = scroll {
            scrolled = scrolled.vertical_scroll_offset(offset);
        } else if let Some(row) = self.scroll_to.take()
            && let Some(offset) = offset_for(row, ROW, self.offset, ui.available_height())
        {
            scrolled = scrolled.vertical_scroll_offset(offset);
        }
        let (mut toggle, mut clicked) = (None, None);
        self.hovered = None;
        let hovered = &mut self.hovered;
        let rows = |ui: &mut Ui, list: &mut List| {
            scrolled.show_rows(ui, ROW, self.rows.len(), |ui, range| {
                for row in &self.rows[range] {
                    let open = self.expanded.contains(&row.node);
                    if ui.rect_contains_pointer(egui::Rect::from_min_size(ui.cursor().min, vec2(width, ROW)))
                    {
                        *hovered = Some(row.node);
                    }
                    let place = list.row(ui, row.node, ROW, view.at() == Some(row.node));
                    match draw_row(ui, place, disk, view, row, open, &columns, palette) {
                        Some(Hit::Chevron) => toggle = Some(row.node),
                        Some(Hit::Menu) => action = Some(Action::Menu(row.node)),
                        Some(Hit::Open) => action = Some(Action::Go(row.node)),
                        Some(Hit::Row) => clicked = Some(row.node),
                        None => {}
                    }
                }
            })
        };
        // Which one of how many says little, as they are on different levels.
        let out = list.show(ui, area, None, rows);
        self.offset = out.state.clamped_offset().y;
        if let Some(node) = clicked {
            let held = ui.input(|i| i.modifiers);
            action = Some(view.pick(self.rows.iter().map(|r| r.node), node, held));
        }
        if let Some(node) = toggle {
            self.toggle(disk, node);
        }
        action
    }

    /// The names of the columns, to click for another order.
    fn header(&mut self, ui: &mut Ui, columns: &Columns, disk: &Disk, palette: &Palette) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
        let mut from = columns.first;
        let name = (Column::Name, 0.0..columns.name);
        let others = columns.shown.iter().map(|&(column, right)| {
            let left = std::mem::replace(&mut from, right);
            (column, left..right + 6.0)
        });
        for (column, range) in std::iter::once(name).chain(others.collect::<Vec<_>>()) {
            let part = rect.with_min_x(rect.left() + range.start).with_max_x(rect.left() + range.end);
            let label = column.label();
            let response = ui.interact(part, ui.scope_id().with(label), Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::ColumnHeader, true, label));
            keys::describe(&response, |n| {
                use accesskit::SortDirection::{Ascending, Descending};
                if self.order.0 == column {
                    n.set_sort_direction(if self.order.1 { Descending } else { Ascending });
                }
            });
            if response.clicked() {
                let downwards = if self.order.0 == column { !self.order.1 } else { column != Column::Name };
                self.order = (column, downwards);
                self.list(disk);
            }
            let sorted = self.order.0 == column;
            let ink = if sorted || response.hovered() || response.has_focus() {
                palette.text
            } else {
                palette.quiet
            };
            let painter = ui.painter_at(rect);
            let g = clipped(&painter, label, theme::regular(12.0), ink, 120.0);
            let y = rect.center().y;
            let (at, align) = match column {
                Column::Name => (rect.left() + 12.0, Align2::LEFT_CENTER),
                _ => (part.right() - 6.0, Align2::RIGHT_CENTER),
            };
            let arrow = if column == Column::Name { at + g.size().x + 9.0 } else { at - g.size().x - 9.0 };
            text_at(&painter, pos2(at, y), align, g, ink);
            if sorted {
                let tip = if self.order.1 { 1.7 } else { -1.7 };
                let points = [vec2(-3.2, -tip), vec2(0.0, tip), vec2(3.2, -tip)].map(|p| pos2(arrow, y) + p);
                painter.add(egui::Shape::line(points.to_vec(), Stroke::new(1.2, ink)));
            }
        }
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, palette.line));
    }
}

/// Shows whether something is open, and that it can be.
pub fn chevron(painter: &egui::Painter, center: egui::Pos2, open: bool, color: egui::Color32) {
    let c = center;
    let points = if open {
        [c + vec2(-3.5, -1.8), c + vec2(0.0, 1.8), c + vec2(3.5, -1.8)]
    } else {
        [c + vec2(-1.8, -3.5), c + vec2(1.8, 0.0), c + vec2(-1.8, 3.5)]
    };
    painter.add(egui::Shape::line(points.to_vec(), Stroke::new(1.2, color)));
}

/// Where to scroll to for a row, if it is not in view already.
pub fn offset_for(row: usize, row_height: f32, offset: f32, height: f32) -> Option<f32> {
    let top = row as f32 * row_height;
    let visible = top >= offset && top + row_height <= offset + height;
    (!visible).then(|| (top - height / 2.0).max(0.0))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Column {
    Name,
    /// On disk.
    Bytes,
    Files,
    Folders,
    /// Length of the files.
    Size,
    Changed,
}

impl Column {
    fn label(self) -> &'static str {
        match self {
            Column::Name => "Name",
            Column::Bytes => "Size on disk",
            Column::Files => "Files",
            Column::Folders => "Folders",
            Column::Size => "File size",
            Column::Changed => "Changed",
        }
    }

    fn width(self) -> f32 {
        match self {
            Column::Files => 72.0,
            Column::Folders => 68.0,
            _ => 88.0,
        }
    }
}

/// Where the columns are. The less important ones need a wider pane.
struct Columns {
    /// How much further to the right each level starts.
    indent: f32,
    /// Right end of the names.
    name: f32,
    bar: f32,
    /// Left end of the first column with numbers.
    first: f32,
    /// With their right edges.
    shown: Vec<(Column, f32)>,
}

impl Columns {
    fn new(width: f32, deepest: u16) -> Self {
        const NAMES: f32 = 230.0;
        let mut shown = vec![Column::Bytes];
        let mut left = width - NAMES - BAR - Column::Bytes.width();
        for column in [Column::Files, Column::Changed, Column::Size, Column::Folders] {
            left -= column.width();
            if left < 0.0 {
                break;
            }
            shown.push(column);
        }
        // The order to show them in is not the order of importance.
        shown.sort_by_key(|&c| c as u8);
        let mut right = width;
        let mut edges: Vec<_> = shown
            .iter()
            .rev()
            .map(|&c| {
                let edge = right;
                right -= c.width();
                (c, edge)
            })
            .collect();
        edges.reverse();
        let bar = right + 12.0 - BAR;
        let name = bar - 10.0;
        // However deep it goes, there has to be room for a part of the name.
        let indent = ((name - 100.0) / f32::from(deepest.max(1))).clamp(3.0, INDENT);
        Self { indent, name, bar, first: right + 12.0, shown: edges }
    }
}

/// What a click in a row means.
enum Hit {
    Row,
    Chevron,
    /// Look inside the folder.
    Open,
    Menu,
}

#[expect(clippy::too_many_arguments)]
fn draw_row(
    ui: &Ui,
    (rect, response): (egui::Rect, egui::Response),
    disk: &Disk,
    view: &View,
    row: &Row,
    open: bool,
    columns: &Columns,
    palette: &Palette,
) -> Option<Hit> {
    let node = row.node;
    let selected = view.is_selected(node);
    let folder = disk.is_folder(node);
    let was = disk.was(node);
    let ink = if was.is_some() { palette.quiet } else { palette.text };
    let name = disk.name(node);
    let bytes = size_text(disk.bytes_then(node));
    let label = || match was {
        Some(was) => format!("{name}, {}", fate_in_full(was)),
        None => format!("{name}, {bytes}"),
    };
    response.widget_info(|| WidgetInfo::labeled(Role::TreeItem, true, label()));
    keys::describe(&response, |n| {
        n.set_selected(selected);
        n.set_level(row.depth.into());
        if folder {
            n.set_expanded(open);
            n.add_action(if open { accesskit::Action::Collapse } else { accesskit::Action::Expand });
        }
    });
    let painter = ui.painter_at(rect);
    let plate = Part::Tree.plate(rect);
    theme::plate(&painter, plate, 4, selected, response.hovered(), palette);
    if selected {
        // The mark Windows 11 puts beside a selected list item.
        let mark = egui::Rect::from_center_size(pos2(plate.left() + 1.5, rect.center().y), vec2(3.0, 14.0));
        painter.rect_filled(mark, 1.5, palette.accent);
    }
    let y = rect.center().y;
    let x = rect.left() + 12.0 + f32::from(row.depth) * columns.indent;
    if folder {
        chevron(&painter, pos2(x + 4.0, y), open, palette.quiet);
    }
    let text_x = x + 14.0;
    let font = if node == view.location { theme::strong(13.0) } else { theme::regular(13.0) };
    let g = clipped_as(&painter, &name, (font, was.is_some()), ink, rect.left() + columns.name - text_x);
    text_at(&painter, pos2(text_x, y), Align2::LEFT_CENTER, g, ink);
    let put = |right: f32, text: &str| {
        let g = clipped(&painter, text, theme::regular(13.0), ink, 90.0);
        text_at(&painter, pos2(rect.left() + right, y), Align2::RIGHT_CENTER, g, ink);
    };
    for &(column, right) in &columns.shown {
        match column {
            Column::Bytes => put(right, &bytes),
            Column::Size => put(right, &size_text(was.map_or_else(|| disk.size(node), |w| w.size))),
            Column::Files if folder || was.is_some_and(|w| w.folder) => {
                put(right, &count_text(disk.files(node).into()))
            }
            Column::Folders if folder => put(right, &count_text(disk.folders_in(node).into())),
            Column::Changed if !folder && was.is_none_or(|w| !w.folder) => {
                put(right, &date_text(disk.tree.modified[node as usize]).unwrap_or_default());
            }
            _ => {}
        }
    }
    if let Some(was) = was {
        let g = clipped(&painter, fate_in_short(was), theme::regular(12.0), ink, BAR);
        text_at(&painter, pos2(rect.left() + columns.bar, y), Align2::LEFT_CENTER, g, ink);
    } else if node != disk.tree.root {
        // What is deleted has its share, as in the map.
        let whole = disk.room(disk.tree.parent[node as usize]).max(1);
        let track = egui::Rect::from_min_size(pos2(rect.left() + columns.bar, y - 2.0), vec2(BAR, 4.0));
        painter.rect_filled(track, 2.0, palette.line);
        let bar = |bytes: u64, color| {
            let share = (bytes as f64 / whole as f64) as f32;
            if share > 0.005 {
                let bar = egui::Rect::from_min_size(track.min, vec2((BAR * share).max(2.0), 4.0));
                painter.rect_filled(bar, 2.0, color);
            }
        };
        if disk.bytes_gone(node) > 0 {
            bar(disk.room(node), theme::mix(palette.line, palette.bar, 0.4));
        }
        bar(disk.bytes(node), palette.bar);
    }
    let response = match was {
        Some(was) => response.on_hover_text(fate_in_full(was)),
        None => response,
    };
    let on_chevron = response.interact_pointer_pos().is_some_and(|p| p.x < text_x && p.x > x - 6.0);
    let on_chevron = folder && on_chevron;
    // What a screen reader asks for.
    let other = if open { accesskit::Action::Collapse } else { accesskit::Action::Expand };
    if folder && ui.input(|i| i.has_accesskit_action_request(response.id, other)) {
        Some(Hit::Chevron)
    } else if response.secondary_clicked() {
        Some(Hit::Menu)
    } else if response.double_clicked() && folder && !on_chevron {
        Some(Hit::Open)
    } else if response.clicked() {
        Some(if on_chevron { Hit::Chevron } else { Hit::Row })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_follow_the_chosen_order() {
        let disk = crate::synthetic::disk(20_000);
        let mut tree = Tree::new(&disk);
        let mut rows = |column, downwards| -> Vec<u32> {
            tree.order = (column, downwards);
            tree.list(&disk);
            tree.rows[1..].iter().map(|r| r.node).collect()
        };
        let bytes = |all: &[u32]| all.iter().map(|&n| disk.bytes(n)).collect::<Vec<_>>();
        let down = rows(Column::Bytes, true);
        assert!(down.len() > 5 && bytes(&down).is_sorted_by(|a, b| a >= b));
        assert!(bytes(&rows(Column::Bytes, false)).is_sorted());
        for downwards in [false, true] {
            let all = rows(Column::Name, downwards);
            let folders = all.iter().filter(|&&n| disk.is_folder(n)).count();
            let (first, second) = all.split_at(folders);
            assert!(first.iter().all(|&n| disk.is_folder(n)) && !second.is_empty());
            for part in [first, second] {
                let names: Vec<_> = part.iter().map(|&n| disk.name(n).to_lowercase()).collect();
                assert!(names.is_sorted_by(|a, b| if downwards { a >= b } else { a <= b }));
            }
        }
        let files = rows(Column::Files, true);
        assert!(files.iter().map(|&n| disk.files(n)).collect::<Vec<_>>().is_sorted_by(|a, b| a >= b));
    }

    #[test]
    fn several_keys_in_one_frame_all_count() {
        let mut w = crate::window::made_up(20_000);
        let held = std::cell::Cell::new(egui::Modifiers::NONE);
        let press = |w: &mut crate::window::Window, keys: &[Key]| {
            let event = |&key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                // Tab stands for Shift, which is up again at the end of the frame.
                modifiers: held.replace(if key == Key::Tab {
                    egui::Modifiers::SHIFT
                } else {
                    egui::Modifiers::NONE
                }),
            };
            let input = egui::RawInput { events: keys.iter().map(event).collect(), ..Default::default() };
            let mut action = None;
            let mut out = egui::Context::default().run_ui(input, |ui| {
                let list = Part::Tree.begin(ui, ui.max_rect(), true);
                action = action.take().or(w.tree.keys(ui, &list, &w.disk, &w.view));
            });
            out.textures_delta.clear();
            action.into_iter().for_each(|a| w.act(a));
            w.view.selected()
        };
        let [down, up, left, right] = [Key::ArrowDown, Key::ArrowUp, Key::ArrowLeft, Key::ArrowRight];
        let root = w.disk.tree.root;
        let first = w.tree.rows[1].node;
        assert_eq!(press(&mut w, &[down, down]), Some(first));
        assert_eq!(press(&mut w, &[up]), Some(root));
        let inside = press(&mut w, &[down, right, down]).unwrap();
        assert_eq!(w.disk.tree.parent[inside as usize], first);
        assert_eq!(press(&mut w, &[up, left, down, up]), Some(first));
        assert!(!w.tree.expanded.contains(&first));
        assert_eq!(press(&mut w, &[left]), Some(root));

        // Down to the second one, and with Shift to the third.
        let [second, third] = [w.tree.rows[2].node, w.tree.rows[3].node];
        assert_eq!(press(&mut w, &[down, down, Key::Tab, down]), Some(third));
        assert_eq!(w.view.count(), 2);
        assert!(w.view.is_selected(second));
        // Another step with Shift begins at the same one.
        assert_eq!(press(&mut w, &[Key::Tab, up, Key::Tab, up]), Some(first));
        assert_eq!(w.view.count(), 2);
        assert!(w.view.is_selected(second) && !w.view.is_selected(third));
    }

    #[test]
    fn wider_panes_show_more_columns() {
        let columns = |width| Columns::new(width, 3).shown.iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(columns(240.0), [Column::Bytes]);
        assert_eq!(columns(460.0), [Column::Bytes, Column::Files]);
        assert_eq!(columns(750.0).len(), 5);
        for width in [228.0, 460.0, 750.0] {
            let c = Columns::new(width, 3);
            assert!(c.name > 40.0 && c.bar + BAR <= c.first && c.shown.last().unwrap().1 == width);
        }
        assert_eq!(Columns::new(460.0, 5).indent, INDENT);
        assert!(Columns::new(300.0, 9).indent < INDENT);
    }
}
