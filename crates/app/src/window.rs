//! The result of one scan and how the user looks at it.

use crate::disk::{self, Disk, News};
use crate::follow::{Follow, State};
use crate::pace::Pace;
use crate::scan::{Found, How, Target};
use crate::search::Search;
use crate::stored::{About, Store};
use crate::treemap::BRANCHES;
use crate::views::{Lists, Pane};
use crate::{layout, summary, theme, tree, treemap};
use eframe::egui::{self, RichText, Ui};
use fx_index::NONE;
use fx_volume::journal::Position;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Changes on the drive may take this long in one frame.
const AT_ONCE: Duration = Duration::from_millis(4);
/// Bytes of the journal between one time that a drive is kept and the next.
/// Windows usually has room for four times as many, and going through them
/// takes less than a tenth of a second.
const KEEP_EVERY: u64 = 8 << 20;
/// For how long a drive is only followed, and not read again.
const TRUSTED: Duration = Duration::from_secs(7 * 24 * 3600);
/// What is in use and what the files add up to may drift apart by one part in
/// so many of the drive. If it is more, something else has written to it.
const APART: u64 = 100;
/// How often to search again while the drive is in use.
const SEARCH_EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ColorBy {
    Type,
    Age,
    Folder,
}

/// What all panes share.
pub struct View {
    pub location: u32,
    pub selected: Option<u32>,
    pub color_by: ColorBy,
    pub highlight: Option<usize>,
    /// The folders that have a colour of their own, when colouring by folder.
    pub branches: [u32; BRANCHES],
}

impl View {
    pub fn new(location: u32) -> Self {
        let branches = [NONE; BRANCHES];
        Self { location, selected: None, color_by: ColorBy::Type, highlight: None, branches }
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    Select(u32),
    Go(u32),
    Out,
}

/// The next folder up, skipping those that hold nothing but this one.
pub fn outwards(disk: &Disk, location: u32) -> Option<u32> {
    let mut at = disk.tree.parent[location as usize];
    while at != NONE {
        if layout::follow(disk, at) == at || disk.tree.parent[at as usize] == NONE {
            return Some(at);
        }
        at = disk.tree.parent[at as usize];
    }
    None
}

pub struct Window {
    pub target: Target,
    whole: Arc<Disk>,
    /// What the panes show: everything, or what the search finds.
    pub disk: Arc<Disk>,
    pub search: Search,
    /// The drive has changed since the search.
    outdated: bool,
    pace: Pace,
    /// Tells what changes on the drive.
    follow: Option<Follow>,
    /// Why it has to be read again, if so.
    pub again: Option<&'static str>,
    /// If it was opened from what was kept from an earlier time.
    pub stored: Option<About>,
    /// When it was as it is shown.
    pub as_of: SystemTime,
    scanned: SystemTime,
    serial: Option<u32>,
    /// Up to where it was kept for the next time.
    pub kept: Option<Position>,
    /// The longest time that a frame has spent on changes.
    pub slowest: Duration,
    pub how: How,
    pub complete: bool,
    pub took: Duration,
    /// The user does not want to be told how the scan went.
    pub notice_hidden: bool,
    pub view: View,
    pub pane: Pane,
    pub lists: Lists,
    pub tree: tree::Tree,
    pub treemap: treemap::Treemap,
    pub summary: summary::Summary,
}

impl Window {
    pub fn new(target: Target, found: Found) -> Self {
        let Found { disk, how, took, complete, follow, serial, stored } = found;
        let disk = Arc::new(disk);
        let root = disk.tree.root;
        Self {
            view: View::new(root),
            tree: tree::Tree::new(&disk),
            treemap: Default::default(),
            summary: summary::Summary::default(),
            outdated: false,
            pace: Pace::default(),
            follow,
            again: None,
            as_of: stored.as_ref().map_or_else(SystemTime::now, |s| s.as_of),
            scanned: stored.as_ref().map_or_else(SystemTime::now, |s| s.scanned),
            kept: stored.as_ref().map(|s| s.position),
            stored,
            serial,
            slowest: Duration::ZERO,
            notice_hidden: false,
            target,
            whole: disk.clone(),
            disk,
            search: Search::default(),
            pane: Pane::Map,
            lists: Lists::default(),
            how,
            complete,
            took,
        }
    }

    /// Shows the same place in the same way as `old`, an earlier look at the
    /// same drive, as far as it is still there.
    pub fn continue_from(&mut self, old: &Self) {
        if let Some(found) = self.search.take_over(old.search.text(), &self.whole) {
            self.disk = Arc::new(found);
        }
        self.pane = old.pane;
        let location = old.disk.ancestors(old.view.location);
        let wanted = old.tree.expanded().chain(old.view.selected).chain(location.iter().copied());
        let same = find_again(&old.disk, &self.disk, wanted);
        let here = location.iter().rev().find_map(|n| same.get(n).copied());
        self.view.location = here.filter(|&n| self.disk.is_folder(n)).unwrap_or(self.disk.tree.root);
        self.view.selected = old.view.selected.and_then(|n| same.get(&n).copied());
        self.view.color_by = old.view.color_by;
        self.view.highlight = old.view.highlight;
        let open = old.tree.expanded().filter_map(|n| same.get(&n).copied());
        self.tree.continue_from(&old.tree, &self.disk, open, self.view.selected);
    }

    /// Everything there is, without the search.
    pub fn whole(&self) -> &Disk {
        &self.whole
    }

    pub fn search_for(&mut self, text: String, ctx: &egui::Context) {
        if let Some(disk) = self.search.set(text, &self.whole, ctx) {
            self.disk = disk;
        }
    }

    /// Whether changes on the drive show up, if it is possible at all.
    pub fn state(&self) -> Option<&State> {
        self.follow.as_ref().map(|f| &f.state)
    }

    /// When all of it was read.
    pub fn scanned(&self) -> SystemTime {
        self.scanned
    }

    /// Whether it has to be read again. Says so only once.
    pub fn has_to_be_read_again(&mut self) -> bool {
        let Some(state) = self.follow.as_ref().map(|f| &f.state) else { return false };
        let apart = |s: &About| self.unaccounted().map_or(0, |now| now.abs_diff(s.unaccounted));
        let why = match (state, &self.stored) {
            _ if self.again.is_some() => return false,
            (State::Behind, _) => "as more has changed than Windows kept track of",
            (State::Live, Some(s)) if apart(s) > s.capacity / APART => {
                "as something has changed that Windows does not know of"
            }
            (State::Live, Some(s)) if s.scanned.elapsed().is_ok_and(|t| t > TRUSTED) => {
                "to be sure, as the last time was over a week ago"
            }
            _ => return false,
        };
        self.again = Some(why);
        true
    }

    /// Keeps what there is for the next time, if enough has changed since the last time.
    fn keep(&mut self) {
        let Some(follow) = self.follow.as_ref().filter(|f| f.state == State::Live) else { return };
        let (Some(serial), Some(position)) = (self.serial, follow.position) else { return };
        let recent =
            |k: Position| k.journal == position.journal && position.next.saturating_sub(k.next) < KEEP_EVERY;
        if self.kept.is_some_and(recent) || self.again.is_some() {
            return;
        }
        self.kept = Some(position);
        let (Some(store), Some((capacity, _))) = (Store::new(), self.whole.capacity) else { return };
        let about = About {
            serial,
            capacity,
            position,
            as_of: SystemTime::now(),
            scanned: self.scanned,
            unaccounted: self.unaccounted().unwrap_or(0),
            by_kind: self.whole.by_kind(self.whole.tree.root),
        };
        let tree = self.whole.tree.clone();
        // If it does not work, the drive is read again the next time.
        std::thread::spawn(move || {
            if tree.gone.is_empty() {
                return store.save(&about, &tree);
            }
            let there = tree.without_gone();
            drop(tree);
            store.save(&about, &there)
        });
    }

    /// Call once per frame.
    pub fn update(&mut self, ctx: &egui::Context) {
        if let Some((mut found, again)) = self.search.found() {
            if again {
                // To the panes it is the same one, with other contents.
                (found.id, found.version) = (self.disk.id, self.disk.version + 1);
                self.disk = Arc::new(found);
                self.pace.done(Instant::now(), SEARCH_EVERY);
                self.tell(&News { all: true, ..News::default() });
            } else {
                self.disk = Arc::new(found);
            }
        }
        self.apply(ctx);
        if self.outdated && self.disk.is_filtered() && self.pace.is_due(ctx) {
            self.outdated = false;
            self.search.again(&self.whole, ctx);
        }
    }

    /// Applies what has changed on the drive, as much as there is time for in one frame.
    fn apply(&mut self, ctx: &egui::Context) {
        let Some(mut follow) = self.follow.take() else { return };
        let start = Instant::now();
        let mut any = false;
        while start.elapsed() < AT_ONCE {
            let Some(fresh) = follow.next() else { break };
            let way = self.disk.ancestors(self.view.location);
            let chosen = self.view.selected.map(|n| self.disk.ancestors(n));
            let changes = &fresh.changes;
            let (up_to_date, position) = (changes.up_to_date, changes.position);
            let news = if changes.records.is_empty() && fresh.capacity.is_none() {
                Some(News::default())
            } else {
                any |= !changes.records.is_empty();
                disk::apply(&mut self.whole, &mut self.disk, &mut follow.live, changes, fresh.capacity)
            };
            let Some(news) = news else {
                // Something in the background still uses the old state.
                follow.put_back(fresh);
                ctx.request_repaint_after(Duration::from_millis(5));
                break;
            };
            follow.position = Some(position);
            if up_to_date {
                follow.state = State::Live;
                // From here on, what is deleted stays visible.
                follow.live.keep_gone();
                self.as_of = SystemTime::now();
            }
            self.outdated |= any;
            self.keep_place(&news, &way, chosen.as_deref());
            self.tell(&news);
        }
        if any {
            self.slowest = self.slowest.max(start.elapsed());
        }
        self.follow = Some(follow);
        self.keep();
    }

    fn tell(&mut self, news: &News) {
        self.tree.update(news);
        self.treemap.update(news);
        self.summary.update(news);
        self.lists.update(news);
    }

    /// Leaves a folder that is gone, and nothing selected that is, but rather
    /// what marks its place. `way` leads to the folder that was shown before, and
    /// `chosen` to what was selected.
    fn keep_place(&mut self, news: &News, way: &[u32], chosen: Option<&[u32]>) {
        let there = |n: &u32| {
            let there = !news.gone.contains(n) && self.disk.is_there(*n);
            // In the Recycle Bin is not there.
            there
                && (news.replaced.is_empty()
                    || !self.disk.ancestors(*n).iter().any(|a| news.replaced.contains_key(a)))
        };
        let mark = |way: &[u32]| way.iter().rev().find_map(|n| news.replaced.get(n).copied());
        let selected = match chosen {
            Some(way) if !way.last().is_some_and(there) => mark(way),
            _ => self.view.selected,
        };
        if !there(&self.view.location) {
            let last = way.iter().rev().copied().find(|n| there(n) && self.disk.is_folder(*n));
            self.view.location = last.unwrap_or(self.disk.tree.root);
        }
        self.view.selected = selected;
    }

    /// The folder with this path below the root. Upper and lower case do not matter.
    pub fn find(&self, names: &[String]) -> Option<u32> {
        let tree = &self.disk.tree;
        names.iter().try_fold(tree.root, |at, name| {
            let name = name.to_lowercase();
            let same = |&n: &u32| String::from_utf8_lossy(tree.name(n)).to_lowercase() == name;
            tree.children(at).filter(|&n| self.disk.is_folder(n)).find(same)
        })
    }

    pub fn act(&mut self, action: Action) {
        match action {
            Action::Select(node) => self.view.selected = Some(node),
            Action::Go(node) if self.disk.is_folder(node) => {
                if node != self.view.location {
                    self.view.location = node;
                    if self.view.color_by == ColorBy::Folder {
                        self.view.highlight = None;
                    }
                    self.view.selected = (node != self.disk.tree.root).then_some(node);
                    self.tree.expand(&self.disk, self.disk.ancestors(node));
                }
            }
            Action::Go(_) => {}
            Action::Out => {
                if let Some(node) = outwards(&self.disk, self.view.location) {
                    let from = self.view.location;
                    self.act(Action::Go(node));
                    self.view.selected = Some(from);
                }
            }
        }
    }

    /// The way to the current folder. Leaves out the middle if there is no room for all of it.
    pub fn breadcrumbs(&mut self, ui: &mut Ui, width: f32) {
        const AROUND: f32 = 34.0;
        const LONGEST: usize = 40;
        let palette = theme::palette(ui.visuals().dark_mode);
        let path = self.disk.ancestors(self.view.location);
        let shorten = |name: String| match name.char_indices().nth(LONGEST) {
            Some((end, _)) => format!("{}…", &name[..end]),
            None => name,
        };
        let names: Vec<String> = path.iter().map(|&n| shorten(self.disk.name(n))).collect();
        let last = path.len() - 1;
        let font = |i| if i == last { theme::strong(14.0) } else { theme::regular(14.0) };
        let room = |i: usize| {
            let galley = ui.painter().layout_no_wrap(names[i].clone(), font(i), palette.text);
            galley.size().x + AROUND
        };
        // The first and the last always stay.
        let mut from = last;
        let mut left = width - room(0) - room(last) - AROUND;
        while from > 1 && left >= room(from - 1) {
            from -= 1;
            left -= room(from);
        }
        let mut go = None;
        for (i, &node) in path.iter().enumerate() {
            if i > 0 && i < from {
                if i == 1 {
                    ui.label(RichText::new("›  …").color(palette.quiet)).on_hover_text(self.disk.path(node));
                }
                continue;
            }
            ui.label(RichText::new("›").color(palette.quiet));
            let text = RichText::new(&names[i]).font(font(i)).color(palette.text);
            if ui.add(egui::Button::new(text).frame_when_inactive(false)).clicked() && i != last {
                go = Some(node);
            }
        }
        if let Some(node) = go {
            self.act(Action::Go(node));
        }
    }

    /// Bytes in use on the drive that belong to nothing in the tree. Negative
    /// if the tree adds up to more, which only an estimate can.
    pub fn unaccounted(&self) -> Option<i64> {
        let (_, used) = self.disk.capacity?;
        Some(used as i64 - self.whole.bytes(self.whole.tree.root) as i64)
    }
}

/// Finds files and folders of one tree in another by their paths.
fn find_again(old: &Disk, new: &Disk, wanted: impl Iterator<Item = u32>) -> HashMap<u32, u32> {
    // Everything on the way there has to be found too.
    let mut by_parent = HashMap::<u32, HashMap<&[u8], u32>>::new();
    for mut node in wanted {
        loop {
            let parent = old.tree.parent[node as usize];
            if parent == NONE {
                break;
            }
            let siblings = by_parent.entry(parent).or_default();
            if siblings.insert(old.tree.name(node), node).is_some() {
                break;
            }
            node = parent;
        }
    }
    let mut found = HashMap::from([(old.tree.root, new.tree.root)]);
    let mut todo = vec![(old.tree.root, new.tree.root)];
    while let Some((from, to)) = todo.pop() {
        let Some(names) = by_parent.get(&from) else { continue };
        for child in new.tree.children(to) {
            if let Some(&node) = names.get(new.tree.name(child)) {
                found.insert(node, child);
                todo.push((node, child));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Why;

    fn window(files: u32) -> Window {
        let disk = crate::synthetic::disk(files);
        let how = How::FolderByFolder(Why::NoOtherWay);
        Window::new(
            Target::MadeUp(files),
            Found {
                disk,
                how,
                took: Duration::ZERO,
                complete: true,
                follow: None,
                serial: None,
                stored: None,
            },
        )
    }

    #[test]
    fn a_new_scan_keeps_the_place() {
        let mut old = window(20_000);
        let place = old.find(&["Users", "Anna", "AppData", "Local", "Packages"].map(String::from)).unwrap();
        old.act(Action::Go(place));
        old.view.color_by = ColorBy::Age;
        old.pane = Pane::Types;
        old.search.take_over("ext:dll", &old.whole);
        // The bulk differs in number, the folders are the same.
        let mut new = window(30_000);
        new.continue_from(&old);
        assert_eq!(new.disk.path(new.view.location), old.disk.path(place));
        assert_eq!(new.view.selected, Some(new.view.location));
        assert!(new.view.color_by == ColorBy::Age && new.pane == Pane::Types);
        // The search goes on, and does not touch the numbers of the whole drive.
        assert!(new.disk.is_filtered() && new.search.text() == "ext:dll");
        assert!(new.disk.bytes(0) < new.whole().bytes(0));
        let paths = |w: &Window| {
            let mut paths: Vec<_> = w.tree.expanded().map(|n| w.disk.path(n)).collect();
            paths.sort();
            paths
        };
        assert_eq!(paths(&new), paths(&old));
    }

    #[test]
    fn what_was_kept_is_not_trusted_forever() {
        const CAPACITY: u64 = 1 << 40;
        let again = |state: State, days: u64, drift: i64| {
            let mut w = window(2_000);
            let bytes = w.whole.bytes(w.whole.tree.root);
            w.disk = Arc::default();
            Arc::get_mut(&mut w.whole).unwrap().capacity = Some((CAPACITY, bytes + 5_000_000));
            w.disk = w.whole.clone();
            let mut follow = Follow::failed(&w.disk, &std::io::ErrorKind::Other.into());
            follow.state = state;
            w.follow = Some(follow);
            let scanned = SystemTime::now() - Duration::from_secs(days * 24 * 3600);
            w.stored = Some(About {
                serial: 1,
                capacity: CAPACITY,
                position: Position::default(),
                as_of: scanned,
                scanned,
                unaccounted: 5_000_000 + drift,
                by_kind: Default::default(),
            });
            let first = w.has_to_be_read_again().then(|| w.again.unwrap());
            assert!(!w.has_to_be_read_again(), "says so only once");
            first
        };
        let part = (CAPACITY / APART) as i64;
        assert_eq!(again(State::Live, 1, part / 2), None);
        assert!(again(State::Live, 1, part * 2).unwrap().contains("does not know"));
        assert!(again(State::Live, 1, -part * 2).unwrap().contains("does not know"));
        assert!(again(State::Live, 8, 0).unwrap().contains("a week"));
        assert!(again(State::Behind, 1, 0).unwrap().contains("kept track"));
        // First what is still to come, and only if it can come.
        assert_eq!(again(State::CatchingUp, 8, part * 2), None);
        assert_eq!(again(State::Declined, 8, part * 2), None);
    }

    #[test]
    fn a_drive_in_use_shows_up_everywhere() {
        // Lets the drive go on for one step at a time.
        let (step, wait) = std::sync::mpsc::channel::<()>();
        let mut busy = crate::synthetic::Busy::new(20_000);
        let mut w = window(20_000);
        let next = move || match wait.recv() {
            Ok(()) => Ok(busy.next()),
            Err(_) => Err(std::io::ErrorKind::Interrupted.into()),
        };
        w.follow = Some(Follow::start(&w.disk, next, || {}, || Some((1 << 40, 1 << 39)), Arc::new(|| {})));
        let ctx = egui::Context::default();
        let run = |w: &mut Window, done: &dyn Fn(&Window) -> bool| {
            let start = Instant::now();
            while !done(w) {
                assert!(start.elapsed() < Duration::from_secs(20), "it does not come");
                let _ = step.send(());
                w.update(&ctx);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let videos = |w: &Window| {
            let anna = w.find(&["Users", "Anna"].map(String::from))?;
            w.whole().children(anna).find(|&n| w.whole().name(n).starts_with("Export"))
        };
        assert!(w.state() == Some(&State::CatchingUp));
        run(&mut w, &|w| videos(w).is_some());
        assert!(w.state() == Some(&State::Live) && w.whole().capacity == Some((1 << 40, 1 << 39)));

        // In a folder that disappears.
        let folder = videos(&w).unwrap();
        w.act(Action::Go(folder));
        assert_eq!(w.view.location, folder);
        run(&mut w, &|w| w.view.location != folder);
        assert_eq!(w.whole().path(w.view.location), "C:\\Users\\Anna");
        // What marks its place is selected instead.
        let mark = w.view.selected.unwrap();
        let was = *w.whole().was(mark).unwrap();
        assert!(w.whole().name(mark).starts_with("Export") && was.folder && was.files == 8);
        assert!(!w.whole().is_folder(mark) && w.whole().bytes(mark) == 0);
        assert_eq!(w.whole().gone_from(w.view.location).filter(|(_, was)| was.folder).count(), 1);
        let parent = w.view.location;
        assert!(w.whole().room(parent) >= w.whole().bytes(parent) + was.allocated);

        // A search finds what was not there when it began.
        w.search_for("clip type:video".into(), &ctx);
        run(&mut w, &|w| w.disk.is_filtered());
        let id = w.disk.id;
        run(&mut w, &|w| w.disk.files(w.disk.tree.root) == 8);
        assert_eq!(w.disk.id, id, "still the same search");
        run(&mut w, &|w| w.disk.files(w.disk.tree.root) == 0);
    }

    #[test]
    fn what_is_gone_leads_to_the_folder_above() {
        let mut old = window(20_000);
        let users = old.find(&["users".into()]).unwrap();
        let anna = old.find(&["Users".into(), "ANNA".into()]).unwrap();
        assert_eq!(old.disk.tree.parent[anna as usize], users);
        assert!(old.find(&["Users".into(), "Nobody".into()]).is_none());
        old.act(Action::Go(anna));
        // The same drive, but the folder has another name now.
        let mut tree = crate::synthetic::tree(20_000);
        let at = tree.name_offset[anna as usize] as usize;
        tree.names[at] = b'E';
        let disk = Disk::new("C:".into(), tree, crate::synthetic::NOW);
        let found = Found {
            disk,
            how: How::MadeUp,
            took: Duration::ZERO,
            complete: true,
            follow: None,
            serial: None,
            stored: None,
        };
        let mut new = Window::new(Target::MadeUp(20_000), found);
        new.continue_from(&old);
        assert_eq!(new.view.location, users);
        assert_eq!(new.view.selected, None);
    }
}
