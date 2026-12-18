//! Window layout and the tabs shown by each leaf. The workspace owns the tab entities.

use std::collections::BTreeMap;

use gpui::{
    AnyElement, App, Bounds, Context, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    ScrollHandle, Window, div, point, prelude::*, px, size,
};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::sidebar::{SidebarAction, row};
use super::{DraggedTab, Workspace};
use crate::a11y::A11yExt as _;
use crate::explorer::{Explorer, PaneInfo};
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

pub(crate) type GroupId = u64;
pub(super) const FIRST_GROUP: GroupId = 0;
mod decks;
pub(crate) use decks::Deck;
pub(super) use decks::DeckAction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub(super) const fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    const fn before(self) -> bool {
        matches!(self, Self::Left | Self::Up)
    }

    /// Position of `self` in [`DIRECTIONS`] (`[Right, Down, Left, Up]`).
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Right => 0,
            Self::Down => 1,
            Self::Left => 2,
            Self::Up => 3,
        }
    }
}

impl Direction {
    pub(crate) fn split_label(self) -> std::borrow::Cow<'static, str> {
        t!(match self {
            Self::Left => "groups.split_left",
            Self::Right => "sidebar.split_right",
            Self::Up => "groups.split_up",
            Self::Down => "groups.split_down",
        })
    }

    pub(crate) fn move_label(self) -> std::borrow::Cow<'static, str> {
        t!(match self {
            Self::Left => "groups.move_left",
            Self::Right => "groups.move_right",
            Self::Up => "groups.move_up",
            Self::Down => "groups.move_down",
        })
    }

    pub(crate) fn open_in_pane_label(self) -> std::borrow::Cow<'static, str> {
        t!(match self {
            Self::Left => "groups.open_left",
            Self::Right => "groups.open_right",
            Self::Up => "groups.open_up",
            Self::Down => "groups.open_down",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Layout {
    Group(GroupId),
    Split {
        id: u64,
        horizontal: bool,
        ratio: f32,
        first: Box<Self>,
        second: Box<Self>,
    },
}

impl Default for Layout {
    fn default() -> Self {
        Self::Group(FIRST_GROUP)
    }
}

impl Layout {
    fn leaves(&self, output: &mut Vec<GroupId>) {
        match self {
            Self::Group(group) => output.push(*group),
            Self::Split { first, second, .. } => {
                first.leaves(output);
                second.leaves(output);
            }
        }
    }

    pub(super) fn groups(&self) -> Vec<GroupId> {
        let mut groups = Vec::new();
        self.leaves(&mut groups);
        groups
    }

    pub(super) const fn is_split(&self) -> bool {
        matches!(self, Self::Split { .. })
    }

    pub(super) fn split(&mut self, group: GroupId, new: GroupId, direction: Direction) -> bool {
        match self {
            Self::Group(current) if *current == group => {
                let (first, second) = if direction.before() {
                    (new, group)
                } else {
                    (group, new)
                };
                *self = Self::Split {
                    id: new,
                    horizontal: direction.horizontal(),
                    ratio: 0.5,
                    first: Box::new(Self::Group(first)),
                    second: Box::new(Self::Group(second)),
                };
                true
            }
            Self::Group(_) => false,
            Self::Split { first, second, .. } => {
                first.split(group, new, direction) || second.split(group, new, direction)
            }
        }
    }

    pub(super) fn retain(self, mut keep: impl FnMut(GroupId) -> bool) -> Option<Self> {
        self.retain_groups(&mut keep)
    }

    fn retain_groups(self, keep: &mut impl FnMut(GroupId) -> bool) -> Option<Self> {
        match self {
            Self::Group(group) => keep(group).then_some(Self::Group(group)),
            Self::Split {
                id,
                horizontal,
                ratio,
                first,
                second,
            } => match (first.retain_groups(keep), second.retain_groups(keep)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    id,
                    horizontal,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (first, second) => first.or(second),
            },
        }
    }

    pub(super) fn set_ratio(&mut self, target: u64, next: f32) -> bool {
        match self {
            Self::Group(_) => false,
            Self::Split { id, ratio, .. } if *id == target => {
                *ratio = next.clamp(0.05, 0.95);
                true
            }
            Self::Split { first, second, .. } => {
                first.set_ratio(target, next) || second.set_ratio(target, next)
            }
        }
    }

    /// Swaps the positions of two leaf groups in the layout tree, preserving split ratios.
    pub(super) fn swap(&mut self, a: GroupId, b: GroupId) {
        if a == b {
            return;
        }
        match self {
            Self::Group(id) => {
                if *id == a {
                    *id = b;
                } else if *id == b {
                    *id = a;
                }
            }
            Self::Split { first, second, .. } => {
                first.swap(a, b);
                second.swap(a, b);
            }
        }
    }

    pub(super) fn max_id(&self) -> u64 {
        match self {
            Self::Group(group) => *group,
            Self::Split {
                id, first, second, ..
            } => (*id).max(first.max_id()).max(second.max_id()),
        }
    }

    /// Smallest usable extent for every descendant along the requested axis.
    pub(super) fn min_extent(&self, horizontal: bool) -> Pixels {
        match self {
            Self::Group(_) => crate::theme::scaled_px(if horizontal { 300. } else { 168. }),
            Self::Split {
                horizontal: axis,
                first,
                second,
                ..
            } => {
                let a = first.min_extent(horizontal);
                let b = second.min_extent(horizontal);
                if *axis == horizontal { a + b } else { a.max(b) }
            }
        }
    }

    pub(super) fn partition(
        &self,
        bounds: Bounds<Pixels>,
    ) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let Self::Split {
            horizontal,
            ratio,
            first,
            second,
            ..
        } = self
        else {
            return None;
        };
        let extent = if *horizontal {
            bounds.size.width
        } else {
            bounds.size.height
        };
        let min_a = first.min_extent(*horizontal);
        let min_b = second.min_extent(*horizontal);
        let first_extent = if extent >= min_a + min_b {
            (extent * ratio.clamp(0.05, 0.95)).clamp(min_a, extent - min_b)
        } else {
            extent * (min_a / (min_a + min_b))
        };
        let second_extent = (extent - first_extent).max(px(0.));
        Some(if *horizontal {
            (
                Bounds::new(bounds.origin, size(first_extent, bounds.size.height)),
                Bounds::new(
                    bounds.origin + point(first_extent, px(0.)),
                    size(second_extent, bounds.size.height),
                ),
            )
        } else {
            (
                Bounds::new(bounds.origin, size(bounds.size.width, first_extent)),
                Bounds::new(
                    bounds.origin + point(px(0.), first_extent),
                    size(bounds.size.width, second_extent),
                ),
            )
        })
    }

    pub(super) fn bounds(
        &self,
        area: Bounds<Pixels>,
        output: &mut BTreeMap<GroupId, Bounds<Pixels>>,
    ) {
        match self {
            Self::Group(group) => {
                output.insert(*group, area);
            }
            Self::Split { first, second, .. } => {
                if let Some((a, b)) = self.partition(area) {
                    first.bounds(a, output);
                    second.bounds(b, output);
                }
            }
        }
    }
}

/// Flat tab indices are shared with session restore and the v1 state projection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionGroups {
    pub(crate) layout: Layout,
    pub(crate) groups: Vec<SessionGroup>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) synced: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionGroup {
    pub(crate) id: GroupId,
    pub(crate) tabs: Vec<usize>,
    pub(crate) active: usize,
}

impl crate::settings::Session {
    /// A legacy session can have a different split on every tab. Only the visible layout
    /// becomes groups; other pairs become adjacent tabs in the first group.
    pub(super) fn migrate_groups(&mut self) {
        if self.groups.is_some() || !self.tabs.iter().any(|tab| tab.panes.len() > 1) {
            return;
        }
        let mut layout = Layout::default();
        let mut groups = [
            SessionGroup {
                id: FIRST_GROUP,
                tabs: Vec::new(),
                active: 0,
            },
            SessionGroup {
                id: 1,
                tabs: Vec::new(),
                active: 0,
            },
        ];
        let mut membership = Vec::new();
        let mut active = 0;
        let mut synced = false;
        for (index, tab) in std::mem::take(&mut self.tabs).into_iter().enumerate() {
            let visible_split = index == self.active && tab.panes.len() == 2;
            let selected = tab.active_pane.min(tab.panes.len().saturating_sub(1));
            if visible_split {
                layout.split(FIRST_GROUP, 1, Direction::Right);
                layout.set_ratio(1, tab.ratio.clamp(0.2, 0.8));
                synced = tab.synced;
            }
            for (side, path) in tab.panes.into_iter().enumerate() {
                let group = usize::from(visible_split && side == 1);
                let target = self.tabs.len();
                groups[group].tabs.push(target);
                membership.push((index, target));
                if index == self.active && (side == selected || visible_split) {
                    groups[group].active = target;
                    if side == selected {
                        active = target;
                    }
                }
                self.tabs.push(crate::settings::SessionTab {
                    panes: vec![path],
                    active_pane: 0,
                    ratio: 0.5,
                    pinned: tab.pinned,
                    synced: false,
                    home: side == selected && tab.home,
                    page: if side == selected { tab.page } else { None },
                    name: None,
                    expanded: Vec::new(),
                    other: serde_json::Map::new(),
                });
            }
        }
        if let Some(workspace) = self.workspace.as_mut() {
            workspace.tabs = membership
                .into_iter()
                .filter_map(|(old, new)| workspace.tabs.contains(&old).then_some(new))
                .collect();
        }
        self.active = active;
        if layout.is_split() {
            self.groups = Some(SessionGroups {
                layout,
                groups: groups.into(),
                synced,
            });
        }
    }
}

#[derive(Default)]
pub(super) struct Groups {
    pub(super) decks: Vec<Deck>,
    pub(super) displayed: Option<usize>,
    pub(super) layout: Layout,
    pub(super) active_tabs: BTreeMap<GroupId, u64>,
    pub(super) last_active: Vec<GroupId>,
    pub(super) synced: bool,
    pub(super) compare: Option<super::saved::GroupComparison>,
    pub(super) dragging: Option<u64>,
    scroll: BTreeMap<GroupId, ScrollHandle>,
}

impl Groups {
    pub(super) fn activate(&mut self, group: GroupId, tab: u64) {
        self.active_tabs.insert(group, tab);
        if self.last_active.last() != Some(&group) {
            self.last_active.retain(|&id| id != group);
            self.last_active.push(group);
        }
    }
}

impl Workspace {
    pub(super) fn active_group(&self) -> GroupId {
        self.tabs
            .get(self.active)
            .map_or(FIRST_GROUP, |tab| tab.group)
    }

    pub(super) fn tabs_in_active_group(&self) -> Vec<usize> {
        let group = self.active_group();
        self.tabs
            .iter()
            .enumerate()
            .filter_map(|(index, tab)| (tab.group == group).then_some(index))
            .collect()
    }

    pub(super) fn step_group_tab(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.tabs_in_active_group();
        if let Some(index) = tabs.iter().position(|&tab| tab == self.active) {
            let step = if forward { 1 } else { tabs.len() - 1 };
            self.activate(tabs[(index + step) % tabs.len()], window, cx);
        }
    }

    pub(super) fn group_tab(&self, group: GroupId) -> Option<usize> {
        let active = self.groups.active_tabs.get(&group);
        self.tabs
            .iter()
            .position(|tab| tab.group == group && active == Some(&tab.id))
            .or_else(|| self.tabs.iter().position(|tab| tab.group == group))
    }

    /// Tab removals from menus, session restore and file-system notifications share this cleanup.
    pub(super) fn reconcile_groups(&mut self) {
        self.reconcile_decks();
        let mut groups = self.groups.layout.groups();
        if groups
            .iter()
            .any(|group| !self.tabs.iter().any(|tab| tab.group == *group))
        {
            let layout = std::mem::take(&mut self.groups.layout);
            self.groups.layout = layout
                .retain(|group| self.tabs.iter().any(|tab| tab.group == group))
                .unwrap_or_default();
            groups = self.groups.layout.groups();
        }
        self.groups.active_tabs.retain(|id, _| groups.contains(id));
        self.groups.last_active.retain(|id| groups.contains(id));
        self.groups.scroll.retain(|id, _| groups.contains(id));
        if groups.len() > 1 {
            for &group in &groups {
                self.groups.scroll.entry(group).or_default();
            }
        }
        if groups.len() != 2 {
            self.groups.synced = false;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            self.groups.activate(tab.group, tab.id);
        }
    }

    pub(super) fn groups_snapshot(&self, indices: &[(GroupId, u64)]) -> Option<SessionGroups> {
        if !self.groups.layout.is_split() {
            return None;
        }
        let layout = self
            .groups
            .layout
            .clone()
            .retain(|group| indices.iter().any(|&(id, _)| id == group))?;
        if !layout.is_split() {
            return None;
        }
        let groups = layout
            .groups()
            .into_iter()
            .map(|id| {
                let tabs: Vec<_> = indices
                    .iter()
                    .enumerate()
                    .filter_map(|(index, &(group, _))| (group == id).then_some(index))
                    .collect();
                let active = tabs
                    .iter()
                    .copied()
                    .find(|&index| self.groups.active_tabs.get(&id) == Some(&indices[index].1))
                    .unwrap_or(tabs[0]);
                SessionGroup { id, tabs, active }
            })
            .collect();
        Some(SessionGroups {
            layout,
            groups,
            synced: self.groups.synced,
        })
    }

    pub(super) fn restore_groups(&mut self, saved: Option<&SessionGroups>, tabs: &[Option<u64>]) {
        use std::collections::BTreeSet;

        let Some(saved) = saved else {
            return;
        };
        let groups = saved.layout.groups();
        if groups.iter().copied().collect::<BTreeSet<_>>().len() != groups.len() {
            return;
        }
        let mut assigned = BTreeSet::new();
        self.groups.active_tabs.clear();
        self.groups.synced = saved.synced && groups.len() == 2;
        for group in &saved.groups {
            if !groups.contains(&group.id) {
                continue;
            }
            for &index in &group.tabs {
                if let Some(id) = tabs.get(index).copied().flatten()
                    && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id)
                    && assigned.insert(id)
                {
                    tab.group = group.id;
                    if index == group.active {
                        self.groups.active_tabs.insert(group.id, id);
                    }
                }
            }
        }
        for tab in &mut self.tabs {
            if !assigned.contains(&tab.id) {
                tab.group = groups[0];
            }
        }
        self.restore_legacy_deck(saved, tabs);
    }

    pub(super) fn remove_tab(&mut self, index: usize) {
        let group = self.tabs[index].group;
        let active = self.tabs.get(self.active).map(|tab| tab.id);
        let removed = self.tabs.remove(index);
        self.active = active
            .filter(|&id| id != removed.id)
            .and_then(|id| self.tabs.iter().position(|tab| tab.id == id))
            .or_else(|| {
                self.tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, tab)| tab.group == group)
                    .min_by_key(|(i, _)| i.abs_diff(index))
                    .map(|(i, _)| i)
            })
            .or_else(|| {
                self.groups
                    .last_active
                    .iter()
                    .rev()
                    .find_map(|&group| self.group_tab(group))
            })
            .unwrap_or_else(|| index.min(self.tabs.len().saturating_sub(1)));
        self.reconcile_groups();
    }

    pub(super) fn group_area(&self, window: &Window) -> Bounds<Pixels> {
        let title = crate::theme::h_bar();
        let gap = crate::theme::paper_gap();
        Bounds::new(
            point(crate::theme::sidebar_width(), title),
            size(
                (self.panes_width_hint() - gap).max(px(0.)),
                (window.viewport_size().height - title - gap).max(px(0.)),
            ),
        )
    }

    pub(super) fn split_layout(
        &self,
        group: GroupId,
        direction: Direction,
        window: &Window,
    ) -> Option<(Layout, GroupId)> {
        self.split_layout_in(group, direction, self.group_area(window))
    }

    pub(super) fn split_layout_in(
        &self,
        group: GroupId,
        direction: Direction,
        area: Bounds<Pixels>,
    ) -> Option<(Layout, GroupId)> {
        let mut layout = self.groups.layout.clone();
        let new = layout.max_id().checked_add(1)?;
        if !layout.split(group, new, direction) {
            return None;
        }
        (layout.min_extent(true) <= area.size.width && layout.min_extent(false) <= area.size.height)
            .then_some((layout, new))
    }

    pub(super) fn open_group(
        &mut self,
        source: GroupId,
        direction: Direction,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((layout, group)) = self.split_layout(source, direction, window) else {
            return false;
        };
        let pane = self.make_pane(path, None, std::time::Instant::now(), window, cx);
        let mut tab = super::Tab::new(pane);
        tab.group = group;
        self.tabs.push(tab);
        self.install_split(layout, source, self.tabs.len() - 1);
        self.activate(self.tabs.len() - 1, window, cx);
        true
    }

    pub(super) fn open_in_group(
        &mut self,
        group: GroupId,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.make_pane(path, None, std::time::Instant::now(), window, cx);
        let mut tab = super::Tab::new(pane);
        if let Some(old) = self.group_tab(group) {
            self.replace_leaf(old, tab.id);
            tab.group = tab.id;
        }
        self.tabs.push(tab);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn neighbor(&self, group: GroupId, direction: Direction, window: &Window) -> Option<GroupId> {
        self.neighbor_in(group, direction, self.group_area(window))
    }

    pub(super) fn neighbor_in(
        &self,
        group: GroupId,
        direction: Direction,
        area: Bounds<Pixels>,
    ) -> Option<GroupId> {
        let mut bounds = BTreeMap::new();
        self.groups.layout.bounds(area, &mut bounds);
        let here = *bounds.get(&group)?;
        let spans = |area: Bounds<Pixels>| {
            if direction.horizontal() {
                (area.top(), area.bottom())
            } else {
                (area.left(), area.right())
            }
        };
        let (start, end) = spans(here);
        bounds
            .into_iter()
            .filter_map(|(id, area)| {
                let gap = match direction {
                    Direction::Left => here.left() - area.right(),
                    Direction::Right => area.left() - here.right(),
                    Direction::Up => here.top() - area.bottom(),
                    Direction::Down => area.top() - here.bottom(),
                };
                let (other_start, other_end) = spans(area);
                let overlap = end.min(other_end) - start.max(other_start);
                (id != group && gap >= px(-0.5) && overlap > px(0.)).then_some((
                    id,
                    f32::from(gap),
                    f32::from(overlap),
                ))
            })
            .min_by(|a, b| {
                a.1.total_cmp(&b.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then(a.0.cmp(&b.0))
            })
            .map(|(id, _, _)| id)
    }

    pub(super) fn has_group_neighbor(
        &self,
        group: GroupId,
        direction: Direction,
        window: &Window,
    ) -> bool {
        self.neighbor(group, direction, window).is_some()
    }

    pub(super) fn can_split_group(
        &self,
        group: GroupId,
        direction: Direction,
        window: &Window,
    ) -> bool {
        self.split_layout(group, direction, window).is_some()
    }

    pub(super) fn can_move_group(
        &self,
        group: GroupId,
        direction: Direction,
        window: &Window,
    ) -> bool {
        self.can_move_group_in(group, direction, self.group_area(window))
    }

    pub(super) fn can_move_group_in(
        &self,
        group: GroupId,
        direction: Direction,
        area: Bounds<Pixels>,
    ) -> bool {
        self.neighbor_in(group, direction, area).is_some()
            || (self.tabs.iter().filter(|tab| tab.group == group).count() > 1
                && self.split_layout_in(group, direction, area).is_some())
    }

    pub(super) fn can_move_tab_in(
        &self,
        index: usize,
        direction: Direction,
        area: Bounds<Pixels>,
    ) -> bool {
        let Some(tab) = self.tabs.get(index) else {
            return false;
        };
        if tab.is_split() {
            return false;
        }
        self.can_move_group_in(tab.group, direction, area)
    }

    pub(super) fn can_open_group_in_new_window(&self, group: GroupId, cx: &App) -> bool {
        let mut any = false;
        for (index, tab) in self.tabs.iter().enumerate() {
            if tab.group == group {
                if !self.can_open_tab_in_new_window(index, cx) {
                    return false;
                }
                any = true;
            }
        }
        any
    }

    /// Moves a group in `direction`: swaps with the adjacent group when one exists, or splits
    /// out the group's active tab into a new group when it holds multiple tabs.
    pub(super) fn move_group(
        &mut self,
        group: GroupId,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.neighbor(group, direction, window) {
            self.groups.layout.swap(group, target);
            self.reconcile_groups();
            if let Some(active) = self.group_tab(group) {
                self.activate(active, window, cx);
            }
            cx.notify();
            return;
        }
        if self.tabs.iter().filter(|tab| tab.group == group).count() > 1
            && let Some(index) = self.group_tab(group)
        {
            self.move_group_tab(index, direction, window, cx);
        }
    }

    /// Opens `path` relative to `source` in `direction`: splits out a new group when `split` is
    /// true, otherwise opens `path` as a new tab in the existing adjacent group.
    pub(super) fn open_folder_in_direction(
        &mut self,
        source: GroupId,
        direction: Direction,
        path: std::path::PathBuf,
        split: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if split {
            self.open_group(source, direction, path, window, cx);
        } else if let Some(target) = self.neighbor(source, direction, window) {
            self.open_in_group(target, path, window, cx);
        }
    }

    pub(super) fn open_to_side(
        &mut self,
        source: GroupId,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_group(source, Direction::Right, path.clone(), window, cx) {
            return;
        }
        let groups = self.groups.layout.groups();
        let next = self.neighbor(source, Direction::Right, window).or_else(|| {
            let index = groups.iter().position(|&id| id == source)?;
            groups.get((index + 1) % groups.len()).copied()
        });
        if let Some(group) = next {
            self.open_in_group(group, path, window, cx);
        }
    }

    pub(super) fn split_group_tab(
        &mut self,
        index: usize,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let source = tab.group;
        let Some(path) = tab
            .view()
            .read(cx)
            .display_path()
            .map(std::path::Path::to_path_buf)
        else {
            return;
        };
        self.open_group(source, direction, path, window, cx);
    }

    pub(crate) fn move_group_tab(
        &mut self,
        index: usize,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.tabs.get(index).map(|tab| tab.group) else {
            return;
        };
        let Some(target) = self.neighbor(source, direction, window) else {
            if self.tabs.iter().filter(|tab| tab.group == source).count() == 1 {
                return;
            }
            let Some((layout, target)) = self.split_layout(source, direction, window) else {
                return;
            };
            self.tabs[index].group = target;
            self.install_split(layout, source, index);
            self.activate(index, window, cx);
            return;
        };
        self.groups.layout.swap(source, target);
        self.activate(index, window, cx);
    }

    pub(super) fn group_path(&self, group: GroupId, cx: &App) -> Option<std::path::PathBuf> {
        let tab = self.group_tab(group)?;
        let view = self.tabs[tab].view();
        if self.page_icon(view.entity_id()).is_some() {
            return None;
        }
        view.read(cx)
            .current_path()
            .map(std::path::Path::to_path_buf)
    }

    pub(super) fn group_drop_target(&self, at: gpui::Point<Pixels>, window: &Window) -> GroupId {
        let mut area = self.group_area(window);
        area.size.width -= self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let mut bounds = BTreeMap::new();
        self.groups.layout.bounds(area, &mut bounds);
        bounds
            .into_iter()
            .find_map(|(id, bounds)| bounds.contains(&at).then_some(id))
            .unwrap_or_else(|| self.active_group())
    }

    pub(super) fn drop_tab_into_group(
        &mut self,
        from: usize,
        group: GroupId,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(from) else {
            return;
        };
        let id = tab.id;
        tab.group = group;
        let insert = if at > from { at - 1 } else { at };
        let index = self.move_tab(from, insert, cx);
        self.activate(index, window, cx);
        self.tab_drag.tabs.settle(id, window.mouse_position(), 1.);
    }

    pub(super) fn group_drop_zone(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.tab_drag.group.is_some() {
            return None;
        }
        let from = self.tab_drag.tab?;
        let mouse = window.mouse_position();
        let mut area = self.group_area(window);
        area.size.width -= self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let mut groups = BTreeMap::new();
        self.groups.layout.bounds(area, &mut groups);
        let (group, mut bounds) = groups.into_iter().find(|(_, area)| area.contains(&mouse))?;
        if Self::horizontal_tabs(cx) {
            bounds.origin.y += theme::h_bar();
            bounds.size.height -= theme::h_bar();
        }
        if !bounds.contains(&mouse) || self.tabs[from].is_split() || self.settings_open() {
            return None;
        }
        let position = mouse - bounds.origin;
        let x = position.x / bounds.size.width;
        let y = position.y / bounds.size.height;
        let direction = [
            (x, Direction::Left),
            (1. - x, Direction::Right),
            (y, Direction::Up),
            (1. - y, Direction::Down),
        ]
        .into_iter()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .and_then(|(distance, direction)| {
            (distance <= 0.25
                && self.split_layout(group, direction, window).is_some()
                && (self.tabs[from].group != group
                    || self.tabs.iter().filter(|tab| tab.group == group).count() > 1))
                .then_some(direction)
        });
        if direction.is_none() && self.tabs[from].group == group {
            return None;
        }
        let preview = direction.map_or(bounds, |direction| group_drop_preview(bounds, direction));
        Some(
            div()
                .id("split-drop-zone")
                .absolute()
                .top(preview.top())
                .left(preview.left())
                .w(preview.size.width)
                .h(preview.size.height)
                .bg(theme::signal_wash())
                .border_2()
                .border_color(theme::signal_line())
                .rounded(theme::r_paper())
                .on_drop(cx.listener(move |this, _: &DraggedTab, window, cx| {
                    let Some(from) = this.tab_drag.tab.take() else {
                        return;
                    };
                    let group = if let Some(direction) = direction {
                        let Some((layout, group)) = this.split_layout(group, direction, window)
                        else {
                            return;
                        };
                        this.groups.layout = layout;
                        group
                    } else {
                        group
                    };
                    this.drop_tab_into_group(from, group, this.tabs.len(), window, cx);
                }))
                .into_any_element(),
        )
    }

    pub(super) fn focus_group_after(
        &mut self,
        tab: usize,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let groups = self.groups.layout.groups();
        if let Some(index) = groups.iter().position(|&id| id == self.tabs[tab].group) {
            let offset = if forward { 1 } else { groups.len() - 1 };
            if let Some(target) = self.group_tab(groups[(index + offset) % groups.len()]) {
                self.activate(target, window, cx);
            }
        }
    }

    pub(super) fn transfer_group_menu(
        &mut self,
        source: &gpui::Entity<Explorer>,
        is_move: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some((index, _)) = self.locate(source) else {
            return;
        };
        let group = self.tabs[index].group;
        let items = self
            .groups
            .layout
            .groups()
            .into_iter()
            .filter_map(|id| {
                if id == group {
                    return None;
                }
                let path = self.group_path(id, cx)?;
                let name = path.display().to_string();
                let label = if is_move {
                    t!("groups.move_to_path", path = name)
                } else {
                    t!("groups.copy_to_path", path = name)
                };
                Some(row(
                    label,
                    SidebarAction::TransferToGroup {
                        source: source.entity_id(),
                        group: id,
                        path,
                        is_move,
                    },
                ))
            })
            .collect();
        self.open_sidebar_menu(window.mouse_position(), items, cx);
    }

    pub(super) fn open_group_menu(
        &mut self,
        group: GroupId,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.group_tab(group).is_none() {
            return;
        }
        let rows = vec![
            row(
                t!("groups.split_move"),
                SidebarAction::SplitAndMove(super::sidebar::SidebarSubmenu::Group {
                    group,
                    include_new_window: false,
                }),
            ),
            row(
                t!("groups.move_window"),
                SidebarAction::GroupInNewWindow {
                    group,
                    move_tabs: true,
                },
            ),
            row(
                t!("groups.copy_window"),
                SidebarAction::GroupInNewWindow {
                    group,
                    move_tabs: false,
                },
            ),
            row(t!("groups.close"), SidebarAction::CloseGroup(group)),
        ];
        self.open_sidebar_menu(position, rows, cx);
    }

    pub(super) fn sync_group_panes(&mut self, window: &Window, cx: &mut Context<Self>) {
        let mut area = self.group_area(window);
        let width = area.size.width;
        let active = self.active_group();
        let groups = self.groups.layout.groups();
        let pair = groups.len() == 2;
        let deck_accent = self.groups.displayed.map(Deck::accent);
        let minimum = self.groups.layout.min_extent(true);
        self.shared_preview = self
            .active_view()
            .read(cx)
            .display
            .preview_pane
            .then(|| {
                crate::explorer::shared_preview(
                    self.last_viewport_width,
                    width,
                    0.5,
                    [minimum / 2.; 2],
                    [minimum / 2.; 2],
                    crate::prefs::preview_width(),
                )
            })
            .flatten()
            .filter(|_| self.page_icon(self.active_view().entity_id()).is_none());
        area.size.width -= self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let mut bounds = BTreeMap::new();
        self.groups.layout.bounds(area, &mut bounds);
        for (index, &group) in groups.iter().enumerate() {
            let Some(ix) = self.group_tab(group) else {
                continue;
            };
            let view = self.tabs[ix].view().clone();
            let peer = pair
                .then(|| self.group_path(groups[1 - index], cx))
                .flatten();
            let can_split = DIRECTIONS.map(|d| self.can_split_group(group, d, window));
            let has_neighbor = DIRECTIONS.map(|d| self.has_group_neighbor(group, d, window));
            let can_move = DIRECTIONS.map(|d| self.can_move_group(group, d, window));
            let can_move_to_window = self.can_open_group_in_new_window(group, cx);
            let info = PaneInfo {
                deck_accent,
                group_count: groups.len(),
                split: true,
                active: group == active,
                peer,
                share: if width > px(0.) {
                    bounds[&group].size.width / width
                } else {
                    1.
                },
                preview_host: self.shared_preview.filter(|_| group == active),
                synced: pair && self.groups.synced,
                comparing: self.groups.compare.is_some(),
                pair_toggles: pair && index == 1,
                can_split,
                can_move,
                has_neighbor,
                can_move_to_window,
                ..PaneInfo::default()
            };
            view.update(cx, |view, cx| view.set_pane_info(info, cx));
        }
    }

    pub(super) fn render_groups(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = self.active_view().clone();
        let title = self.title_layout.clone();
        let leading = Some(self.title_workspaces_control(cx));
        let title = view.update(cx, |e, cx| e.render_title_row(&title, leading, window, cx));
        let mut area = self.group_area(window);
        area.size.width -= self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let preview = view.update(cx, |view, cx| view.render_shared_preview(window, cx));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(title)
            .child(
                div()
                    .relative()
                    .flex()
                    .min_h_0()
                    .flex_1()
                    .mr(theme::paper_gap())
                    .mb(theme::paper_gap())
                    .rounded(theme::r_paper())
                    .bg(theme::paper())
                    .shadow(theme::elev_2())
                    .overflow_hidden()
                    .children(crate::explorer::backdrop_layer())
                    .child(self.render_group_node(&self.groups.layout, area, window, cx))
                    .children(preview.zip(self.shared_preview).map(|(preview, shared)| {
                        div().flex_none().w(shared.width).h_full().child(preview)
                    })),
            )
            .into_any_element()
    }

    fn render_group_node(
        &self,
        layout: &Layout,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match layout {
            Layout::Group(id) => self.render_group(*id, bounds, window, cx),
            Layout::Split {
                id,
                horizontal,
                first,
                second,
                ..
            } => {
                let Some((a, b)) = layout.partition(bounds) else {
                    return div().into_any_element();
                };
                div()
                    .relative()
                    .flex()
                    .when(!*horizontal, gpui::Styled::flex_col)
                    .flex_none()
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .child(self.render_group_node(first, a, window, cx))
                    .child(self.render_group_node(second, b, window, cx))
                    .child(self.group_divider(*id, *horizontal, bounds, a, cx))
                    .into_any_element()
            }
        }
    }

    fn group_divider(
        &self,
        id: u64,
        horizontal: bool,
        bounds: Bounds<Pixels>,
        first: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        // Flush hairline divider inside the unified paper: 1 px resting line with an 8 px hit
        // area centered on it that lights up to 2 px on hover/drag.
        let hairline = div()
            .absolute()
            .bg(theme::line())
            .when(horizontal, |d| d.top_0().bottom_0().left_0().w(px(1.)))
            .when(!horizontal, |d| d.left_0().right_0().top_0().h(px(1.)));
        let hit = div()
            .absolute()
            .occlude()
            .when(horizontal, |d| {
                d.top_0().bottom_0().left(-theme::s_4()).w(theme::s_8())
            })
            .when(!horizontal, |d| {
                d.left_0().right_0().top(-theme::s_4()).h(theme::s_8())
            });
        let line = div()
            .absolute()
            .when(horizontal, |d| {
                d.top_0().bottom_0().left(theme::s_4() - px(1.)).w(px(2.))
            })
            .when(!horizontal, |d| {
                d.left_0().right_0().top(theme::s_4() - px(1.)).h(px(2.))
            });
        let cursor = if horizontal {
            gpui::CursorStyle::ResizeColumn
        } else {
            gpui::CursorStyle::ResizeRow
        };
        let handle =
            Splitter::new(("group-divider", id), cursor)
                .dragging(self.groups.dragging == Some(id))
                .on_start(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.groups.dragging = Some(id);
                    cx.notify();
                }))
                .on_double_click(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.groups.layout.set_ratio(id, 0.5);
                    cx.notify();
                }))
                .on_drag(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    let offset = event.position - bounds.origin;
                    let ratio = if horizontal {
                        offset.x / bounds.size.width
                    } else {
                        offset.y / bounds.size.height
                    };
                    if ratio.is_finite() && this.groups.layout.set_ratio(id, ratio) {
                        if let Some(d) = this.groups.decks.iter_mut().find(|d| {
                            Some(d.number) == this.groups.displayed && d.layout.is_split()
                        }) {
                            d.manual = true;
                        }
                        cx.notify();
                    }
                }))
                .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                    this.groups.dragging = None;
                    cx.notify();
                }))
                .render(hit, line);
        div()
            .absolute()
            .when(horizontal, |d| {
                d.top_0().bottom_0().left(first.size.width).w(px(0.))
            })
            .when(!horizontal, |d| {
                d.left_0().right_0().top(first.size.height).h(px(0.))
            })
            .child(hairline)
            .child(handle)
    }

    fn render_group(
        &self,
        group: GroupId,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(active) = self.group_tab(group) else {
            return div().into_any_element();
        };
        let strip = Self::horizontal_tabs(cx).then(|| self.render_group_strip(group, active, cx));
        let is_active = group == self.active_group();
        div()
            .id(("pane-group", group))
            .debug_selector(|| format!("pane-group-{group}"))
            .w(bounds.size.width)
            .h(bounds.size.height)
            .flex_none()
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .children(strip)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            if this.active_group() != group {
                                this.activate(active, window, cx);
                            }
                        }),
                    )
                    .child(self.group_content(active, is_active, window, cx)),
            )
            .into_any_element()
    }

    fn render_group_strip(
        &self,
        group: GroupId,
        active: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scroll = self.groups.scroll.get(&group).cloned().unwrap_or_default();
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(index, tab)| (tab.group == group).then_some(index))
            .collect::<Vec<_>>();
        let rows = self.sidebar.update(cx, |sidebar, cx| {
            tabs.iter()
                .map(|&index| {
                    div()
                        .w(theme::scaled_px(160.))
                        .flex_none()
                        .child(sidebar.render_tab_in_strip(index, index == active, cx))
                })
                .collect::<Vec<_>>()
        });
        div()
            .id(("group-tabs", group))
            .debug_selector(|| format!("group-tabs-{group}"))
            .relative()
            .child(self.tab_area_recorder(super::tabmove::AreaPart::Group(group)))
            .a11y(gpui::Role::TabList, self.tabs_label(cx))
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .px(theme::s_4())
            .border_b_1()
            .border_color(theme::line())
            .overflow_x_scroll()
            .track_scroll(&scroll)
            .on_drop(cx.listener(move |this, _: &DraggedTab, window, cx| {
                if this.tab_drag.group.is_some() {
                    return;
                }
                if let Some(from) = this.tab_drag.tab.take() {
                    this.drop_tab_into_group(from, group, this.tabs.len(), window, cx);
                }
            }))
            .children(rows)
            .child(
                Self::group_drag_handle(cx.weak_entity(), group, active, self.group_title(group))
                    .min_w(theme::s_20())
                    .flex_1()
                    .h_full(),
            )
            .into_any_element()
    }

    fn group_title(&self, group: GroupId) -> gpui::SharedString {
        let index = self
            .groups
            .layout
            .groups()
            .iter()
            .position(|&id| id == group)
            .unwrap_or(0);
        t!("groups.title", n = index + 1).into_owned().into()
    }

    pub(super) fn group_drag_handle(
        workspace: gpui::WeakEntity<Self>,
        group: GroupId,
        active: usize,
        title: gpui::SharedString,
    ) -> gpui::Stateful<gpui::Div> {
        let menu_workspace = workspace.clone();
        div()
            .id(("group-drag", group))
            .on_drag(
                DraggedTab {
                    ix: active,
                    title,
                    root: None,
                },
                move |dragged, _, _, cx| {
                    let _ = workspace.update(cx, |this, cx| {
                        this.tab_drag.group = Some(group);
                        this.tab_drag.tab = this.group_tab(group);
                        cx.notify();
                    });
                    cx.new(|_| dragged.clone())
                },
            )
            .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                let _ = menu_workspace.update(cx, |this, cx| {
                    this.open_group_menu(group, event.position, cx);
                });
            })
    }

    fn group_content(
        &self,
        index: usize,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui::Focusable as _;
        let view = self.tabs[index].view();
        let id = view.entity_id();
        let content = if let Some(page) = self.pages.homes.iter().find(|page| page.owner.view == id)
        {
            let focus = page.view.focus_handle(cx);
            let path = view.update(cx, |e, cx| e.render_home_path_row(focus, None, window, cx));
            Some(
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_w_0()
                    .child(path)
                    .child(div().flex().flex_1().min_h_0().child(page.view.clone()))
                    .into_any_element(),
            )
        } else if let Some(page) = self
            .pages
            .recycle
            .as_ref()
            .filter(|page| page.owner.view == id)
        {
            Some(page.view.clone().into_any_element())
        } else {
            self.pages
                .whats_new
                .as_ref()
                .filter(|page| page.owner.view == id)
                .map(|page| page.view.clone().into_any_element())
        };
        content.map_or_else(
            || view.clone().into_any_element(),
            |content| {
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .size_full()
                    .overflow_hidden()
                    .child(content)
                    .when(active, |d| {
                        d.child(crate::explorer::active_outline(
                            self.groups.displayed.map(Deck::accent),
                        ))
                    })
                    .into_any_element()
            },
        )
    }

    pub(super) fn close_group(
        &mut self,
        group: GroupId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self
            .tabs
            .iter()
            .filter_map(|tab| (tab.group == group).then_some(tab.id))
            .collect::<Vec<_>>();
        for id in ids.into_iter().rev() {
            if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                self.close_tab(index, window, cx);
            }
        }
    }
}

fn group_drop_preview(mut bounds: Bounds<Pixels>, direction: Direction) -> Bounds<Pixels> {
    if direction.horizontal() {
        bounds.size.width /= 2.;
        if direction == Direction::Right {
            bounds.origin.x += bounds.size.width;
        }
    } else {
        bounds.size.height /= 2.;
        if direction == Direction::Down {
            bounds.origin.y += bounds.size.height;
        }
    }
    bounds
}

pub(crate) const DIRECTIONS: [Direction; 4] = [
    Direction::Right,
    Direction::Down,
    Direction::Left,
    Direction::Up,
];
