use std::collections::BTreeMap;

use gakode_contracts::Overview;
use gakode_core::ProjectId;
use ratatui::layout::{Constraint, Direction, Layout, Rect};

use crate::view::{View, ViewSpec};

pub(crate) type PaneId = u32;

pub(crate) struct Pane {
    pub view: Box<dyn View>,
    /// What `view` replaced in this pane.
    pub previous: Option<ViewSpec>,
}

enum Node {
    Leaf(PaneId),
    Split {
        dir: Direction,
        ratio: u16,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusDir {
    Left,
    Right,
    Up,
    Down,
}

pub(crate) struct Windows {
    panes: BTreeMap<PaneId, Pane>,
    root: Node,
    focused: PaneId,
    maximized: bool,
    next_id: PaneId,
}

const RESIZE_STEP: u16 = 5;
const MIN_RATIO: u16 = 10;
const MAX_RATIO: u16 = 90;

impl Windows {
    pub fn new(view: Box<dyn View>) -> Self {
        let id = 1;
        let mut panes = BTreeMap::new();
        panes.insert(
            id,
            Pane {
                view,
                previous: None,
            },
        );
        Windows {
            panes,
            root: Node::Leaf(id),
            focused: id,
            maximized: false,
            next_id: id + 1,
        }
    }

    pub fn focused_id(&self) -> PaneId {
        self.focused
    }

    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.panes.get(&id)
    }

    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.panes.get_mut(&id)
    }

    pub fn focused_pane_mut(&mut self) -> &mut Pane {
        self.panes
            .get_mut(&self.focused)
            .expect("focused pane exists")
    }

    pub fn panes(&self) -> impl Iterator<Item = (PaneId, &Pane)> {
        self.panes.iter().map(|(id, p)| (*id, p))
    }

    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    pub fn is_maximized(&self) -> bool {
        self.maximized
    }

    pub fn set_focus(&mut self, id: PaneId) {
        if self.panes.contains_key(&id) {
            self.focused = id;
        }
    }

    /// Opens `view` in a new pane, placed relative to the focused one.
    pub fn open_split(&mut self, dir: Direction, view: Box<dyn View>) -> PaneId {
        let new_id = self.next_id;
        self.next_id += 1;
        self.panes.insert(
            new_id,
            Pane {
                view,
                previous: None,
            },
        );
        let root = std::mem::replace(&mut self.root, Node::Leaf(0));
        self.root = Self::insert(root, self.focused, dir, new_id);
        self.focused = new_id;
        self.maximized = false;
        new_id
    }

    fn insert(node: Node, target: PaneId, dir: Direction, new_id: PaneId) -> Node {
        match node {
            Node::Leaf(id) if id == target => Node::Split {
                dir,
                ratio: 50,
                first: Box::new(Node::Leaf(id)),
                second: Box::new(Node::Leaf(new_id)),
            },
            Node::Leaf(id) => Node::Leaf(id),
            Node::Split {
                dir: d,
                ratio,
                first,
                second,
            } => Node::Split {
                dir: d,
                ratio,
                first: Box::new(Self::insert(*first, target, dir, new_id)),
                second: Box::new(Self::insert(*second, target, dir, new_id)),
            },
        }
    }

    /// Closes the focused pane and returns its view (for `close(cx)`). `None` when it is
    /// the last remaining pane, which is never closed.
    pub fn close_focused(&mut self) -> Option<Box<dyn View>> {
        if self.panes.len() <= 1 {
            return None;
        }
        let closing = self.focused;
        let root = std::mem::replace(&mut self.root, Node::Leaf(0));
        let (new_root, removed) = Self::remove(root, closing);
        self.root = new_root.expect("root remains after removing a non-last pane");
        let pane = self.panes.remove(&closing);
        debug_assert!(removed);
        self.focused = Self::first_leaf(&self.root);
        self.maximized = false;
        pane.map(|p| p.view)
    }

    fn remove(node: Node, target: PaneId) -> (Option<Node>, bool) {
        match node {
            Node::Leaf(id) => {
                if id == target {
                    (None, true)
                } else {
                    (Some(Node::Leaf(id)), false)
                }
            }
            Node::Split {
                dir,
                ratio,
                first,
                second,
            } => {
                let (new_first, found) = Self::remove(*first, target);
                if found {
                    let resulting = match new_first {
                        None => *second,
                        Some(reduced) => Node::Split {
                            dir,
                            ratio,
                            first: Box::new(reduced),
                            second,
                        },
                    };
                    return (Some(resulting), true);
                }
                let first_unchanged = new_first.expect("unaffected branch stays");
                let (new_second, found) = Self::remove(*second, target);
                if found {
                    let resulting = match new_second {
                        None => first_unchanged,
                        Some(reduced) => Node::Split {
                            dir,
                            ratio,
                            first: Box::new(first_unchanged),
                            second: Box::new(reduced),
                        },
                    };
                    return (Some(resulting), true);
                }
                (
                    Some(Node::Split {
                        dir,
                        ratio,
                        first: Box::new(first_unchanged),
                        second: Box::new(new_second.expect("unaffected branch stays")),
                    }),
                    false,
                )
            }
        }
    }

    /// Closes every pane except the focused one and returns their views (for `close(cx)`).
    pub fn only(&mut self) -> Vec<Box<dyn View>> {
        if self.panes.len() <= 1 {
            return Vec::new();
        }
        let keep = self.focused;
        let other_ids: Vec<PaneId> = self
            .panes
            .keys()
            .copied()
            .filter(|id| *id != keep)
            .collect();
        let mut removed = Vec::new();
        for id in other_ids {
            if let Some(pane) = self.panes.remove(&id) {
                removed.push(pane.view);
            }
        }
        self.root = Node::Leaf(keep);
        self.maximized = false;
        removed
    }

    fn first_leaf(node: &Node) -> PaneId {
        match node {
            Node::Leaf(id) => *id,
            Node::Split { first, .. } => Self::first_leaf(first),
        }
    }

    pub fn toggle_maximize(&mut self) {
        self.maximized = !self.maximized;
    }

    fn locate_parent_mut(node: &mut Node, target: PaneId) -> Option<&mut Node> {
        let is_direct_parent = match &*node {
            Node::Leaf(_) => false,
            Node::Split { first, second, .. } => {
                matches!(**first, Node::Leaf(id) if id == target)
                    || matches!(**second, Node::Leaf(id) if id == target)
            }
        };
        if is_direct_parent {
            return Some(node);
        }
        match node {
            Node::Leaf(_) => None,
            Node::Split { first, second, .. } => {
                if let Some(found) = Self::locate_parent_mut(first, target) {
                    return Some(found);
                }
                Self::locate_parent_mut(second, target)
            }
        }
    }

    pub fn rotate(&mut self) {
        let focused = self.focused;
        if let Some(Node::Split { first, second, .. }) =
            Self::locate_parent_mut(&mut self.root, focused)
        {
            std::mem::swap(first, second);
        }
    }

    pub fn transpose(&mut self) {
        let focused = self.focused;
        if let Some(Node::Split { dir, .. }) = Self::locate_parent_mut(&mut self.root, focused) {
            *dir = flip_direction(*dir);
        }
    }

    pub fn flip(&mut self, axis: Direction) {
        let focused = self.focused;
        if let Some(Node::Split {
            dir, first, second, ..
        }) = Self::locate_parent_mut(&mut self.root, focused)
            && *dir == axis
        {
            std::mem::swap(first, second);
        }
    }

    pub fn resize(&mut self, axis: Direction, grow: bool) {
        let focused = self.focused;
        if let Some(Node::Split {
            dir, ratio, first, ..
        }) = Self::locate_parent_mut(&mut self.root, focused)
        {
            if *dir != axis {
                return;
            }
            let is_first = matches!(**first, Node::Leaf(id) if id == focused);
            let delta = if grow == is_first {
                RESIZE_STEP as i32
            } else {
                -(RESIZE_STEP as i32)
            };
            let next = (*ratio as i32 + delta).clamp(MIN_RATIO as i32, MAX_RATIO as i32);
            *ratio = next as u16;
        }
    }

    pub fn focus_next(&mut self) {
        let ids: Vec<PaneId> = self.panes.keys().copied().collect();
        if ids.len() <= 1 {
            return;
        }
        let pos = ids.iter().position(|id| *id == self.focused).unwrap_or(0);
        self.focused = ids[(pos + 1) % ids.len()];
        self.maximized = false;
    }

    /// Moves focus along `dir` when the focused pane's nearest split runs on the matching
    /// axis; otherwise falls back to cycling to the next pane.
    pub fn focus_move(&mut self, dir: FocusDir) {
        let axis = match dir {
            FocusDir::Left | FocusDir::Right => Direction::Horizontal,
            FocusDir::Up | FocusDir::Down => Direction::Vertical,
        };
        let focused = self.focused;
        let target = if let Some(Node::Split {
            dir: split_dir,
            first,
            second,
            ..
        }) = Self::locate_parent_mut(&mut self.root, focused)
        {
            if *split_dir == axis {
                let first_is_focused = matches!(**first, Node::Leaf(id) if id == focused);
                let forward = matches!(dir, FocusDir::Right | FocusDir::Down);
                if first_is_focused == forward {
                    Some(Self::first_leaf(second))
                } else {
                    Some(Self::first_leaf(first))
                }
            } else {
                None
            }
        } else {
            None
        };
        match target {
            Some(id) => {
                self.focused = id;
                self.maximized = false;
            }
            None => self.focus_next(),
        }
    }

    /// Closes every other pane belonging to `project` and returns their views (for
    /// `close(cx)`).
    pub fn close_others_in_project(
        &mut self,
        overview: &Overview,
        project: &ProjectId,
    ) -> Vec<Box<dyn View>> {
        if self.panes.len() <= 1 {
            return Vec::new();
        }
        let keep = self.focused;
        let to_close: Vec<PaneId> = self
            .panes
            .iter()
            .filter(|(id, pane)| {
                **id != keep && pane_project(&pane.view.spec(), overview).as_ref() == Some(project)
            })
            .map(|(id, _)| *id)
            .collect();
        let mut removed = Vec::new();
        for id in to_close {
            let root = std::mem::replace(&mut self.root, Node::Leaf(0));
            let (new_root, found) = Self::remove(root, id);
            if let Some(new_root) = new_root {
                self.root = new_root;
            } else {
                self.root = Node::Leaf(keep);
            }
            if found && let Some(pane) = self.panes.remove(&id) {
                removed.push(pane.view);
            }
        }
        self.maximized = false;
        removed
    }

    pub fn layout_rects(&self, area: Rect) -> Vec<(PaneId, Rect)> {
        if self.maximized {
            return vec![(self.focused, area)];
        }
        let mut out = Vec::new();
        Self::collect_rects(&self.root, area, &mut out);
        out
    }

    fn collect_rects(node: &Node, area: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match node {
            Node::Leaf(id) => out.push((*id, area)),
            Node::Split {
                dir,
                ratio,
                first,
                second,
            } => {
                let chunks = Layout::default()
                    .direction(*dir)
                    .constraints([
                        Constraint::Percentage(*ratio),
                        Constraint::Percentage(100 - *ratio),
                    ])
                    .split(area);
                Self::collect_rects(first, chunks[0], out);
                Self::collect_rects(second, chunks[1], out);
            }
        }
    }
}

fn flip_direction(dir: Direction) -> Direction {
    match dir {
        Direction::Horizontal => Direction::Vertical,
        Direction::Vertical => Direction::Horizontal,
    }
}

/// False for a chat or terminal that has since been deleted or closed.
pub(crate) fn still_exists(spec: &ViewSpec, overview: &Overview) -> bool {
    let id = |key: &str| spec.arg.get(key).and_then(|v| v.as_str());
    match spec.kind.as_str() {
        "chat" => overview
            .chats
            .iter()
            .any(|c| Some(c.id.as_str()) == id("chat")),
        "term" => overview
            .terminals
            .iter()
            .any(|t| Some(t.id.as_str()) == id("term")),
        _ => true,
    }
}

pub(crate) fn pane_project(spec: &ViewSpec, overview: &Overview) -> Option<ProjectId> {
    match spec.kind.as_str() {
        "chat" => {
            let chat = spec.arg.get("chat").and_then(|v| v.as_str())?;
            overview
                .chats
                .iter()
                .find(|c| c.id.as_str() == chat)
                .map(|c| c.project.clone())
        }
        "term" => {
            let term = spec.arg.get("term").and_then(|v| v.as_str())?;
            overview
                .terminals
                .iter()
                .find(|t| t.id.as_str() == term)
                .and_then(|t| t.project.clone())
        }
        _ => spec
            .arg
            .get("project")
            .and_then(|v| v.as_str())
            .map(ProjectId::from),
    }
}
