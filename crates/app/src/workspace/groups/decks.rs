//! A deck is one split view. Leaves refer to stable tab ids in memory and session indices on disk.
use std::collections::{BTreeMap, BTreeSet};

use gpui::{Context, Window};
use serde::{Deserialize, Serialize};

use super::{FIRST_GROUP, Layout, SessionGroups, Workspace};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Deck {
    pub(crate) number: usize,
    /// Number of standalone tabs above the header. Equal positions follow deck order.
    #[serde(default)]
    pub(crate) preceding: usize,
    pub(crate) name: Option<String>,
    pub(crate) source: Option<String>,
    pub(crate) collapsed: bool,
    pub(crate) manual: bool,
    pub(crate) synced: bool,
    pub(crate) layout: Layout,
    pub(crate) active: u64,
}

impl Layout {
    pub(crate) fn contains_tab(&self, tab: u64) -> bool {
        match self {
            Self::Group(id) => *id == tab,
            Self::Split { first, second, .. } => {
                first.contains_tab(tab) || second.contains_tab(tab)
            }
        }
    }

    pub(in crate::workspace) fn remap(&self, ids: &BTreeMap<u64, u64>) -> Option<Self> {
        match self {
            Self::Group(id) => ids.get(id).copied().map(Self::Group),
            Self::Split {
                id,
                horizontal,
                ratio,
                first,
                second,
            } => match (first.remap(ids), second.remap(ids)) {
                (Some(a), Some(b)) => Some(Self::Split {
                    id: *id,
                    horizontal: *horizontal,
                    ratio: *ratio,
                    first: Box::new(a),
                    second: Box::new(b),
                }),
                (a, b) => a.or(b),
            },
        }
    }

    pub(in crate::workspace) fn balanced(ids: &[u64], horizontal: bool) -> Self {
        if let [id] = ids {
            return Self::Group(*id);
        }
        let (a, b) = ids.split_at(ids.len() / 2);
        Self::Split {
            id: b[0],
            horizontal,
            ratio: 0.5,
            first: Box::new(Self::balanced(a, !horizontal)),
            second: Box::new(Self::balanced(b, !horizontal)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum DeckAction {
    Rename,
    Add,
    Balance,
    Save,
    Update,
    Ungroup,
    Close,
}

impl DeckAction {
    pub(in crate::workspace) const fn icon(self) -> crate::assets::Icon {
        use crate::assets::Icon;
        match self {
            Self::Rename => Icon::Rename,
            Self::Add => Icon::Plus,
            Self::Balance | Self::Ungroup => Icon::Split,
            Self::Save | Self::Update => Icon::Workspaces,
            Self::Close => Icon::Close,
        }
    }
    pub(in crate::workspace) const fn section(self) -> u8 {
        match self {
            Self::Rename | Self::Add => 0,
            Self::Balance => 1,
            Self::Save | Self::Update => 2,
            Self::Ungroup | Self::Close => 3,
        }
    }
}

impl Workspace {
    pub(in crate::workspace) fn deck_menu(
        &mut self,
        n: usize,
        at: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        use super::{SidebarAction, row};
        use rust_i18n::t;
        let action = |a| SidebarAction::Deck(n, a);
        let mut items = vec![
            row(t!("menu.rename"), action(DeckAction::Rename)),
            row(t!("sidebar.new_tab"), action(DeckAction::Add)),
            row(t!("groups.balance"), action(DeckAction::Balance)),
            row(t!("workspaces.save_tabs"), action(DeckAction::Save)),
        ];
        if self
            .groups
            .decks
            .iter()
            .any(|d| d.number == n && d.layout.is_split() && d.source.is_some())
        {
            items.push(row(t!("workspaces.update"), action(DeckAction::Update)));
        }
        items.push(row(t!("groups.ungroup"), action(DeckAction::Ungroup)));
        items.push(row(t!("groups.close"), action(DeckAction::Close)));
        self.open_sidebar_menu(at, items, cx);
    }

    pub(in crate::workspace) fn deck_action(
        &mut self,
        n: usize,
        action: DeckAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .groups
            .decks
            .iter()
            .position(|d| d.number == n && d.layout.is_split())
        else {
            return;
        };
        let ids = self.groups.decks[index].layout.groups();
        match action {
            DeckAction::Rename => self.rename_deck(n, window, cx),
            DeckAction::Add => self.add_deck_home(n, window, cx),
            DeckAction::Balance => {
                self.select_deck(n, window, cx);
                self.groups.decks[index].manual = false;
                self.groups.layout = Layout::balanced(&ids, true);
                self.reconcile_groups();
            }
            DeckAction::Save | DeckAction::Update => {
                self.select_deck(n, window, cx);
                if action == DeckAction::Save {
                    self.open_workspaces(window, cx);
                } else if let Some(name) = self.groups.decks[index].source.clone() {
                    self.update_deck_template(&name, cx);
                }
            }
            DeckAction::Ungroup => {
                self.groups.decks.remove(index);
                self.focus_active(window, cx);
            }
            DeckAction::Close => {
                for id in ids.into_iter().rev() {
                    if let Some(ix) = self.tabs.iter().position(|t| t.id == id && !t.pinned) {
                        self.close_tab(ix, window, cx);
                    }
                }
            }
        }
        cx.notify();
    }
}

impl Deck {
    pub(crate) fn accent(number: usize) -> gpui::Rgba {
        let colors = crate::tags::TagColor::ALL;
        let color = colors[(number - 1) % colors.len()].color();
        crate::theme::accent_preview(u32::from(color) >> 8)
    }

    pub(crate) fn title(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| rust_i18n::t!("groups.title", n = self.number).into_owned())
    }

    fn remap(&self, ids: &BTreeMap<u64, u64>) -> Option<Self> {
        let layout = self.layout.remap(ids)?;
        if !layout.is_split() && self.layout.is_split() {
            return None;
        }
        let active = ids
            .get(&self.active)
            .copied()
            .filter(|id| layout.contains_tab(*id))
            .unwrap_or_else(|| layout.groups()[0]);
        Some(Self {
            layout,
            active,
            ..self.clone()
        })
    }
}

impl Workspace {
    pub(in crate::workspace) fn deck_snapshot(&self, indices: &[(u64, u64)]) -> Vec<Deck> {
        if self.groups.decks.is_empty() {
            return Vec::new();
        }
        let ids = indices
            .iter()
            .enumerate()
            .map(|(i, &(_, id))| (id, i as u64))
            .collect();
        self.groups
            .decks
            .iter()
            .filter_map(|d| d.remap(&ids))
            .collect()
    }

    pub(in crate::workspace) fn restore_decks(&mut self, decks: &[Deck], tabs: &[Option<u64>]) {
        let ids = tabs
            .iter()
            .enumerate()
            .filter_map(|(ix, id)| Some((ix as u64, (*id)?)))
            .collect();
        self.groups.decks = decks.iter().filter_map(|d| d.remap(&ids)).collect();
        self.groups.displayed = None;
        self.groups.layout = Layout::default();
    }

    pub(in crate::workspace) fn restore_legacy_deck(
        &mut self,
        saved: &SessionGroups,
        tabs: &[Option<u64>],
    ) {
        let ids = saved
            .groups
            .iter()
            .filter_map(|g| {
                let tab = tabs.get(g.active).copied().flatten().or_else(|| {
                    g.tabs
                        .iter()
                        .find_map(|&ix| tabs.get(ix).copied().flatten())
                })?;
                Some((g.id, tab))
            })
            .collect();
        if let Some(layout) = saved.layout.remap(&ids).filter(Layout::is_split) {
            let active = layout.groups()[0];
            self.register_deck(layout, active, None, true);
            if let Some(deck) = self.groups.decks.last_mut() {
                deck.synced = saved.synced;
            }
        }
    }

    pub(in crate::workspace) fn register_deck(
        &mut self,
        layout: Layout,
        active: u64,
        source: Option<String>,
        manual: bool,
    ) {
        self.groups
            .decks
            .retain(|deck| deck.layout.is_split() || !layout.contains_tab(deck.active));
        let mut number = 1;
        while self
            .groups
            .decks
            .iter()
            .any(|d| d.number == number && d.layout.is_split())
        {
            number += 1;
        }
        let preceding = self
            .groups
            .decks
            .iter()
            .filter(|d| d.layout.is_split())
            .map(|d| d.preceding)
            .max()
            .unwrap_or_default();
        self.groups.decks.push(Deck {
            number,
            preceding,
            name: source.clone(),
            source,
            collapsed: false,
            manual,
            synced: false,
            layout,
            active,
        });
    }

    // Update the visible layout before switching. A removed leaf never takes its siblings with it.
    pub(super) fn reconcile_decks(&mut self) {
        if self.groups.decks.is_empty() && !self.groups.layout.is_split() {
            return;
        }
        let live: BTreeSet<_> = self.tabs.iter().map(|t| t.id).collect();
        let mut grouped = BTreeSet::new();
        let active = self.tabs.get(self.active).map(|tab| tab.id);
        let mut next = None;
        self.groups.decks.retain_mut(|deck| {
            if self.groups.displayed == Some(deck.number) && deck.layout.is_split() {
                deck.layout = self.groups.layout.clone();
                deck.synced = self.groups.synced;
            }
            if !deck.layout.is_split() {
                return live.contains(&deck.active);
            }
            let leaves = deck.layout.groups();
            if leaves.iter().any(|id| !live.contains(id)) {
                let remaining: Vec<_> = leaves.into_iter().filter(|id| live.contains(id)).collect();
                if remaining.len() < 2 {
                    return false;
                }
                deck.layout = if deck.manual {
                    deck.layout
                        .clone()
                        .retain(|id| live.contains(&id))
                        .unwrap_or_default()
                } else {
                    Layout::balanced(&remaining, true)
                };
                if !live.contains(&deck.active) {
                    deck.active = remaining[0];
                }
            }
            grouped.extend(deck.layout.groups());
            if let Some(tab) = active.filter(|id| deck.layout.contains_tab(*id)) {
                deck.active = tab;
                next = Some((deck.number, deck.layout.clone(), deck.synced));
            }
            true
        });
        for tab in &mut self.tabs {
            tab.group = if grouped.contains(&tab.id) {
                tab.id
            } else {
                FIRST_GROUP
            };
        }
        let (displayed, layout, synced) = next.map_or_else(
            || (None, Layout::default(), false),
            |(n, l, s)| (Some(n), l, s),
        );
        if self.groups.displayed != displayed {
            self.groups.compare = None;
            self.groups.last_active.clear();
        }
        self.groups.displayed = displayed;
        self.groups.layout = layout;
        self.groups.synced = synced;
    }

    pub(super) fn install_split(&mut self, layout: Layout, source: u64, index: usize) {
        let tab = self.tabs[index].id;
        let new = self.tabs[index].group;
        let mut ids: BTreeMap<_, _> = layout.groups().into_iter().map(|g| (g, g)).collect();
        if source == FIRST_GROUP {
            let current = self.tabs[self.active].id;
            let other = if current == tab {
                self.tabs
                    .iter()
                    .find(|t| t.group == FIRST_GROUP && t.id != tab)
                    .map(|t| t.id)
            } else {
                Some(current)
            };
            let Some(other) = other else {
                return;
            };
            ids.insert(FIRST_GROUP, other);
        }
        ids.insert(new, tab);
        let Some(layout) = layout.remap(&ids) else {
            return;
        };
        if let Some(deck) = self
            .groups
            .decks
            .iter_mut()
            .find(|d| d.layout.is_split() && Some(d.number) == self.groups.displayed)
        {
            deck.manual = true;
            self.groups.layout = layout;
        } else {
            self.register_deck(layout, tab, None, true);
        }
    }

    pub(super) fn replace_leaf(&mut self, old: usize, id: u64) {
        let mut ids: BTreeMap<_, _> = self
            .groups
            .layout
            .groups()
            .into_iter()
            .map(|g| (g, g))
            .collect();
        ids.insert(self.tabs[old].id, id);
        if let Some(layout) = self.groups.layout.remap(&ids) {
            self.groups.layout = layout;
        }
    }

    pub(in crate::workspace) fn add_deck_home(
        &mut self,
        number: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.make_pane(
            super::super::home(),
            None,
            std::time::Instant::now(),
            window,
            cx,
        );
        self.tabs.push(super::super::Tab::new(pane));
        self.join_deck(number, self.tabs.len() - 1, window, cx);
        self.open_home_fresh(false, true, window, cx);
    }

    pub(in crate::workspace) fn join_deck(
        &mut self,
        number: usize,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.tabs[index].id;
        if self.tabs[index].group != FIRST_GROUP || self.tabs[index].is_split() {
            return;
        }
        self.select_deck(number, window, cx);
        let Some(deck) = self
            .groups
            .decks
            .iter()
            .find(|d| d.number == number && d.layout.is_split())
        else {
            return;
        };
        if deck.manual {
            // Keep adjusted dividers. Split the largest pane across its longer usable axis.
            let mut bounds = BTreeMap::new();
            self.groups
                .layout
                .bounds(self.group_area(window), &mut bounds);
            if let Some((&leaf, area)) = bounds
                .iter()
                .max_by_key(|(_, b)| b.size.width * f32::from(b.size.height))
            {
                let direction = if area.size.width * f32::from(Layout::default().min_extent(false))
                    >= area.size.height * f32::from(Layout::default().min_extent(true))
                {
                    super::Direction::Right
                } else {
                    super::Direction::Down
                };
                self.groups.layout.split(leaf, id, direction);
            }
        } else {
            let mut ids = self.groups.layout.groups();
            ids.push(id);
            self.groups.layout = Layout::balanced(&ids, true);
        }
        self.groups
            .decks
            .retain(|d| d.layout.is_split() || d.active != id);
        self.activate(index, window, cx);
    }

    pub(in crate::workspace) fn drop_on_deck(
        &mut self,
        number: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_drag.group.is_none()
            && let Some(index) = self.tab_drag.tab.take()
        {
            self.tab_drag
                .tabs
                .settle(self.tabs[index].id, window.mouse_position(), 1.);
            self.join_deck(number, index, window, cx);
        }
    }

    pub(in crate::workspace) fn select_deck(
        &mut self,
        number: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(deck) = self
            .groups
            .decks
            .iter_mut()
            .find(|d| d.layout.is_split() && d.number == number)
            && let Some(ix) = self.tabs.iter().position(|t| t.id == deck.active)
        {
            deck.collapsed = false;
            self.activate(ix, window, cx);
        }
    }
}
