//! What is probably safe to remove, with what to know about it first.

mod rules;

use crate::date::date_text;
use crate::disk::{Disk, News, size_text};
use crate::keys::{self, List, Part};
use crate::later::Later;
use crate::past::{message, path_end};
use crate::theme::{self, Palette};
use crate::tree::chevron;
use crate::treemap::{clipped, text_at};
use crate::views::{ROW, header};
use crate::window::{Action, View};
use eframe::egui::{
    self, Align2, Color32, Galley, Key, Modifiers, Rect, RichText, Role, Sense, Stroke, Ui, UiBuilder,
    WidgetInfo, accesskit, pos2, vec2,
};
use fx_index::NONE;
use rules::{Found, Group, LEAST, Level};
use std::collections::HashSet;
use std::sync::Arc;

pub enum Wish {
    Do(Action),
    /// Select what the first one says, and show what can be done with it.
    Menu(Action, u32),
    /// Show everything, and not only what was searched for.
    ClearSearch,
    /// Open the settings of Windows where it removes things.
    Settings,
}

#[derive(Default)]
pub struct Cleanup {
    found: Later<u64, Vec<Found>>,
    open: HashSet<Group>,
    /// The keyboard is at this group, as long as it is at this node in the view.
    at: Option<(Group, u32)>,
    offset: f32,
}

enum Row {
    Level(Level),
    /// The first and the last one of `found` in there.
    Group(Group, usize, usize),
    Item(usize),
}

/// The folder of this user, and the drive that it is on.
fn home() -> Option<(String, String)> {
    let home = std::env::var("USERPROFILE").ok()?;
    let names: Vec<&str> = home.split('\\').collect();
    let [drive, users, name] = names[..] else { return None };
    users.eq_ignore_ascii_case("Users").then(|| (drive.to_owned(), name.to_owned()))
}

impl Cleanup {
    /// The drive has changed.
    pub fn update(&mut self, news: &News, root: u32) {
        self.found.update(news, |_| root);
        if let Some(found) = &mut self.found.value {
            found.retain(|f| !news.gone.contains(&f.node) && !news.replaced.contains_key(&f.node));
        }
    }

    /// `made_up`: the drive does not belong to this PC. `closely`: whether every
    /// change matters.
    fn look(
        &mut self,
        ctx: &egui::Context,
        disk: &Arc<Disk>,
        made_up: bool,
        closely: bool,
    ) -> Option<&Vec<Found>> {
        let shared = disk.clone();
        let work = move || {
            let own = home().filter(|(drive, _)| {
                let here = shared.label.get(..2);
                !made_up && here.is_some_and(|d| d.eq_ignore_ascii_case(drive))
            });
            rules::find(&shared, own.as_ref().map(|h| &*h.1))
        };
        if closely { self.found.get(ctx, disk.id, work) } else { self.found.get_roughly(ctx, disk.id, work) }
    }

    /// How much is probably safe to remove from a folder. This is for one line, so
    /// it can take a moment until what changes is in there.
    pub fn bytes(
        &mut self,
        ctx: &egui::Context,
        disk: &Arc<Disk>,
        location: u32,
        made_up: bool,
    ) -> Option<u64> {
        if disk.is_filtered() {
            return None;
        }
        let found = self.look(ctx, disk, made_up, false)?;
        let counts = |f: &&Found| f.group.level() <= Level::Again && is_inside(disk, f.node, location);
        Some(found.iter().filter(counts).map(|f| disk.bytes(f.node)).sum())
    }

    pub fn ui(&mut self, ui: &mut Ui, disk: &Arc<Disk>, view: &View, made_up: bool) -> Option<Wish> {
        let palette = theme::palette(ui.visuals().dark_mode);
        if disk.is_filtered() {
            let why = "This is always about everything, and not only about what you search for.";
            let clear = message(ui, "This cannot be searched", why, Some("Clear the search"), palette);
            return clear.then_some(Wish::ClearSearch);
        }
        let location = view.location;
        let found: Vec<Found> = {
            let all = self.look(ui.ctx(), disk, made_up, true)?;
            all.iter().filter(|f| is_inside(disk, f.node, location)).copied().collect()
        };
        if found.is_empty() {
            let why = format!(
                "There are no caches, temporary files, old installers or the like here that take up {} or more.",
                size_text(LEAST)
            );
            message(ui, "Nothing stands out here", &why, None, palette);
            return None;
        }
        self.show(ui, disk, view, &found, palette)
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        disk: &Disk,
        view: &View,
        found: &[Found],
        palette: &Palette,
    ) -> Option<Wish> {
        let sum = |level: fn(Level) -> bool| {
            found.iter().filter(|f| level(f.group.level())).map(|f| disk.bytes(f.node)).sum::<u64>()
        };
        let (safe, others) = (sum(|l| l <= Level::Again), sum(|l| l > Level::Again));
        let margin = egui::Margin { left: 16, right: 16, top: 12, bottom: 8 };
        egui::Frame::new().inner_margin(margin).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let text = match safe {
                0 => "Nothing that is safe to remove".to_owned(),
                _ => format!("{} is probably safe to remove", size_text(safe)),
            };
            keys::announce(&ui.label(RichText::new(text).font(theme::strong(20.0))));
            let more = match others {
                0 => String::new(),
                _ => format!("Another {} is worth a look. ", size_text(others)),
            };
            let text = format!("{more}Nothing goes until you move it to the Recycle Bin.");
            ui.label(RichText::new(text).color(palette.quiet));
        });
        self.list(ui, disk, view, found, palette)
    }

    fn toggle(&mut self, group: Group) {
        if !self.open.remove(&group) {
            self.open.insert(group);
        }
    }

    fn rows(&self, found: &[Found]) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut level = None;
        let mut from = 0;
        for part in found.chunk_by(|a, b| a.group == b.group) {
            let group = part[0].group;
            if level.replace(group.level()) != Some(group.level()) {
                rows.push(Row::Level(group.level()));
            }
            rows.push(Row::Group(group, from, from + part.len()));
            if self.open.contains(&group) {
                rows.extend((from..from + part.len()).map(Row::Item));
            }
            from += part.len();
        }
        rows
    }

    fn list(
        &mut self,
        ui: &mut Ui,
        disk: &Disk,
        view: &View,
        found: &[Found],
        palette: &Palette,
    ) -> Option<Wish> {
        ui.spacing_mut().item_spacing.y = 0.0;
        let width = ui.available_width() - 14.0;
        let (dates, folders) = (width > 360.0, width > 480.0);
        let columns = Columns {
            changed: dates.then_some(width),
            size: if dates { width - 92.0 } else { width },
            folder: folders.then_some(60.0 + (width - 92.0 - 90.0 - 60.0) * 0.4),
        };
        let mut names =
            vec![(38.0, Align2::LEFT_CENTER, "Name"), (columns.size, Align2::RIGHT_CENTER, "Size on disk")];
        names.extend(columns.folder.map(|x| (x, Align2::LEFT_CENTER, "Folder")));
        names.extend(columns.changed.map(|x| (x, Align2::RIGHT_CENTER, "Changed")));
        header(ui, &names, palette);

        let area = ui.available_rect_before_wrap();
        let list = Part::Cleanup.begin(ui, area, true);
        let here = view.at().unwrap_or(NONE);
        let at_group = self.at.filter(|(_, node)| *node == here).map(|a| a.0);
        let rows = self.rows(found);
        let find = |rows: &[Row], at_group: Option<Group>, node: u32| {
            rows.iter().position(|row| match row {
                Row::Level(_) => false,
                Row::Group(group, ..) => at_group == Some(*group),
                Row::Item(i) => at_group.is_none() && found[*i].node == node,
            })
        };
        let mut current = find(&rows, at_group, here);
        let mut moved = list.arrived && current.is_some();
        let mut wish = self.keys(ui, &list, view, found, &rows, &mut current, &mut moved);

        // Something may have been opened or closed.
        let current = current.map(|i| match &rows[i] {
            Row::Group(group, ..) => (Some(*group), NONE),
            Row::Item(i) => (None, found[*i].node),
            Row::Level(_) => (None, NONE),
        });
        let rows = self.rows(found);
        let current = current.and_then(|(group, node)| find(&rows, group, node));
        let room = (columns.size - 38.0).min(640.0);
        let abouts: Vec<Option<Arc<Galley>>> = rows
            .iter()
            .map(|row| match row {
                Row::Group(group, ..) => {
                    let text = group.about().to_owned();
                    Some(ui.painter().layout(text, theme::regular(12.0), palette.quiet, room.max(160.0)))
                }
                _ => None,
            })
            .collect();
        let mut tops = Vec::with_capacity(rows.len() + 1);
        let mut y = 0.0;
        for (row, about) in rows.iter().zip(&abouts) {
            tops.push(y);
            y += match (row, about) {
                (Row::Level(_), _) => 44.0,
                (_, Some(about)) => about.size().y + 34.0,
                _ => ROW,
            };
        }
        tops.push(y);
        let mut scrolled = egui::ScrollArea::vertical().auto_shrink(false);
        if let Some(i) = current.filter(|_| moved) {
            let height = ui.available_height();
            // The heading of the first group in a level comes into view with it.
            let top = if i > 0 && matches!(rows[i - 1], Row::Level(_)) { tops[i - 1] } else { tops[i] };
            let offset = if top < self.offset {
                Some(top)
            } else {
                (tops[i + 1] > self.offset + height).then(|| tops[i + 1] - height)
            };
            if let Some(offset) = offset {
                scrolled = scrolled.vertical_scroll_offset(offset);
            }
        }
        let count = rows.iter().filter(|r| !matches!(r, Row::Level(_))).count();
        let out = list.show(ui, area, Some(count), |ui, list| {
            scrolled.show_viewport(ui, |ui, visible| {
                ui.set_height(y + 8.0);
                let start = ui.max_rect().min;
                let first = tops.partition_point(|&t| t < visible.top()).saturating_sub(1);
                let mut place = 0;
                for (i, row) in rows.iter().enumerate() {
                    place += usize::from(!matches!(row, Row::Level(_)));
                    if i < first || tops[i] > visible.bottom() {
                        continue;
                    }
                    let size = vec2(ui.max_rect().width(), tops[i + 1] - tops[i]);
                    let rect = Rect::from_min_size(start + vec2(0.0, tops[i]), size);
                    let mut ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(i));
                    let asked = match row {
                        Row::Level(level) => heading(&mut ui, *level, rect, palette),
                        Row::Group(group, from, to) => {
                            let drawn = GroupRow {
                                group: *group,
                                items: &found[*from..*to],
                                about: abouts[i].clone().expect("every group has one"),
                                is_open: self.open.contains(group),
                                is_current: current == Some(i),
                                place: place - 1,
                            };
                            drawn.ui(&mut ui, list, disk, view, columns.size, palette).and_then(|press| {
                                match press {
                                    Press::Toggle => {
                                        self.at = Some((*group, here));
                                        self.toggle(*group);
                                        ui.ctx().request_repaint();
                                        None
                                    }
                                    Press::Do(wish, last) => {
                                        self.at = Some((*group, last));
                                        Some(wish)
                                    }
                                }
                            })
                        }
                        Row::Item(n) => {
                            let nodes = || {
                                rows.iter().filter_map(|r| match r {
                                    Row::Item(i) => Some(found[*i].node),
                                    _ => None,
                                })
                            };
                            let (drawn, response) = item(
                                &mut ui,
                                list,
                                (disk, view),
                                &found[*n],
                                (place - 1, current == Some(i)),
                                &columns,
                                palette,
                            );
                            if response.clicked() || response.secondary_clicked() {
                                self.at = None;
                            }
                            let clicked = response.clicked() && drawn.is_none();
                            drawn.or_else(|| {
                                let held = ui.input(|i| i.modifiers);
                                clicked.then(|| Wish::Do(view.pick(nodes(), found[*n].node, held)))
                            })
                        }
                    };
                    wish = asked.or(wish.take());
                }
            })
        });
        self.offset = out.state.clamped_offset().y;
        wish
    }

    /// Goes to the rows that the keys ask for.
    #[expect(clippy::too_many_arguments)]
    fn keys(
        &mut self,
        ui: &Ui,
        list: &List,
        view: &View,
        found: &[Found],
        rows: &[Row],
        current: &mut Option<usize>,
        moved: &mut bool,
    ) -> Option<Wish> {
        // Headings are no place to be.
        let stops: Vec<usize> = (0..rows.len()).filter(|&i| !matches!(rows[i], Row::Level(_))).collect();
        let mut keys = [&keys::STEPS[..], &[Key::Space, Key::ArrowLeft, Key::ArrowRight]].concat();
        // For a file or a folder, that is the same as everywhere.
        if current.is_some_and(|i| matches!(rows[i], Row::Group(..))) {
            keys.push(Key::Enter);
        }
        let mut wish = None;
        let mut last: Option<Action> = None;
        for (key, held) in list.presses(ui, &keys) {
            let at = current.and_then(|i| stops.iter().position(|&s| s == i));
            let page = keys::page(ui, 2.0 * ROW);
            if let Some(to) = keys::step(key, at, stops.len(), page) {
                (*current, *moved) = (Some(stops[to]), true);
                match rows[stops[to]] {
                    Row::Group(group, ..) if held.command => {
                        self.at = Some((group, view.at().unwrap_or(NONE)));
                    }
                    Row::Group(group, from, to) => {
                        let all = all_of(&found[from..to]);
                        self.at = Some((group, found[from].node));
                        last = Some(all);
                    }
                    Row::Item(i) => {
                        self.at = None;
                        let nodes = rows.iter().filter_map(|r| match r {
                            Row::Item(i) => Some(found[*i].node),
                            _ => None,
                        });
                        last = Some(view.step(nodes, found[i].node, held, last.as_ref()));
                    }
                    Row::Level(_) => {}
                }
                continue;
            }
            match (current.map(|i| &rows[i]), key) {
                (Some(Row::Group(group, ..)), Key::ArrowRight) => {
                    self.open.insert(*group);
                }
                (Some(Row::Group(group, ..)), Key::ArrowLeft) => {
                    self.open.remove(group);
                }
                (Some(Row::Group(group, ..)), Key::Enter) if group.level() == Level::Windows => {
                    wish = Some(Wish::Settings);
                }
                (Some(Row::Group(group, ..)), Key::Enter) => self.toggle(*group),
                (Some(Row::Group(group, from, to)), Key::Space) => {
                    let action = pick_all(view, &found[*from..*to], held);
                    self.at = Some((*group, last_of(&action).unwrap_or(NONE)));
                    last = Some(action);
                }
                // To the group that it is in.
                (Some(Row::Item(i)), Key::ArrowLeft) => {
                    let group = found[*i].group;
                    let up = rows.iter().position(|r| matches!(r, Row::Group(g, ..) if *g == group));
                    if let Some((up, Row::Group(_, from, to))) = up.map(|u| (u, &rows[u])) {
                        (*current, *moved) = (Some(up), true);
                        self.at = Some((group, found[*from].node));
                        last = Some(all_of(&found[*from..*to]));
                    }
                }
                (Some(Row::Item(i)), Key::Space) => last = Some(view.press(found[*i].node, held)),
                _ => {}
            }
        }
        last.map(Wish::Do).or(wish)
    }
}

/// Selects all of a group. The largest is the one that counts as clicked.
fn all_of(items: &[Found]) -> Action {
    let first = items[0].node;
    Action::Range(items.iter().map(|f| f.node).collect(), first, first)
}

/// The same, or together with what is selected. If all of them are, none is afterwards.
fn pick_all(view: &View, items: &[Found], held: Modifiers) -> Action {
    if !held.command {
        return all_of(items);
    }
    let these: HashSet<u32> = items.iter().map(|f| f.node).collect();
    let mut all: Vec<u32> = view.chosen().filter(|n| !these.contains(n)).collect();
    if !items.iter().all(|f| view.is_selected(f.node)) {
        all.extend(items.iter().map(|f| f.node));
    }
    match all.last() {
        Some(&last) => {
            let last = if these.contains(&last) { items[0].node } else { last };
            Action::Range(all, last, last)
        }
        None => Action::Clear,
    }
}

/// The one that the keyboard is at after this.
fn last_of(action: &Action) -> Option<u32> {
    match action {
        Action::Range(_, _, last) => Some(*last),
        _ => None,
    }
}

/// Whether one of them is in the other, or both are the same.
fn is_inside(disk: &Disk, node: u32, location: u32) -> bool {
    let up = |n: &u32| Some(disk.tree.parent[*n as usize]).filter(|&p| p != NONE);
    let leads = |from: u32, to: u32| std::iter::successors(Some(from), up).any(|n| n == to);
    location == disk.tree.root || leads(node, location) || leads(location, node)
}

struct Columns {
    changed: Option<f32>,
    size: f32,
    folder: Option<f32>,
}

fn heading(ui: &mut Ui, level: Level, rect: Rect, palette: &Palette) -> Option<Wish> {
    let y = rect.bottom() - 14.0;
    let painter = ui.painter_at(rect);
    let put = |x: f32, text: &str, font, color: Color32, width: f32| {
        let g = clipped(&painter, text, font, color, width);
        let end = x + g.size().x;
        text_at(&painter, pos2(x, y), Align2::LEFT_CENTER, g, color);
        end
    };
    let mut right = rect.right() - 14.0;
    let mut wish = None;
    if level == Level::Windows {
        let size = vec2(108.0, 24.0);
        let place = Rect::from_min_size(pos2(right - size.x, y - size.y / 2.0), size);
        let button = ui.put(place, egui::Button::new("Open settings"));
        keys::follow(&button);
        keys::describe(&button, |n| n.set_label("Open the storage settings of Windows"));
        wish = button.clicked().then_some(Wish::Settings);
        right = place.left() - 12.0;
    }
    let left = rect.left() + 16.0;
    let end = put(left, level.title(), theme::strong(13.0), palette.text, right - left);
    if right - end > 60.0 {
        put(end + 8.0, level.about(), theme::regular(12.0), palette.quiet, right - end - 8.0);
    }
    let id = ui.scope_id().with("heading");
    let words = ui.interact(rect.with_max_x(right), id, Sense::hover());
    words.widget_info(|| {
        WidgetInfo::labeled(Role::Label, true, format!("{}. {}", level.title(), level.about()))
    });
    wish
}

struct GroupRow<'a> {
    group: Group,
    items: &'a [Found],
    about: Arc<Galley>,
    is_open: bool,
    is_current: bool,
    place: usize,
}

enum Press {
    /// Open or close it.
    Toggle,
    /// The keyboard goes there. The second value is the node that it is at then.
    Do(Wish, u32),
}

impl GroupRow<'_> {
    fn ui(
        self,
        ui: &mut Ui,
        list: &mut List,
        disk: &Disk,
        view: &View,
        size: f32,
        palette: &Palette,
    ) -> Option<Press> {
        let bytes = size_text(self.items.iter().map(|f| disk.bytes(f.node)).sum());
        let selected = self.items.iter().all(|f| view.is_selected(f.node));
        let height = ui.max_rect().height();
        let (rect, response) = list.row(ui, self.group, height, self.is_current);
        let count = match self.items.len() {
            1 => "1 item".to_owned(),
            n => format!("{n} items"),
        };
        let label = format!("{}, {bytes}, {count}. {}", self.group.title(), self.group.about());
        response.widget_info(|| WidgetInfo::labeled(Role::ListBoxOption, true, &label));
        keys::describe(&response, |n| {
            n.set_selected(selected);
            n.set_expanded(self.is_open);
            n.set_position_in_set(self.place);
        });
        theme::plate(ui.painter(), Part::Cleanup.plate(rect), 4, selected, response.hovered(), palette);
        let painter = ui.painter_at(rect);
        let y = rect.top() + 17.0;
        let arrow = pos2(rect.left() + 22.0, y);
        chevron(&painter, arrow, self.is_open, palette.quiet);
        let left = rect.left() + 38.0;
        let put = |x: f32, align, text: &str, color, width| {
            let g = clipped(&painter, text, theme::regular(13.0), color, width);
            let end = x + g.size().x;
            text_at(&painter, pos2(x, y), align, g, color);
            end
        };
        let room = size - 90.0 - 38.0;
        let end = put(left, Align2::LEFT_CENTER, self.group.title(), palette.text, room);
        if self.items.len() > 1 && end + 70.0 < left + room {
            put(end + 8.0, Align2::LEFT_CENTER, &count, palette.quiet, 70.0);
        }
        put(rect.left() + size, Align2::RIGHT_CENTER, &bytes, palette.text, 90.0);
        painter.galley(pos2(left, rect.top() + 27.0), self.about, palette.quiet);
        painter.hline(
            rect.left() + 16.0..=rect.right() - 14.0,
            rect.bottom() - 0.5,
            Stroke::new(1.0, palette.line.gamma_multiply(if self.is_open { 0.0 } else { 0.6 })),
        );

        let held = ui.input(|i| i.modifiers);
        let on_arrow = response.interact_pointer_pos().is_some_and(|p| p.x < left);
        // What a screen reader asks for.
        let other = if self.is_open { accesskit::Action::Collapse } else { accesskit::Action::Expand };
        let asked = ui.input(|i| i.has_accesskit_action_request(response.id, other));
        if response.secondary_clicked() {
            let last = self.items[0].node;
            return Some(Press::Do(Wish::Menu(all_of(self.items), last), last));
        }
        if asked || response.double_clicked() || response.clicked() && on_arrow {
            return Some(Press::Toggle);
        }
        response.clicked().then(|| {
            let action = pick_all(view, self.items, held);
            let last = last_of(&action).unwrap_or(NONE);
            Press::Do(Wish::Do(action), last)
        })
    }
}

/// `place`: where it is in the list, and whether the keyboard is there.
fn item(
    ui: &mut Ui,
    list: &mut List,
    (disk, view): (&Disk, &View),
    found: &Found,
    (place, is_current): (usize, bool),
    columns: &Columns,
    palette: &Palette,
) -> (Option<Wish>, egui::Response) {
    let node = found.node;
    let (name, bytes) = (disk.name(node), size_text(disk.bytes(node)));
    let parent = disk.tree.parent[node as usize];
    let folder = if parent == NONE { String::new() } else { disk.path(parent) };
    let date = date_text(found.changed).unwrap_or_default();
    let selected = view.is_selected(node);
    let (rect, response) = list.row(ui, node, ROW, is_current);
    let label = format!("{name}, {bytes}, in {folder}, changed {date}");
    response.widget_info(|| WidgetInfo::labeled(Role::ListBoxOption, true, &label));
    keys::describe(&response, |n| {
        n.set_selected(selected);
        n.set_position_in_set(place);
    });
    theme::plate(ui.painter(), Part::Cleanup.plate(rect), 4, selected, response.hovered(), palette);
    let painter = ui.painter_at(rect);
    let y = rect.center().y;
    let left = 54.0;
    let put = |x: f32, align, text: &str, color, width| {
        let g = clipped(&painter, text, theme::regular(13.0), color, width);
        text_at(&painter, pos2(rect.left() + x, y), align, g, color);
    };
    let end = columns.folder.unwrap_or(columns.size - 90.0);
    put(left, Align2::LEFT_CENTER, &name, palette.text, end - left - 12.0);
    if let Some(x) = columns.folder {
        let g = path_end(&painter, &folder, palette.quiet, columns.size - 90.0 - x - 12.0);
        text_at(&painter, pos2(rect.left() + x, y), Align2::LEFT_CENTER, g, palette.quiet);
    }
    put(columns.size, Align2::RIGHT_CENTER, &bytes, palette.text, 90.0);
    if let Some(x) = columns.changed {
        put(x, Align2::RIGHT_CENTER, &date, palette.quiet, 90.0);
    }
    let wish = if response.secondary_clicked() {
        Some(Wish::Do(Action::Menu(node)))
    } else if response.double_clicked() {
        Some(Wish::Do(Action::Go(if disk.is_folder(node) { node } else { parent })))
    } else {
        None
    };
    (wish, response.on_hover_text(disk.path(node)))
}
