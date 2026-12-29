//! The result of one scan and how the user looks at it.

use crate::disk::Disk;
use crate::scan::{Found, How, Target};
use crate::search::Search;
use crate::views::{Lists, Pane};
use crate::{layout, summary, theme, tree, treemap};
use eframe::egui::{self, RichText, Ui};
use fx_index::NONE;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    pub how: How,
    pub complete: bool,
    pub took: Duration,
    pub finished: Instant,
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
        let Found { disk, how, took, complete } = found;
        let disk = Arc::new(disk);
        let root = disk.tree.root;
        Self {
            view: View { location: root, selected: None, color_by: ColorBy::Type, highlight: None },
            tree: tree::Tree::new(&disk),
            treemap: Default::default(),
            summary: summary::Summary::new(&disk, root),
            finished: Instant::now(),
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
        self.summary = summary::Summary::new(&self.disk, self.view.location);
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

    /// Call once per frame.
    pub fn update(&mut self) {
        if let Some(disk) = self.search.found() {
            self.disk = disk;
        }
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
        Window::new(Target::MadeUp(files), Found { disk, how, took: Duration::ZERO, complete: true })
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
        let found = Found { disk, how: How::MadeUp, took: Duration::ZERO, complete: true };
        let mut new = Window::new(Target::MadeUp(20_000), found);
        new.continue_from(&old);
        assert_eq!(new.view.location, users);
        assert_eq!(new.view.selected, None);
    }
}
