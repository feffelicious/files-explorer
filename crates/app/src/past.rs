//! What has changed since an earlier time: how much space a folder took up
//! over time, and what made the difference.

use crate::date::{in_short, in_words};
use crate::disk::{Disk, News, size_text};
use crate::keys::{self, List, Part};
use crate::later::Later;
use crate::stored::{self, LEAST, Moment, Store};
use crate::theme::{self, Palette};
use crate::tree::offset_for;
use crate::treemap::{clipped, clipped_as, text_at};
use crate::views::{ROW, header};
use crate::window::{Action, View};
use eframe::egui::{
    self, Align, Align2, Color32, Key, Layout, Rect, RichText, Role, Sense, Stroke, Ui, WidgetInfo, pos2,
    vec2,
};
use fx_index::{Change, Changes, NONE, Tree, compare};
use std::ops::Range;
use std::sync::Arc;

const DAY: u64 = 864_000_000_000;
/// If the user does not choose, it is compared with about so long ago.
const USUAL: u64 = 7 * DAY;
const CHART: f32 = 128.0;

/// Where what is known of earlier times comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Serial number and capacity of a drive.
    Drive(u32, u64),
    MadeUp,
    /// Only whole drives that were read with administrator rights are kept.
    Nowhere,
}

pub enum Wish {
    Do(Action),
    /// Show everything, and not only what was searched for.
    ClearSearch,
}

/// Drive, folder and the time to compare with, or the last one known.
type About = (u64, u32, u64);

/// A comparison with an earlier time.
struct Answer {
    about: About,
    then: Arc<Tree>,
    changes: Changes,
}

/// An earlier time to compare with.
#[derive(Clone)]
struct Then {
    time: u64,
    /// How it was. Nothing if that cannot be read any more.
    tree: Option<Arc<Tree>>,
}

#[derive(Default)]
pub struct Past {
    moments: Later<(u64, u32), Vec<Moment>>,
    /// The time that the user has chosen.
    chosen: Option<u64>,
    then: Later<(u64, u64), Then>,
    answer: Later<About, Answer>,
    /// How large the folder was at each time.
    sizes: Later<About, Vec<(u64, u64)>>,
    /// How large the folder was at the time it is compared with.
    before: Option<(About, Option<u64>)>,
    /// The keyboard is at something that is gone, which cannot be selected.
    at_gone: Option<u32>,
    offset: f32,
}

impl Past {
    /// The drive has changed.
    pub fn update(&mut self, news: &News) {
        self.answer.update(news, |key| key.1);
        if let Some(answer) = &mut self.answer.value
            && !(news.gone.is_empty() && news.replaced.is_empty())
        {
            let there = |n: u32| !news.gone.contains(&n) && !news.replaced.contains_key(&n);
            answer.changes.list.retain(|c| c.now.is_none_or(there));
        }
    }

    /// Takes over what the user has chosen.
    pub fn continue_from(&mut self, old: &Self) {
        self.chosen = old.chosen;
    }

    /// Finds out which times are known, and which one of them to compare with.
    fn moments(
        &mut self,
        ctx: &egui::Context,
        disk: &Disk,
        origin: Origin,
        now: u64,
    ) -> Option<(Vec<Moment>, Option<usize>)> {
        let tree = (origin == Origin::MadeUp).then(|| disk.tree.clone());
        let moments = self.moments.get(ctx, (disk.id, stored::changes()), move || match (origin, tree) {
            (Origin::Drive(serial, capacity), _) => {
                Store::new().map_or_else(Vec::new, |store| store.moments(serial, capacity))
            }
            (Origin::MadeUp, Some(tree)) => Moment::made_up(&tree),
            _ => Vec::new(),
        })?;
        let moments = moments.clone();
        let index = to_compare_with(&moments, self.chosen, now);
        if let Some(moment) = index.map(|i| moments[i].clone()) {
            self.then.get(ctx, (disk.id, moment.time), move || Then {
                time: moment.time,
                tree: moment.load().ok().map(Arc::new),
            });
        }
        Some((moments, index))
    }

    /// How much more a folder takes up than at the time it is compared with,
    /// and which time that is, in words.
    pub fn more(
        &mut self,
        ctx: &egui::Context,
        disk: &Disk,
        location: u32,
        origin: Origin,
        now: u64,
    ) -> Option<(i64, String)> {
        if origin == Origin::Nowhere || disk.is_filtered() {
            return None;
        }
        self.moments(ctx, disk, origin, now)?;
        let time = self.then.value.as_ref()?.time;
        let more = disk.bytes(location) as i64 - self.size_then(disk, location, time)?? as i64;
        (more.unsigned_abs() >= LEAST).then(|| (more, in_words(time, now)))
    }

    /// How large a folder was at that time, or nothing in the inner one if it
    /// was not there. Nothing in the outer one as long as that is not known.
    fn size_then(&mut self, disk: &Disk, location: u32, time: u64) -> Option<Option<u64>> {
        let tree = self.then.value.as_ref().filter(|then| then.time == time)?.tree.as_ref()?;
        let about = (disk.id, location, time);
        if self.before.is_none_or(|(a, _)| a != about) {
            let size = disk.tree.same_in(tree, location).map(|n| tree.allocated[n as usize]);
            self.before = Some((about, size));
        }
        self.before.map(|(_, size)| size)
    }

    pub fn ui(
        &mut self,
        ui: &mut Ui,
        disk: &Arc<Disk>,
        view: &View,
        origin: Origin,
        now: u64,
    ) -> Option<Wish> {
        let palette = theme::palette(ui.visuals().dark_mode);
        if disk.is_filtered() {
            let why = "The changes are always about everything, and not only about what you search for.";
            let clear = message(ui, "Changes cannot be searched", why, Some("Clear the search"), palette);
            return clear.then_some(Wish::ClearSearch);
        }
        if origin == Origin::Nowhere {
            let why = "Files Explorer keeps how a drive looks once a day, but only for whole drives with \
                       NTFS that it may read with administrator rights.";
            message(ui, "There is nothing to compare with", why, None, palette);
            return None;
        }
        let (moments, index) = self.moments(ui.ctx(), disk, origin, now)?;
        let Some(index) = index else {
            let off = origin != Origin::MadeUp && Store::new().is_none_or(|s| !s.is_on());
            let why = if off {
                "Files Explorer does not remember drives. If you turn that on in the settings, it keeps how \
                 this drive looks once a day."
            } else {
                "Files Explorer keeps how this drive looks once a day. The next time you open it, you can see \
                 here what has changed."
            };
            message(ui, "There is nothing to compare with yet", why, None, palette);
            return None;
        };
        self.work(ui.ctx(), disk, view.location, &moments);
        self.show(ui, disk, view, &moments, index, now, palette)
    }

    /// Has everything worked out that is not known yet.
    fn work(&mut self, ctx: &egui::Context, disk: &Arc<Disk>, location: u32, moments: &[Moment]) {
        if let Some(Then { time, tree: Some(then) }) = self.then.value.clone() {
            let (shared, about) = (disk.clone(), (disk.id, location, time));
            self.answer.get(ctx, about, move || {
                let changes = compare(&then, &shared.tree, location, LEAST);
                Answer { about, then, changes }
            });
        }
        let last = moments.last().map_or(0, |m| m.time);
        let (disk, moments) = (disk.clone(), moments.to_vec());
        self.sizes.get(ctx, (disk.id, location, last), move || {
            // Only the names on the way are needed from here on, so that changes
            // on the drive do not have to wait.
            let way = Way::new(&disk.tree, location);
            drop(disk);
            let size = |m: &Moment| {
                if way.0.is_empty() {
                    return Some(m.bytes);
                }
                let then = m.load().ok()?;
                Some(way.find(&then).map_or(0, |n| then.allocated[n as usize]))
            };
            moments.iter().filter_map(|m| Some((m.time, size(m)?))).collect()
        });
    }

    #[expect(clippy::too_many_arguments)]
    fn show(
        &mut self,
        ui: &mut Ui,
        disk: &Disk,
        view: &View,
        moments: &[Moment],
        index: usize,
        now: u64,
        palette: &Palette,
    ) -> Option<Wish> {
        let time = moments[index].time;
        let about = |time| (disk.id, view.location, time);
        let margin = egui::Margin { left: 16, right: 16, top: 12, bottom: 8 };
        let mut choice = None;
        let before = self.size_then(disk, view.location, time);
        let lost = self.then.value.as_ref().is_some_and(|t| t.time == time && t.tree.is_none());
        egui::Frame::new().inner_margin(margin).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let bytes = disk.bytes(view.location);
            let row = |ui: &mut Ui, content: &mut dyn FnMut(&mut Ui)| {
                let (size, layout) = (vec2(ui.available_width(), 30.0), Layout::left_to_right(Align::Center));
                ui.allocate_ui_with_layout(size, layout, content);
            };
            let title = |ui: &mut Ui| {
                let more = before.map(|b| bytes as i64 - b.unwrap_or(0) as i64);
                let waiting = if lost { "Not known any more" } else { "Comparing" };
                let text = more.map_or(waiting.to_owned(), in_total);
                keys::announce(&ui.label(RichText::new(text).font(theme::strong(20.0))));
            };
            let mut since = |ui: &mut Ui| {
                ui.label(RichText::new("since").color(palette.quiet));
                choice = choose(ui, moments, index, now);
            };
            if ui.available_width() < 400.0 {
                row(ui, &mut |ui| title(ui));
                row(ui, &mut since);
            } else {
                row(ui, &mut |ui| {
                    title(ui);
                    since(ui);
                });
            }
            let text = match before {
                Some(Some(before)) => format!("{} then, {} now", size_text(before), size_text(bytes)),
                Some(None) => format!("Not there then, or under {}", size_text(LEAST)),
                None => String::new(),
            };
            ui.label(RichText::new(text).color(palette.quiet));
            let last = moments.last().map_or(0, |m| m.time);
            let known = self.sizes.value.as_ref().filter(|_| self.sizes.is_for(about(last)));
            // Two points do not say more than the two numbers.
            if moments.len() > 1 {
                ui.add_space(8.0);
                let mut points = known.cloned().unwrap_or_default();
                points.push((now.max(time), bytes));
                choice = chart(ui, &points, time, now, palette).or(choice);
            }
        });
        if let Some(time) = choice {
            self.chosen = Some(time);
            ui.ctx().request_repaint();
        }
        let Some(answer) = self.answer.value.as_ref().filter(|a| a.about == about(time)) else {
            // The keyboard stays here until the list is back.
            let area = ui.available_rect_before_wrap();
            Part::Changes.begin(ui, area, true).show(ui, area, None, |_, _| ());
            return None;
        };
        if answer.changes.list.is_empty() {
            let text = format!("Nothing here has changed by {} or more", size_text(LEAST));
            ui.vertical_centered(|ui| {
                ui.add_space(32.0);
                ui.label(RichText::new(text).color(palette.quiet));
            });
            return None;
        }
        list(ui, disk, view, answer, (&mut self.at_gone, &mut self.offset), palette)
    }
}

/// The names on the way to a folder.
struct Way(Vec<Vec<u8>>);

impl Way {
    fn new(tree: &Tree, folder: u32) -> Self {
        let mut names = Vec::new();
        let mut at = folder;
        while at != tree.root && at != NONE {
            names.push(tree.name(at).to_vec());
            at = tree.parent[at as usize];
        }
        names.reverse();
        Self(names)
    }

    fn find(&self, tree: &Tree) -> Option<u32> {
        self.0.iter().try_fold(tree.root, |at, name| tree.children(at).find(|&n| tree.name(n) == &name[..]))
    }
}

/// The one that the user has chosen, or the one closest to a week ago.
fn to_compare_with(moments: &[Moment], chosen: Option<u64>, now: u64) -> Option<usize> {
    let wanted = chosen.unwrap_or(now.saturating_sub(USUAL));
    (0..moments.len()).min_by_key(|&i| moments[i].time.abs_diff(wanted))
}

pub fn in_total(more: i64) -> String {
    let size = size_text(more.unsigned_abs());
    match more {
        _ if more.unsigned_abs() < LEAST => "As large as before".to_owned(),
        1.. => format!("{size} more"),
        _ => format!("{size} less"),
    }
}

/// With a sign. Not the hyphen, which is hardly to be seen.
fn signed(more: i64) -> String {
    format!("{}{}", if more < 0 { "\u{2212}" } else { "+" }, size_text(more.unsigned_abs()))
}

/// Something to read in place of the view. Tells whether the button was clicked.
pub fn message(ui: &mut Ui, title: &str, text: &str, button: Option<&str>, palette: &Palette) -> bool {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.35);
        keys::announce(&ui.label(RichText::new(title).font(theme::strong(16.0))));
        ui.add_space(4.0);
        ui.set_max_width(420.0_f32.min(ui.available_width() - 32.0));
        ui.label(RichText::new(text).color(palette.quiet));
        ui.add_space(8.0);
        button.is_some_and(|b| ui.button(b).clicked())
    })
    .inner
}

/// The times to compare with, the last one first. Gives the one that is clicked.
fn choose(ui: &mut Ui, moments: &[Moment], index: usize, now: u64) -> Option<u64> {
    let mut choice = None;
    let text = in_words(moments[index].time, now);
    let shown = egui::ComboBox::from_id_salt("since")
        .selected_text(RichText::new(text).font(theme::strong(13.0)))
        .width(150.0)
        .height(360.0)
        .show_ui(ui, |ui| {
            for (i, m) in moments.iter().enumerate().rev() {
                let words = in_words(m.time, now);
                let first = words.chars().next().map_or(String::new(), |c| c.to_uppercase().collect());
                let text = first + words.get(1..).unwrap_or_default();
                if ui.selectable_label(i == index, text).clicked() {
                    choice = Some(m.time);
                }
            }
        });
    keys::describe(&shown.response, |n| n.set_label("Compare with"));
    choice
}

/// Steps between lines that are easy to read, with at most three of them.
fn step(from: u64, to: u64, unit: u64) -> u64 {
    let span = (to - from).max(1);
    let mut size = 1;
    while span / size >= unit {
        size *= unit;
    }
    let mut step = size;
    for factor in [2, 5, 10, 20, 50, 100, 200, 500, 1000].into_iter() {
        if span / step <= 3 {
            break;
        }
        step = size * factor;
    }
    step
}

/// The size over time. The last point is now. What is compared stands out.
/// Gives the time that is clicked.
fn chart(ui: &mut Ui, points: &[(u64, u64)], since: u64, now: u64, palette: &Palette) -> Option<u64> {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), CHART), Sense::CLICK);
    let text = "How the size has changed over time. The box above has the same times.";
    response.widget_info(|| WidgetInfo::labeled(Role::Image, true, text));
    let (first, last) = (points.first()?, points.last()?);
    if points.len() < 2 {
        return None;
    }
    let plot = Rect::from_min_max(rect.min + vec2(64.0, 8.0), rect.max - vec2(12.0, 22.0));
    let (least, most) = points.iter().fold((u64::MAX, 0), |(a, b), p| (a.min(p.1), b.max(p.1)));
    let room = ((most - least) / 10).max(LEAST);
    let (low, high) = (least.saturating_sub(room), most + room);
    let x = |time: u64| {
        let part = (time - first.0.min(time)) as f64 / (last.0 - first.0).max(1) as f64;
        plot.left() + plot.width() * part as f32
    };
    let y = |bytes: u64| plot.bottom() - plot.height() * ((bytes - low) as f64 / (high - low) as f64) as f32;
    let painter = ui.painter_at(rect.expand(2.0));
    let small = |text: &str| clipped(&painter, text, theme::regular(12.0), palette.quiet, 120.0);

    let step = step(low, high, crate::settings::step());
    for bytes in (1..=4).map(|i| (low / step + i) * step).filter(|b| *b <= high) {
        let y = y(bytes).round() + 0.5;
        painter.hline(plot.x_range(), y, Stroke::new(1.0, palette.line));
        text_at(
            &painter,
            pos2(plot.left() - 8.0, y),
            Align2::RIGHT_CENTER,
            small(&size_text(bytes)),
            palette.quiet,
        );
    }
    let count = ((plot.width() / 110.0) as u64).clamp(1, 6);
    for i in 0..=count {
        let time = first.0 + (last.0 - first.0) / count * i;
        let (text, align) = match i {
            0 => (in_short(time), Align2::LEFT_TOP),
            _ if i == count => ("Now".to_owned(), Align2::RIGHT_TOP),
            _ => (in_short(time), Align2::CENTER_TOP),
        };
        text_at(&painter, pos2(x(time), plot.bottom() + 6.0), align, small(&text), palette.quiet);
    }

    // The way from the time it is compared with stands out from what was before.
    let at = |p: &(u64, u64)| pos2(x(p.0), y(p.1));
    let from = points.iter().position(|p| p.0 == since).unwrap_or(0);
    let line = |points: &[(u64, u64)], color: Color32| {
        painter.line(points.iter().map(at).collect(), Stroke::new(2.0, color));
    };
    line(&points[..=from], palette.bar);
    line(&points[from..], palette.accent);
    let dot = |p: &(u64, u64), radius: f32, color: Color32| {
        painter.circle_filled(at(p), radius + 2.0, palette.ground);
        painter.circle_filled(at(p), radius, color);
    };
    dot(&points[from], 5.0, palette.accent);
    dot(last, 4.0, palette.accent);

    let pointer = response.hover_pos()?;
    let near =
        points.iter().min_by(|a, b| (x(a.0) - pointer.x).abs().total_cmp(&(x(b.0) - pointer.x).abs()))?;
    painter.vline(at(near).x.round() + 0.5, plot.y_range(), Stroke::new(1.0, palette.quiet));
    dot(near, 4.0, palette.text);
    let is_now = near.0 == last.0;
    let when = if is_now { "now".to_owned() } else { in_words(near.0, now) };
    let clicked = response.clicked() && !is_now;
    response
        .on_hover_cursor(if is_now { egui::CursorIcon::Default } else { egui::CursorIcon::PointingHand })
        .on_hover_ui_at_pointer(|ui| {
            ui.label(RichText::new(size_text(near.1)).font(theme::strong(13.0)));
            ui.label(when);
            if !is_now && near.0 != since {
                ui.label(RichText::new("Click to compare with this").color(palette.quiet));
            }
        });
    clicked.then_some(near.0)
}

/// As much of a path as there is room for. The last folders say the most.
pub fn path_end(painter: &egui::Painter, path: &str, color: Color32, width: f32) -> Arc<egui::Galley> {
    let font = theme::regular(13.0);
    let whole = |text: String| painter.layout_no_wrap(text, font.clone(), color);
    let mut rest = path;
    let mut galley = whole(path.to_owned());
    while galley.size().x > width {
        let Some((_, after)) = rest.split_once('\\') else {
            let text = if rest == path { path.to_owned() } else { format!("…\\{rest}") };
            return clipped(painter, &text, font, color, width);
        };
        rest = after;
        galley = whole(format!("…\\{rest}"));
    }
    galley
}

/// What a row says about a change.
struct Told {
    name: String,
    /// The folder it is in, or was in.
    folder: String,
    was: String,
    is: String,
    /// More about it, in whole sentences.
    more: Option<String>,
}

fn tell(disk: &Disk, then: &Tree, location: u32, c: &Change) -> Told {
    let text = |tree: &Tree, n: u32| String::from_utf8_lossy(tree.name(n)).into_owned();
    // From the folder that is shown, as everything is in there.
    let depth = disk.ancestors(location).len();
    let folders = |tree: &Tree, n: u32| {
        let mut names = Vec::new();
        let mut at = tree.parent[n as usize];
        while at != NONE && at != tree.root {
            if !tree.is_group(at) || names.is_empty() {
                names.push(text(tree, at));
            }
            at = tree.parent[at as usize];
        }
        names.reverse();
        names
    };
    let near = |tree: &Tree, n: u32| {
        let all = folders(tree, n);
        all.get(depth - 1..).map_or(String::new(), |names| names.join("\\"))
    };
    let whole = |tree: &Tree, n: u32| {
        let mut all = vec![disk.name(disk.tree.root)];
        all.extend(folders(tree, n));
        all.join("\\")
    };
    let known =
        |bytes: u64| if bytes < LEAST { format!("Under {}", size_text(LEAST)) } else { size_text(bytes) };
    match (c.then, c.now) {
        (Some(t), None) => {
            let moved = c.moved.map(|n| {
                let same = text(&disk.tree, n) == text(then, t);
                let name = if same { String::new() } else { format!(" as {}", text(&disk.tree, n)) };
                format!("It is in {} now{name}.", whole(&disk.tree, n))
            });
            Told {
                name: text(then, t),
                folder: near(then, t),
                was: size_text(c.before),
                is: if moved.is_some() { "Moved" } else { "Deleted" }.to_owned(),
                more: moved.or(Some("It is not there any more.".to_owned())),
            }
        }
        (t, Some(n)) => {
            let moved = c.moved.map(|t| {
                let same = text(&disk.tree, n) == text(then, t);
                let name = if same { String::new() } else { format!(" as {}", text(then, t)) };
                format!("It was in {} then{name}.", whole(then, t))
            });
            let new = format!("It was not there then, or took up less than {}.", size_text(LEAST));
            Told {
                name: disk.name(n),
                folder: near(&disk.tree, n),
                was: match (t, &moved) {
                    (Some(_), _) => size_text(c.before),
                    (None, Some(_)) => "Moved".to_owned(),
                    (None, None) => "New".to_owned(),
                },
                is: known(c.after),
                more: moved.or_else(|| t.is_none().then_some(new)),
            }
        }
        (None, None) => unreachable!("a change is about something"),
    }
}

/// `place`: what is gone and has the keyboard, and how far the list is scrolled.
fn list(
    ui: &mut Ui,
    disk: &Disk,
    view: &View,
    answer: &Answer,
    (at_gone, offset): (&mut Option<u32>, &mut f32),
    palette: &Palette,
) -> Option<Wish> {
    ui.spacing_mut().item_spacing.y = 0.0;
    let rows = &answer.changes.list;
    let width = ui.available_width() - 14.0;
    let (sizes, folders) = (width > 440.0, width > 560.0);
    let bars = ((width - 440.0) * 0.4).clamp(48.0, 160.0);
    let change = width - bars - 12.0;
    let (is, was) = (change - 96.0, change - 96.0 - 84.0);
    let end = if sizes { was - 84.0 } else { change - 96.0 };
    let names = if folders { (end - 16.0) * 0.52 } else { end - 16.0 };
    let mut columns = vec![(16.0, Align2::LEFT_CENTER, "Name"), (change, Align2::RIGHT_CENTER, "Change")];
    if folders {
        columns.push((16.0 + names, Align2::LEFT_CENTER, "Folder"));
    }
    if sizes {
        columns.extend([(was, Align2::RIGHT_CENTER, "Then"), (is, Align2::RIGHT_CENTER, "Now")]);
    }
    header(ui, &columns, palette);
    let most = rows.iter().map(|c| c.more().unsigned_abs()).max().unwrap_or(1).max(1);
    // Room to the left only if something has become smaller.
    let shrunk = rows.iter().map(|c| c.more().min(0).unsigned_abs()).max().unwrap_or(0);
    let grown = rows.iter().map(|c| c.more().max(0).unsigned_abs()).max().unwrap_or(0);
    let scale = f64::from(bars - 2.0) / (shrunk + grown).max(most) as f64;
    let axis = change + 12.0 + (shrunk as f64 * scale) as f32 + 1.0;

    let mut wish = None;
    let mut scrolled = egui::ScrollArea::vertical().auto_shrink(false);
    let area = ui.available_rect_before_wrap();
    let list = Part::Changes.begin(ui, area, true);
    let nodes = || rows.iter().filter_map(|c| c.now);
    if view.at().is_some() {
        *at_gone = None;
    }
    let is_at = |c: &Change, gone: Option<u32>| match c.now {
        Some(n) => gone.is_none() && view.at() == Some(n),
        None => gone.is_some() && c.then == gone,
    };
    let page = keys::page(ui, ROW);
    let mut to = rows.iter().position(|c| is_at(c, *at_gone));
    let mut moved = list.arrived && to.is_some();
    let mut last: Option<Action> = None;
    for (key, held) in list.presses(ui, &[&keys::STEPS[..], &[Key::Space]].concat()) {
        if let Some(row) = keys::step(key, to, rows.len(), page) {
            (to, moved) = (Some(row), true);
            last = Some(match rows[row].now {
                Some(n) => view.step(nodes(), n, held, last.as_ref()),
                None => Action::Clear,
            });
            *at_gone = rows[row].then.filter(|_| rows[row].now.is_none());
        } else if let Some(n) = to.and_then(|row| rows[row].now) {
            last = Some(view.press(n, held));
        }
    }
    wish = last.map(Wish::Do).or(wish);
    let room = ui.available_height();
    if let Some(offset) = to.filter(|_| moved).and_then(|row| offset_for(row, ROW, *offset, room)) {
        scrolled = scrolled.vertical_scroll_offset(offset);
    }
    let current = to;
    let mut draw = |ui: &mut Ui, list: &mut List, range: Range<usize>| {
        for i in range {
            let Some(c) = rows.get(i) else {
                // Everything adds up.
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                let text = format!("Smaller changes add up to {}", signed(answer.changes.rest));
                let g = clipped(ui.painter(), &text, theme::regular(13.0), palette.quiet, width);
                text_at(
                    ui.painter(),
                    pos2(rect.left() + 16.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    g,
                    palette.quiet,
                );
                continue;
            };
            let told = tell(disk, &answer.then, view.location, c);
            let gone = c.now.is_none();
            let more = signed(c.more());
            let place = if told.folder.is_empty() { String::new() } else { format!(", in {}", told.folder) };
            let label = format!("{}, {more}{place}. Then: {}. Now: {}.", told.name, told.was, told.is);
            let (rect, response) = list.row(ui, (c.now, c.then), ROW, current == Some(i));
            let selected = c.now.is_some_and(|n| view.is_selected(n));
            response.widget_info(|| WidgetInfo::labeled(Role::ListBoxOption, true, &label));
            keys::describe(&response, |n| {
                n.set_selected(selected);
                n.set_position_in_set(i);
            });
            theme::plate(ui.painter(), Part::Changes.plate(rect), 4, selected, response.hovered(), palette);
            let painter = ui.painter_at(rect);
            let y = rect.center().y;
            let ink = if gone { palette.quiet } else { palette.text };
            let put = |x: f32, align, text: &str, color, width| {
                let g = clipped(&painter, text, theme::regular(13.0), color, width);
                text_at(&painter, pos2(rect.left() + x, y), align, g, color);
            };
            let struck = gone && c.moved.is_none();
            let g = clipped_as(&painter, &told.name, (theme::regular(13.0), struck), ink, names - 12.0);
            text_at(&painter, pos2(rect.left() + 16.0, y), Align2::LEFT_CENTER, g, ink);
            if folders {
                let g = path_end(&painter, &told.folder, palette.quiet, end - names - 28.0);
                let at = pos2(rect.left() + 16.0 + names, y);
                text_at(&painter, at, Align2::LEFT_CENTER, g, palette.quiet);
            }
            if sizes {
                put(was, Align2::RIGHT_CENTER, &told.was, palette.quiet, 80.0);
                put(is, Align2::RIGHT_CENTER, &told.is, palette.quiet, 80.0);
            }
            put(change, Align2::RIGHT_CENTER, &more, palette.text, 92.0);
            let length = (c.more().unsigned_abs() as f64 * scale) as f32;
            // What takes up more is what people look for. The side says the same.
            let (x, color) = (rect.left() + axis, if c.more() < 0 { palette.bar } else { palette.accent });
            let bar = if c.more() < 0 {
                x - 1.0 - length.max(1.0)..=x - 1.0
            } else {
                x + 1.0..=x + 1.0 + length.max(1.0)
            };
            let bar = Rect::from_x_y_ranges(*bar.start()..=*bar.end(), y - 4.0..=y + 4.0);
            painter.rect_filled(bar, 2.0, color);
            painter.vline(x.round() + 0.5, rect.y_range(), Stroke::new(1.0, palette.line));

            if let Some(n) = c.now {
                if response.secondary_clicked() {
                    wish = Some(Wish::Do(Action::Menu(n)));
                } else if response.double_clicked() {
                    let to = if disk.is_folder(n) { n } else { disk.tree.parent[n as usize] };
                    wish = Some(Wish::Do(Action::Go(to)));
                } else if response.clicked() {
                    wish = Some(Wish::Do(view.pick(nodes(), n, ui.input(|i| i.modifiers))));
                }
            } else if response.clicked() || response.secondary_clicked() {
                *at_gone = c.then;
                wish = Some(Wish::Do(Action::Clear));
            }
            response.on_hover_ui(|ui| {
                let whole = [disk.path(view.location), told.folder.clone(), told.name.clone()];
                ui.label(whole.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\\"));
                if let Some(more) = &told.more {
                    ui.label(more);
                }
            });
        }
    };
    let count = rows.len() + usize::from(answer.changes.rest.unsigned_abs() >= LEAST);
    let all =
        |ui: &mut Ui, list: &mut List| scrolled.show_rows(ui, ROW, count, |ui, range| draw(ui, list, range));
    let out = list.show(ui, area, Some(rows.len()), all);
    *offset = out.state.clamped_offset().y;
    wish
}
