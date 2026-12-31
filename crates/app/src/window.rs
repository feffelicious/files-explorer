//! The result of one scan and how the user looks at it.

use crate::cleanup::Cleanup;
use crate::disk::{self, Disk, News};
use crate::follow::{Follow, Fresh, State};
use crate::pace::Pace;
use crate::past::{Origin, Past};
use crate::scan::{Found, How, Target};
use crate::search::Search;
use crate::stored::{About, Store};
use crate::treemap::BRANCHES;
use crate::views::{Lists, Pane};
use crate::words::here;
use crate::{layout, summary, theme, tree, treemap};
use eframe::egui::{self, Color32, Modifiers, RichText, Stroke, Ui};
use fx_index::{Live, NONE};
use fx_volume::journal::Position;
use std::collections::{BTreeSet, HashMap, HashSet};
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
/// And only if it stays that way for so long.
const SURE: Duration = Duration::from_secs(10);
/// For how long to wait until something in the Recycle Bin is gone from its place.
const LEAVING: Duration = Duration::from_secs(30);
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
    /// The last one selected, which is what everything about a single file means.
    selected: Option<u32>,
    /// Selected as well.
    also: BTreeSet<u32>,
    /// Where a range of selected rows begins.
    anchor: Option<u32>,
    /// Where the keyboard is, if that is not what is selected.
    at: Option<u32>,
    /// Counts the changes of what is selected.
    changes: u32,
    pub color_by: ColorBy,
    pub highlight: Option<usize>,
    /// The folders that have a colour of their own, when colouring by folder.
    pub branches: [u32; BRANCHES],
}

impl View {
    pub fn new(location: u32) -> Self {
        let branches = [NONE; BRANCHES];
        Self {
            location,
            selected: None,
            also: BTreeSet::new(),
            anchor: None,
            at: None,
            changes: 0,
            color_by: ColorBy::Type,
            highlight: None,
            branches,
        }
    }

    pub fn selected(&self) -> Option<u32> {
        self.selected
    }

    /// Where the keyboard is.
    pub fn at(&self) -> Option<u32> {
        self.at.or(self.selected)
    }

    pub fn is_selected(&self, node: u32) -> bool {
        self.selected == Some(node) || self.also.contains(&node)
    }

    /// Everything that is selected, the last one first.
    pub fn chosen(&self) -> impl Iterator<Item = u32> {
        self.selected.into_iter().chain(self.also.iter().copied())
    }

    /// How many are selected.
    pub fn count(&self) -> usize {
        self.also.len() + usize::from(self.selected.is_some())
    }

    /// Not the same as before if something else is selected.
    pub fn changes(&self) -> u32 {
        self.changes
    }

    pub fn select(&mut self, node: Option<u32>) {
        self.select_all(node, BTreeSet::new());
        self.anchor = node;
    }

    fn select_all(&mut self, last: Option<u32>, mut also: BTreeSet<u32>) {
        last.map(|n| also.remove(&n));
        self.at = None;
        if self.selected != last || self.also != also {
            self.changes += 1;
            (self.selected, self.also) = (last, also);
        }
    }

    fn toggle(&mut self, node: u32) {
        let mut also = std::mem::take(&mut self.also);
        let mut last = self.selected;
        if last == Some(node) {
            last = also.pop_last();
        } else if !also.remove(&node) {
            also.extend(last.replace(node));
        }
        self.changes += 1;
        (self.selected, self.also, self.anchor, self.at) = (last, also, Some(node), Some(node));
    }

    /// What a click on one of the rows of a list asks for.
    pub fn pick(&self, rows: impl Iterator<Item = u32>, node: u32, held: Modifiers) -> Action {
        if held.command { Action::Toggle(node) } else { self.step(rows, node, held, None) }
    }

    /// What the Space key asks for.
    pub fn press(&self, node: u32, held: Modifiers) -> Action {
        if held.command { Action::Toggle(node) } else { Action::Select(node) }
    }

    /// What a step to one of the rows of a list asks for, after another step
    /// that was not done yet.
    pub fn step(
        &self,
        rows: impl Iterator<Item = u32>,
        node: u32,
        held: Modifiers,
        before: Option<&Action>,
    ) -> Action {
        let anchor = match before {
            Some(Action::Select(n) | Action::Range(_, n, _)) => Some(*n),
            _ => self.anchor,
        };
        if held.command && !held.shift {
            // The next one may be further away.
            return Action::Point(node);
        }
        let Some(anchor) = anchor.filter(|_| held.shift) else { return Action::Select(node) };
        let mut ends = if anchor == node { 1 } else { 2 };
        let mut range = Vec::new();
        for n in rows {
            let is_end = n == anchor || n == node;
            if is_end || !range.is_empty() {
                range.push(n);
            }
            ends -= usize::from(is_end);
            if ends == 0 {
                return Action::Range(range, anchor, node);
            }
        }
        // The other end is not in this list.
        Action::Select(node)
    }
}

/// Those that are not inside another one of them.
pub fn tops(disk: &Disk, nodes: impl Iterator<Item = u32>) -> Vec<u32> {
    let all: HashSet<u32> = nodes.collect();
    let up = |&n: &u32| Some(disk.tree.parent[n as usize]).filter(|&f| f != NONE);
    let is_top = |n: &u32| !std::iter::successors(up(n), up).any(|f| all.contains(&f));
    all.iter().copied().filter(is_top).collect()
}

#[derive(Clone)]
pub enum Action {
    Select(u32),
    /// Go there with the keyboard, but leave selected what is.
    Point(u32),
    /// Select it too, or not any more.
    Toggle(u32),
    /// Select all of these. The last one clicked is the second value.
    Range(Vec<u32>, u32, u32),
    /// Show what can be done with it.
    Menu(u32),
    Go(u32),
    Out,
    /// Select nothing.
    Clear,
    /// Show this in the middle.
    Show(Pane),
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
    /// The same without the news, for what the user moves to the Recycle Bin.
    own: Option<Live>,
    /// Moved to the Recycle Bin, but still to be marked.
    moved: Vec<u32>,
    /// The same by path, until it shows that they are gone, and since when.
    leaving: Vec<(Vec<u16>, Instant)>,
    /// When this last looked whether they are still in the Trash.
    #[cfg(target_os = "macos")]
    looked: Option<Instant>,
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
    /// Whether what was kept from an earlier time still has to prove right.
    unsure: bool,
    /// Since when it does not seem to be.
    apart: Option<Instant>,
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
    pub past: Past,
    pub cleanup: Cleanup,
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
            own: None,
            moved: Vec::new(),
            leaving: Vec::new(),
            #[cfg(target_os = "macos")]
            looked: None,
            again: None,
            as_of: stored.as_ref().map_or_else(SystemTime::now, |s| s.as_of),
            scanned: stored.as_ref().map_or_else(SystemTime::now, |s| s.scanned),
            kept: stored.as_ref().map(|s| s.position),
            unsure: stored.is_some(),
            apart: None,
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
            past: Past::default(),
            cleanup: Cleanup::default(),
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
        self.past.continue_from(&old.past);
        let location = old.disk.ancestors(old.view.location);
        let wanted = old.tree.expanded().chain(old.view.chosen()).chain(location.iter().copied());
        let same = find_again(&old.disk, &self.disk, wanted);
        let here = location.iter().rev().find_map(|n| same.get(n).copied());
        self.view.location = here.filter(|&n| self.disk.is_folder(n)).unwrap_or(self.disk.tree.root);
        let mut chosen = old.view.chosen().filter_map(|n| same.get(&n).copied());
        let last = chosen.next();
        self.view.select(last);
        self.view.select_all(last, chosen.collect());
        self.view.color_by = old.view.color_by;
        self.view.highlight = old.view.highlight;
        let open = old.tree.expanded().filter_map(|n| same.get(&n).copied());
        self.tree.continue_from(&old.tree, &self.disk, open, self.view.selected);
    }

    /// Marks what is gone according to `old`, an earlier look at the same
    /// drive, and what has gone since. For a drive that is read again without
    /// the user having asked for it.
    pub fn carry_over(&mut self, old: &Self) {
        if (&self.how, self.serial) != (&old.how, old.serial) {
            return;
        }
        let (Some(follow), Some(then)) = (&mut self.follow, &old.follow) else { return };
        if !follow.lasting || !then.lasting {
            // Nobody can tell what is still the same file.
            return;
        }
        let (whole, shown) = (&mut self.whole, &mut self.disk);
        if let Some(news) = disk::carry_over(whole, shown, &mut follow.live, &old.whole, &then.live) {
            self.tell(&news);
        }
    }

    /// How much would be free without these files and folders, and how many of
    /// their files stay, as they have another name elsewhere.
    pub fn freed(&mut self, nodes: &[u32]) -> (u64, u32) {
        let whole = &self.whole.tree;
        let own = &mut self.own;
        let live = match &self.follow {
            Some(follow) => &follow.live,
            None => own.get_or_insert_with(|| Live::new(whole)),
        };
        live.freed(whole, nodes)
    }

    /// These are in the Recycle Bin now. If the drive is followed, that shows
    /// up by itself, or at least that they are not in their place any more.
    pub fn recycled(&mut self, items: Vec<(u32, Vec<u16>)>) {
        let made_up = self.how == How::MadeUp;
        if made_up || !matches!(self.state(), Some(State::Live | State::CatchingUp)) {
            self.moved = items.into_iter().map(|(node, _)| node).collect();
        } else if self.follow.as_ref().is_some_and(|f| f.remote.is_some()) {
            let now = Instant::now();
            self.leaving.extend(items.into_iter().map(|(_, path)| (path, now)));
        }
    }

    /// Finds what has left for the Recycle Bin among what is gone.
    fn see_off(&mut self) {
        if self.leaving.is_empty() || !self.moved.is_empty() {
            return;
        }
        let whole = &self.whole;
        self.leaving.retain(|(path, since)| {
            let Some(mark) = whole.gone_at(path) else { return since.elapsed() < LEAVING };
            if whole.was(mark).is_some_and(|w| !w.recycled) {
                self.moved.push(mark);
            }
            false
        });
    }

    /// Finds what the user has moved to the Trash and somebody has deleted from
    /// there. The app may not be allowed to look into it, so nobody else tells.
    #[cfg(target_os = "macos")]
    fn see_emptied(&mut self, ctx: &egui::Context) {
        const EVERY: Duration = Duration::from_secs(2);
        if self.moved_unseen() == 0 {
            return;
        }
        ctx.request_repaint_after(EVERY);
        if self.looked.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        self.looked = Some(Instant::now());
        let whole = &self.whole;
        let live = match &mut self.follow {
            Some(follow) => Some(&mut follow.live),
            None => self.own.as_mut(),
        };
        let Some(live) = live else { return };
        let is_gone = |&n: &u32| whole.wide_path(n).is_some_and(|path| fx_shell::has_left_trash(&path));
        let places: Vec<u32> = live.marks_alone().filter(is_gone).collect();
        if !places.is_empty()
            && let Some(news) = disk::emptied(&mut self.whole, &mut self.disk, live, &places)
        {
            self.tell(&news);
        }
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

    /// The time to go by, as a FILETIME.
    pub fn now(&self) -> u64 {
        if self.how == How::MadeUp { crate::synthetic::NOW } else { fx_volume::now() }
    }

    /// Where to find how it was at earlier times.
    pub fn origin(&self) -> Origin {
        match (&self.how, self.serial, self.whole.capacity) {
            (How::MadeUp, ..) => Origin::MadeUp,
            (How::WholeDrive, Some(serial), Some((capacity, _))) => Origin::Drive(serial, capacity),
            _ => Origin::Nowhere,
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
        if self.again.is_none() {
            self.again = self.why_again(Instant::now());
            return self.again.is_some();
        }
        false
    }

    fn why_again(&mut self, now: Instant) -> Option<&'static str> {
        let state = &self.follow.as_ref()?.state;
        if *state == State::Behind {
            return Some(here!(
                "as more has changed than Windows kept track of",
                "as more has changed than macOS kept track of"
            ));
        }
        // Something can only have been missed while nobody was looking.
        let stored = self.stored.as_ref().filter(|_| self.unsure && *state == State::Live)?;
        if self.unaccounted().map_or(0, |n| n.abs_diff(stored.unaccounted)) > stored.capacity / APART {
            // While much is written or deleted, the two numbers are not from the same moment.
            let since = *self.apart.get_or_insert(now);
            return (now - since > SURE).then_some("as something has changed that Windows does not know of");
        }
        self.unsure = false;
        let old = stored.scanned.elapsed().is_ok_and(|t| t > TRUSTED);
        old.then_some("to be sure, as the last time was over a week ago")
    }

    /// Keeps what there is for the next time, if enough has changed since the last time.
    fn keep(&mut self) {
        let Some(follow) = self.follow.as_ref().filter(|f| f.state == State::Live) else { return };
        let (Some(serial), Some(position)) = (self.serial, follow.position) else { return };
        let recent =
            |k: Position| k.journal == position.journal && position.next.saturating_sub(k.next) < KEEP_EVERY;
        if self.kept.is_some_and(recent) || self.again.is_some() || self.unsure {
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
                store.save(&about, &tree)?;
                return store.remember_today(&about, &tree);
            }
            let there = tree.without_gone();
            drop(tree);
            store.save(&about, &there)?;
            store.remember_today(&about, &there)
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
        if self.mark_moved() {
            self.apply(ctx);
            self.see_off();
            #[cfg(target_os = "macos")]
            self.see_emptied(ctx);
            if !self.moved.is_empty() {
                ctx.request_repaint();
            }
        } else {
            // Something in the background still uses the old state.
            ctx.request_repaint_after(Duration::from_millis(5));
        }
        if self.unsure && self.apart.is_some() {
            ctx.request_repaint_after(SURE / 4);
        }
        if self.outdated && self.disk.is_filtered() && self.pace.is_due(ctx) {
            self.outdated = false;
            self.search.again(&self.whole, ctx);
        }
    }

    /// Marks what the user has moved to the Recycle Bin. Tells whether that is done.
    fn mark_moved(&mut self) -> bool {
        if self.moved.is_empty() {
            return true;
        }
        let whole = &self.whole.tree;
        let live = match &mut self.follow {
            Some(follow) => &mut follow.live,
            None => self.own.get_or_insert_with(|| Live::new(whole)),
        };
        let ways = Ways::new(&self.disk, &self.view);
        let Some(news) = disk::recycle(&mut self.whole, &mut self.disk, live, &self.moved) else {
            return false;
        };
        self.moved.clear();
        self.outdated = true;
        self.keep_place(&news, &ways);
        self.tell(&news);
        true
    }

    /// Applies what has changed on the drive, as much as there is time for in one frame.
    fn apply(&mut self, ctx: &egui::Context) {
        let Some(mut follow) = self.follow.take() else { return };
        let start = Instant::now();
        let mut any = false;
        while start.elapsed() < AT_ONCE {
            let Some(fresh) = follow.next() else { break };
            let ways = Ways::new(&self.disk, &self.view);
            let (whole, shown) = (&mut self.whole, &mut self.disk);
            let mut asks = Vec::new();
            let news = match &fresh {
                Fresh::Seen(seen) => {
                    any |= !seen.folders.is_empty();
                    let result = disk::look(whole, shown, &mut follow.live, seen);
                    result.map(|(news, new)| {
                        asks = new;
                        news
                    })
                }
                Fresh::Capacity(capacity) => disk::fill(whole, shown, *capacity),
                Fresh::Changes(changes) if changes.records.is_empty() => Some(News::default()),
                Fresh::Changes(changes) => {
                    any = true;
                    disk::apply(whole, shown, &mut follow.live, changes)
                }
            };
            let Some(news) = news else {
                // Something in the background still uses the old state.
                follow.put_back(fresh);
                ctx.request_repaint_after(Duration::from_millis(5));
                break;
            };
            if let Fresh::Changes(changes) = &fresh {
                follow.position = Some(changes.position);
            }
            let is_last = fresh.is_last() && asks.is_empty();
            follow.ask(asks);
            if is_last {
                follow.state = State::Live;
                // From here on, what is deleted stays visible.
                follow.live.keep_gone();
                self.as_of = SystemTime::now();
            }
            self.outdated |= any;
            self.keep_place(&news, &ways);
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
        self.past.update(news);
        self.cleanup.update(news, self.whole.tree.root);
    }

    /// Leaves a folder that is gone, and nothing selected that is, but rather
    /// what marks its place.
    fn keep_place(&mut self, news: &News, ways: &Ways) {
        let there = |n: &u32| {
            let there = !news.gone.contains(n) && self.disk.is_there(*n);
            // In the Recycle Bin is not there.
            there
                && (news.replaced.is_empty()
                    || !self.disk.ancestors(*n).iter().any(|a| news.replaced.contains_key(a)))
        };
        let mark = |way: &Vec<u32>| match way.last() {
            Some(n) if there(n) => Some(*n),
            _ => way.iter().rev().find_map(|n| news.replaced.get(n).copied()),
        };
        let mut chosen = ways.chosen.iter().filter_map(mark);
        let last = chosen.next();
        let also = chosen.collect();
        if !there(&self.view.location) {
            let last = ways.location.iter().rev().copied().find(|n| there(n) && self.disk.is_folder(*n));
            self.view.location = last.unwrap_or(self.disk.tree.root);
        }
        self.view.select_all(last, also);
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
            Action::Select(node) => self.view.select(Some(node)),
            Action::Clear => self.view.select(None),
            Action::Show(pane) => self.pane = pane,
            Action::Point(node) => self.view.at = Some(node),
            Action::Toggle(node) => self.view.toggle(node),
            Action::Range(nodes, first, last) => {
                self.view.select_all(Some(last), nodes.into_iter().collect());
                self.view.anchor = Some(first);
            }
            Action::Menu(node) if self.view.is_selected(node) => {
                // What is about a single file is about this one.
                let all = self.view.chosen().collect();
                self.view.select_all(Some(node), all);
            }
            Action::Menu(node) => self.view.select(Some(node)),
            Action::Go(node) if self.disk.is_folder(node) => {
                if node != self.view.location {
                    self.view.location = node;
                    if self.view.color_by == ColorBy::Folder {
                        self.view.highlight = None;
                    }
                    self.view.select((node != self.disk.tree.root).then_some(node));
                    self.tree.expand(&self.disk, self.disk.ancestors(node));
                }
            }
            Action::Go(_) => {}
            Action::Out => {
                if let Some(node) = outwards(&self.disk, self.view.location) {
                    let from = self.view.location;
                    self.act(Action::Go(node));
                    self.view.select(Some(from));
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
            let button = egui::Button::new(text).frame_when_inactive(false);
            if i == last {
                // It is there already.
                let plain = button.stroke(Stroke::NONE).fill(Color32::TRANSPARENT);
                ui.add(plain.sense(egui::Sense::hover()));
            } else if ui.add(button).clicked() {
                go = Some(node);
            }
        }
        if let Some(node) = go {
            self.act(Action::Go(node));
        }
    }

    /// What the user has moved to the Recycle Bin since the scan, if that does
    /// not show up there by itself.
    fn moved_unseen(&self) -> u64 {
        // On a Mac, the app may not be allowed to look into the Trash. If it is, it
        // finds the files again by their numbers, and does not count them here.
        if !cfg!(target_os = "macos") && matches!(self.state(), Some(State::Live | State::CatchingUp)) {
            return 0;
        }
        let live = self.follow.as_ref().map(|f| &f.live).or(self.own.as_ref());
        live.map_or(0, |live| live.only_marked(&self.whole.tree))
    }

    /// How much the Recycle Bin takes up, if it is among what was read.
    pub fn in_bin(&self) -> Option<u64> {
        let bin = self.whole.recycle_bin()?;
        Some(self.whole.bytes(bin) + self.moved_unseen())
    }

    /// Bytes in use on the drive that belong to nothing in the tree. Negative
    /// if the tree adds up to more, which only an estimate can.
    pub fn unaccounted(&self) -> Option<i64> {
        let (_, used) = self.disk.capacity?;
        let known = self.whole.bytes(self.whole.tree.root) + self.moved_unseen();
        Some(used as i64 - known as i64)
    }
}

/// The ways to what the user looks at, from before a change.
struct Ways {
    location: Vec<u32>,
    chosen: Vec<Vec<u32>>,
}

impl Ways {
    fn new(disk: &Disk, view: &View) -> Self {
        Self {
            location: disk.ancestors(view.location),
            chosen: view.chosen().map(|n| disk.ancestors(n)).collect(),
        }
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
pub fn made_up(files: u32) -> Window {
    let disk = crate::synthetic::disk(files);
    let how = How::FolderByFolder(crate::scan::Why::NoOtherWay);
    Window::new(
        Target::MadeUp(files),
        Found { disk, how, took: Duration::ZERO, complete: true, follow: None, serial: None, stored: None },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_scan_keeps_the_place() {
        let mut old = made_up(20_000);
        let place = old.find(&["Users", "Anna", "AppData", "Local", "Packages"].map(String::from)).unwrap();
        old.act(Action::Go(place));
        old.view.color_by = ColorBy::Age;
        old.pane = Pane::Types;
        old.search.take_over("ext:dll", &old.whole);
        // The bulk differs in number, the folders are the same.
        let mut new = made_up(30_000);
        new.continue_from(&old);
        assert_eq!(new.disk.path(new.view.location), old.disk.path(place));
        assert_eq!(new.view.selected(), Some(new.view.location));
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
            let mut w = made_up(2_000);
            let bytes = w.whole.bytes(w.whole.tree.root);
            disk::fill(&mut w.whole, &mut w.disk, (CAPACITY, bytes + 5_000_000)).unwrap();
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
            w.unsure = true;
            let start = Instant::now();
            let why = w.why_again(start).or_else(|| w.why_again(start + 2 * SURE));
            // Once it has proved right, whatever happens can be seen.
            if why.is_none() && !w.unsure {
                disk::fill(&mut w.whole, &mut w.disk, (CAPACITY, CAPACITY / 2)).unwrap();
                assert_eq!(w.why_again(start + 4 * SURE), None);
                assert_eq!(w.why_again(start + 9 * SURE), None);
            }
            why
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
    fn a_large_deletion_needs_no_new_scan() {
        let mut w = made_up(2_000);
        let bytes = w.whole.bytes(w.whole.tree.root);
        let fill = |w: &mut Window, used| {
            disk::fill(&mut w.whole, &mut w.disk, (bytes * 2, used)).unwrap();
        };
        fill(&mut w, bytes);
        w.follow = Some(Follow::failed(&w.disk, &std::io::ErrorKind::Other.into()));
        w.follow.as_mut().unwrap().state = State::Live;
        w.stored = Some(About {
            serial: 1,
            capacity: bytes * 2,
            position: Position::default(),
            as_of: SystemTime::now(),
            scanned: SystemTime::now(),
            unaccounted: 0,
            by_kind: Default::default(),
        });
        w.unsure = true;
        // It goes on while the drive is opened, and the news of it is late.
        let start = Instant::now();
        fill(&mut w, bytes / 2);
        for second in 0..8 {
            assert_eq!(w.why_again(start + Duration::from_secs(second)), None);
        }
        fill(&mut w, bytes);
        assert!(w.why_again(start + Duration::from_secs(9)).is_none() && !w.unsure);
        fill(&mut w, bytes / 2);
        assert_eq!(w.why_again(start + Duration::from_secs(60)), None);
    }

    #[test]
    fn a_scan_by_itself_keeps_what_is_gone() {
        let look = |serial| {
            let mut w = made_up(20_000);
            w.serial = Some(serial);
            w.follow = Some(Follow::failed(&w.disk, &std::io::ErrorKind::Other.into()));
            w
        };
        let mut old = look(1);
        let anna = old.find(&["Users", "Anna"].map(String::from)).unwrap();
        let place = old.whole.children(anna).find(|&n| old.whole.is_folder(n)).unwrap();
        let (path, bytes) = (old.whole.path(place), old.whole.bytes(place));
        let live = &mut old.follow.as_mut().unwrap().live;
        live.keep_gone();
        let mut inside = vec![place];
        let mut records = Vec::new();
        while let Some(n) = inside.pop() {
            records.push(old.whole.tree.record[n as usize]);
            inside.extend(old.whole.tree.children(n));
        }
        let changes = fx_volume::journal::Changes { records, ..Default::default() };
        let news = disk::apply(&mut old.whole, &mut old.disk, live, &changes).unwrap();
        old.tell(&news);
        let mark = news.replaced[&place];
        old.act(Action::Select(mark));
        old.act(Action::Go(anna));
        old.view.select(Some(mark));

        // In the made-up scan it is there again, so what is gone there is something else.
        let mut new = look(1);
        let changes_there = fx_volume::journal::Changes { ..changes };
        let live = &mut new.follow.as_mut().unwrap().live;
        disk::apply(&mut new.whole, &mut new.disk, live, &changes_there).unwrap();
        assert!(new.whole.tree.gone.is_empty());
        new.carry_over(&old);
        new.continue_from(&old);
        let mark = new.view.selected().unwrap();
        assert_eq!((new.whole.path(mark), new.whole.was(mark).unwrap().allocated), (path, bytes));
        // Not on another drive with the same letter.
        let mut other = look(2);
        other.carry_over(&old);
        assert!(other.whole.tree.gone.is_empty());
    }

    /// All the way from the disk to the window, without administrator rights.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_folder_in_use_shows_up_too() {
        use crate::scan::{Access, Event, Job};
        let base = std::env::temp_dir().join(format!("fx-app-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for folder in ["a", "b"] {
            std::fs::create_dir_all(base.join(folder)).unwrap();
            for file in ["1.txt", "2.txt", "3.txt"] {
                std::fs::write(base.join(folder).join(file), [1; 5000]).unwrap();
            }
        }
        let target = Target::from_path(&base).unwrap();
        let job = Job::start(target.clone(), true, Access::new(0), || {});
        let found = loop {
            match job.event() {
                Some(Event::Done(found)) => break *found,
                Some(Event::Failed(why)) => panic!("{why}"),
                _ => std::thread::sleep(Duration::from_millis(2)),
            }
        };
        let mut w = Window::new(target, found);
        let ctx = egui::Context::default();
        let wait = |w: &mut Window, what: &str, done: &dyn Fn(&Window) -> bool| {
            let start = Instant::now();
            while !done(w) {
                assert!(start.elapsed() < Duration::from_secs(20), "{what} does not come");
                w.update(&ctx);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let at = |w: &Window, folder: &str, name: &str| {
            let folder = w.find(&[folder.to_owned()])?;
            w.whole().tree.children(folder).find(|&n| w.whole().name(n) == name)
        };
        let gone = |w: &Window, folder: &str, name: &str| {
            at(w, folder, name).and_then(|n| w.whole().was(n)).map(|was| (was.allocated > 0, was.recycled))
        };
        wait(&mut w, "the beginning", &|w| w.state() == Some(&State::Live));

        std::fs::write(base.join("a/new.bin"), [1; 70_000]).unwrap();
        wait(&mut w, "a new file", &|w| {
            at(w, "a", "new.bin").is_some_and(|n| w.whole().tree.size[n as usize] == 70_000)
        });
        std::fs::remove_file(base.join("a/1.txt")).unwrap();
        wait(&mut w, "a deleted file", &|w| gone(w, "a", "1.txt") == Some((true, false)));

        // To the Recycle Bin, whether the window hears of it before or after it is told.
        for (name, first) in [("1.txt", true), ("2.txt", false)] {
            let node = at(&w, "b", name).unwrap();
            let items = vec![(node, w.whole().wide_path(node).unwrap())];
            std::fs::remove_file(base.join("b").join(name)).unwrap();
            if first {
                w.recycled(items);
            } else {
                wait(&mut w, "a file that has left", &|w| gone(w, "b", name).is_some());
                w.recycled(items);
            }
            wait(&mut w, "a file in the Recycle Bin", &|w| gone(w, "b", name) == Some((true, true)));
        }
        assert_eq!(w.whole().tree.totals.files, 4);
        // Into the Trash of this Mac, or something with its name.
        #[cfg(target_os = "macos")]
        {
            std::fs::create_dir(base.join(".Trash")).unwrap();
            wait(&mut w, "a Trash", &|w| w.find(&[".Trash".to_owned()]).is_some());
            let node = at(&w, "b", "3.txt").unwrap();
            let items = vec![(node, w.whole().wide_path(node).unwrap())];
            // The two from before are nowhere to be found, so they count on their own.
            let all = (w.whole().bytes(w.whole().tree.root), w.moved_unseen());
            assert!(all.1 > 0);
            std::fs::rename(base.join("b/3.txt"), base.join(".Trash/3.txt")).unwrap();
            w.recycled(items);
            wait(&mut w, "a file in the Trash", &|w| gone(w, "b", "3.txt") == Some((true, true)));
            wait(&mut w, "the same file there", &|w| at(w, ".Trash", "3.txt").is_some());
            // It is neither lost nor counted twice.
            assert_eq!((w.whole().bytes(w.whole().tree.root), w.moved_unseen()), all);
        }
        std::fs::remove_dir_all(&base).unwrap();
        wait(&mut w, "the end", &|w| matches!(w.state(), Some(State::Ended(_))));
    }

    #[test]
    fn a_drive_in_use_shows_up_everywhere() {
        // Lets the drive go on for one step at a time.
        let (step, wait) = std::sync::mpsc::channel::<()>();
        let mut busy = crate::synthetic::Busy::new(20_000);
        let mut w = made_up(20_000);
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
        let mark = w.view.selected().unwrap();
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
        let mut old = made_up(20_000);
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
        assert_eq!(new.view.selected(), None);
    }

    #[test]
    fn several_can_be_selected() {
        let mut w = made_up(20_000);
        let rows: Vec<u32> = w.disk.children(w.disk.tree.root).collect();
        let (shift, ctrl) = (Modifiers::SHIFT, Modifiers::COMMAND);
        let click = |w: &mut Window, row: usize, held| {
            let action = w.view.pick(rows.iter().copied(), rows[row], held);
            w.act(action);
            let mut chosen: Vec<usize> =
                w.view.chosen().map(|n| rows.iter().position(|&r| r == n).unwrap()).collect();
            assert_eq!((chosen[0], chosen.len()), (chosen[0], w.view.count()));
            let last = chosen[0];
            chosen.sort_unstable();
            (last, chosen)
        };
        // Without anything selected there is no range.
        assert_eq!(click(&mut w, 2, shift), (2, vec![2]));
        assert_eq!(click(&mut w, 4, shift), (4, vec![2, 3, 4]));
        assert_eq!(click(&mut w, 1, shift), (1, vec![1, 2]));
        assert_eq!(click(&mut w, 2, shift), (2, vec![2]));
        assert_eq!(click(&mut w, 5, ctrl), (5, vec![2, 5]));
        assert_eq!(click(&mut w, 3, shift), (3, vec![3, 4, 5]));
        assert_eq!(click(&mut w, 4, ctrl), (3, vec![3, 5]));
        w.act(Action::Menu(rows[5]));
        assert_eq!((w.view.selected(), w.view.count()), (Some(rows[5]), 2));
        assert_eq!(click(&mut w, 5, ctrl), (3, vec![3]));
        w.act(Action::Menu(rows[1]));
        assert_eq!(click(&mut w, 1, Modifiers::NONE), (1, vec![1]));
        w.act(Action::Toggle(rows[1]));
        assert_eq!((w.view.selected(), w.view.count()), (None, 0));

        let folder = *rows.iter().find(|&&n| w.disk.is_folder(n)).unwrap();
        let inside = w.disk.children(folder).next().unwrap();
        let mut all = tops(&w.disk, [inside, rows[1], folder].into_iter());
        all.retain(|&n| n != rows[1]);
        assert_eq!(all, if folder == rows[1] { vec![] } else { vec![folder] });
    }
}
