//! Dual pane extras and saved workspaces, the parts of `Workspace` that look at more than one
//! pane or tab at a time:
//!
//! - **Synchronized browsing** (Ctrl+Shift+S): going into a subfolder or up in the active pane
//!   repeats the same relative move in the other pane, when that folder exists there.
//! - **Compare folders** (Ctrl+Shift+D): marks items that only one side has or that differ in size
//!   or modified time (`arke_core::compare`, run off the UI thread). Stops when either pane goes
//!   to another folder; refreshes when a listing changes.
//! - **Saved workspaces**: the open tabs, with their splits, folders and the folders expanded in
//!   their lists, saved under a name (`saved_workspaces.rs`). Opening one replaces the open tabs;
//!   pinned tabs stay. One is changed only when asked ("Update with current tabs", #445).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::NavKind;
use arke_core::path::{PathMove, apply_move, path_move};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, EventEmitter, Focusable, MouseButton,
    MouseDownEvent, Pixels, SharedString, Subscription, Task, Window, anchored, canvas, deferred,
    div, point, prelude::*, px, svg,
};
use rust_i18n::t;

use super::Workspace;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::Explorer;
use crate::saved_workspaces::{SavedWorkspace, WorkspaceStore, clean_name};
use crate::settings::SessionTab;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// This window's saved workspaces: the Workspaces panel while it is open, the title bar's
/// Workspaces dropdown, and the saved workspace its tabs came from. Only this module changes it;
/// the session code reads what the window shows with [`Saved::shown`] and puts it back with
/// [`Saved::restore_shown`].
pub(super) struct Saved {
    /// The Workspaces panel, while it is open.
    panel: Option<(Entity<WorkspacesPanel>, Subscription)>,
    /// The panel closed without a choice, fading out (it draws itself leaving).
    closing: Option<crate::motion::Leaving<Entity<WorkspacesPanel>>>,
    /// Whether the title bar's Workspaces dropdown is open.
    dropdown: bool,
    /// Where the title bar's Workspaces button was drawn last frame (anchors the dropdown).
    button_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The saved workspace this window was opened from or saved as last (#269).
    shown: Option<ShownWorkspace>,
}

impl Saved {
    /// No panel open and no saved workspace shown. The window follows the saved workspaces itself
    /// (`redraw::Stores::WORKSPACES`).
    pub(super) fn new() -> Self {
        Self {
            panel: None,
            closing: None,
            dropdown: false,
            button_bounds: Rc::default(),
            shown: None,
        }
    }

    /// The saved workspace this window shows, if any.
    pub(super) const fn shown(&self) -> Option<&ShownWorkspace> {
        self.shown.as_ref()
    }

    /// The window shows `shown` again, as the last session left it.
    pub(super) fn restore_shown(&mut self, shown: ShownWorkspace) {
        self.shown = Some(shown);
    }

    /// The Workspaces panel to draw: the open one, or one closed without a choice fading out.
    pub(super) fn panel(&self) -> Option<Entity<WorkspacesPanel>> {
        self.panel.as_ref().map_or_else(
            || self.closing.as_ref().map(|ghost| ghost.value.clone()),
            |(panel, _)| Some(panel.clone()),
        )
    }
}

/// A running folder comparison in a split tab.
pub(super) struct CompareState {
    /// Listing (generation, version) of each pane the current marks belong to; when either
    /// changes (a refresh, a file copied over) the comparison runs again.
    seen: Option<[(u64, u64); 2]>,
    _task: Option<Task<()>>,
}

pub(super) struct GroupComparison {
    views: [Entity<Explorer>; 2],
    state: CompareState,
}

impl Workspace {
    // --- Synchronized browsing ---

    /// Turns synchronized browsing on or off. Not in a pinned tab: its panes keep their folders,
    /// so there would be nothing to repeat.
    pub(super) fn toggle_sync(&mut self, tab_ix: usize, cx: &mut Context<Self>) {
        if self.groups.layout.is_split() {
            if let Some(pair) = self.group_pair()
                && pair.iter().all(|&index| !self.tabs[index].pinned)
            {
                self.groups.synced = !self.groups.synced;
                for index in pair {
                    let pane = &mut self.tabs[index].panes[0];
                    pane.last = pane.view.read(cx).current_path().map(Path::to_path_buf);
                }
                cx.notify();
            }
            return;
        }
        if let Some(tab) = self
            .tabs
            .get_mut(tab_ix)
            .filter(|t| t.is_split() && !t.pinned)
        {
            tab.synced = !tab.synced;
            // Start from where both panes are now.
            for pane in &mut tab.panes {
                pane.last = pane.view.read(cx).current_path().map(Path::to_path_buf);
            }
            cx.notify();
        }
    }

    /// A pane finished opening `path`. Ends a comparison, and with synchronized browsing repeats
    /// the move in the other pane (only for moves the user made in the active pane, so the
    /// repeated move doesn't bounce back).
    pub(super) fn pane_navigated(
        &mut self,
        tab_ix: usize,
        pane_ix: usize,
        path: &Path,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_ix) else {
            return;
        };
        let Some(pane) = tab.panes.get_mut(pane_ix) else {
            return;
        };
        // The mark of "Open folders in Arke" (#285) holds only while this side stays on its folder.
        if pane
            .early
            .as_ref()
            .is_some_and(|(early, _)| !crate::explorer::same_folder(early, path))
        {
            pane.early = None;
        }
        let old = pane.last.replace(path.to_path_buf());
        if old.as_deref() == Some(path) {
            // A refresh: the comparison picks the new listing up by itself.
            return;
        }
        if self.groups.layout.is_split() {
            if self.group_pair().is_some_and(|pair| pair.contains(&tab_ix)) {
                self.stop_group_compare(cx);
            }
            if self.groups.synced
                && self.active == tab_ix
                && let Some(pair) = self.group_pair()
                && let Some(other) = pair.into_iter().find(|&index| index != tab_ix)
                && !self.tabs[tab_ix].pinned
                && !self.tabs[other].pinned
                && let Some(step) = old.and_then(|old| path_move(&old, path))
            {
                self.repeat_navigation(self.tabs[other].view().clone(), step, cx);
            }
            return;
        }
        if tab.compare.take().is_some() {
            for pane in &tab.panes {
                pane.view.update(cx, |e, cx| e.set_compare(None, cx));
            }
            cx.notify();
        }
        if !tab.synced || tab.pinned || !tab.is_split() || pane_ix != tab.active_pane {
            return;
        }
        let Some(step) = old.and_then(|old| path_move(&old, path)) else {
            return;
        };
        let other = tab.panes[1 - pane_ix.min(1)].view.clone();
        self.repeat_navigation(other, step, cx);
    }

    fn repeat_navigation(&self, other: Entity<Explorer>, step: PathMove, cx: &mut Context<Self>) {
        let Some(base) = other.read(cx).current_path().map(Path::to_path_buf) else {
            return;
        };
        // A parent always exists; a subfolder of the same name may not, which is looked up off
        // the UI thread (it may be a slow network folder).
        let fs = Arc::clone(&self.services.fs);
        let (tx, rx) = flume::bounded(1);
        let from = base.clone();
        crate::explorer::spawn_thread("sync-browse", move || {
            let target = match &step {
                PathMove::Down(names) => find_subfolder(fs.as_ref(), &from, names),
                PathMove::Up(_) => apply_move(&from, &step),
            };
            let _ = tx.send(target);
        });
        cx.spawn(async move |_, cx| {
            let Ok(Some(target)) = rx.recv_async().await else {
                return;
            };
            other.update(cx, |e, cx| {
                // Skip it if that pane went somewhere else in the meantime.
                if e.current_path() == Some(base.as_path()) {
                    e.navigate(target, NavKind::New, cx);
                }
            });
        })
        .detach();
    }

    // --- Compare folders ---

    pub(super) fn toggle_compare(&mut self, tab_ix: usize, cx: &mut Context<Self>) {
        if self.groups.layout.is_split() {
            if self.groups.compare.is_some() {
                self.stop_group_compare(cx);
            } else if let Some(pair) = self.group_pair()
                && pair.iter().all(|&index| {
                    self.page_icon(self.tabs[index].view().entity_id())
                        .is_none()
                })
            {
                self.groups.compare = Some(GroupComparison {
                    views: pair.map(|index| self.tabs[index].view().clone()),
                    state: CompareState {
                        seen: None,
                        _task: None,
                    },
                });
            }
            cx.notify();
            return;
        }
        let Some(tab) = self.tabs.get_mut(tab_ix).filter(|t| t.is_split()) else {
            return;
        };
        tab.compare = match tab.compare.take() {
            Some(_) => None,
            None => Some(CompareState {
                seen: None,
                _task: None,
            }),
        };
        for pane in &tab.panes {
            pane.view.update(cx, |e, cx| e.set_compare(None, cx));
        }
        cx.notify();
    }

    pub(super) fn select_differences(&mut self, tab_ix: usize, cx: &mut Context<Self>) {
        if let Some(comparison) = &self.groups.compare {
            for view in &comparison.views {
                view.update(cx, Explorer::select_compared);
            }
            return;
        }
        let Some(tab) = self.tabs.get(tab_ix).filter(|t| t.compare.is_some()) else {
            return;
        };
        for pane in &tab.panes {
            pane.view.update(cx, Explorer::select_compared);
        }
    }

    /// Before paint: (re)runs the active tab's comparison once both listings are complete and
    /// whenever either changes. The work happens on a background thread.
    pub(super) fn refresh_compare(&mut self, cx: &mut Context<Self>) {
        if self.groups.layout.is_split() || self.groups.compare.is_some() {
            self.refresh_group_compare(cx);
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        if tab.compare.is_none() || !tab.is_split() {
            return;
        }
        let listing = |ix: usize| {
            tab.panes[ix]
                .view
                .read(cx)
                .model
                .as_ref()
                .filter(|m| m.complete)
                .map(|m| ((m.generation, m.version), Arc::clone(&m.entries)))
        };
        let (Some((left_key, left)), Some((right_key, right))) = (listing(0), listing(1)) else {
            return;
        };
        let key = [left_key, right_key];
        let id = tab.id;
        let views = [tab.panes[0].view.clone(), tab.panes[1].view.clone()];
        if tab.compare.as_ref().is_some_and(|c| c.seen == Some(key)) {
            return;
        }
        let work = cx
            .background_executor()
            .spawn(async move { arke_core::compare::compare(&left, &right) });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                // Still comparing the same listings?
                let current = this
                    .tabs
                    .iter()
                    .find(|t| t.id == id)
                    .and_then(|t| t.compare.as_ref())
                    .is_some_and(|c| c.seen == Some(key));
                if !current {
                    return;
                }
                let [left, right] = views;
                left.update(cx, |e, cx| e.set_compare(Some(Arc::new(result.left)), cx));
                right.update(cx, |e, cx| e.set_compare(Some(Arc::new(result.right)), cx));
            });
        });
        self.tabs[self.active].compare = Some(CompareState {
            seen: Some(key),
            _task: Some(task),
        });
    }

    fn group_pair(&self) -> Option<[usize; 2]> {
        let groups = self.groups.layout.groups();
        let [left, right] = groups.as_slice() else {
            return None;
        };
        Some([self.group_tab(*left)?, self.group_tab(*right)?])
    }

    fn stop_group_compare(&mut self, cx: &mut Context<Self>) {
        if let Some(comparison) = self.groups.compare.take() {
            for view in comparison.views {
                view.update(cx, |e, cx| e.set_compare(None, cx));
            }
        }
    }

    fn refresh_group_compare(&mut self, cx: &mut Context<Self>) {
        let Some(comparison) = &self.groups.compare else {
            return;
        };
        if !self.group_pair().is_some_and(|pair| {
            pair.into_iter()
                .zip(&comparison.views)
                .all(|(index, view)| {
                    self.tabs[index].view() == view && self.page_icon(view.entity_id()).is_none()
                })
        }) {
            self.stop_group_compare(cx);
            return;
        }
        let listing = |view: &Entity<Explorer>| {
            view.read(cx)
                .model
                .as_ref()
                .filter(|model| model.complete)
                .map(|model| {
                    (
                        (model.generation, model.version),
                        Arc::clone(&model.entries),
                    )
                })
        };
        let [Some((left_key, left)), Some((right_key, right))] =
            comparison.views.each_ref().map(listing)
        else {
            return;
        };
        let key = [left_key, right_key];
        if comparison.state.seen == Some(key) {
            return;
        }
        let views = comparison.views.clone();
        let work = cx
            .background_executor()
            .spawn(async move { arke_core::compare::compare(&left, &right) });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.groups.compare.as_ref().is_some_and(|current| {
                    current.state.seen == Some(key) && current.views == views
                }) {
                    views[0].update(cx, |e, cx| e.set_compare(Some(Arc::new(result.left)), cx));
                    views[1].update(cx, |e, cx| e.set_compare(Some(Arc::new(result.right)), cx));
                }
            });
        });
        if let Some(comparison) = &mut self.groups.compare {
            comparison.state = CompareState {
                seen: Some(key),
                _task: Some(task),
            };
        }
    }

    // --- Saved workspaces ---

    /// Opens the Workspaces panel: save the open tabs (under a name made from them), open, update,
    /// rename or delete saved ones.
    pub(crate) fn open_workspaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.saved.dropdown = false;
        if self.saved.panel.is_some() {
            return;
        }
        let snapshot = self.workspace_snapshot(cx);
        let base = self.name_from_tabs(snapshot.tabs.len(), cx);
        let panel = cx.new(|cx| WorkspacesPanel::new(snapshot, &base, window, cx));
        let events = cx.subscribe_in(&panel, window, |this, panel, event, window, cx| {
            if let PanelEvent::Renamed { from, to } = event {
                // The panel stays open; the name shown beside the tabs follows in every window.
                this.rename_shown_workspace(from, to, cx);
                let from = from.clone();
                let to = to.clone();
                let current = window.window_handle();
                cx.defer(move |cx| {
                    rename_shown_workspace_everywhere(&from, &to, current, cx);
                });
                return;
            }
            this.saved.panel = None;
            match event {
                PanelEvent::Open(name) => this.open_workspace_in_place(name, window, cx),
                PanelEvent::Saved(name) => {
                    this.saved.shown = Some(ShownWorkspace {
                        name: name.clone(),
                        tabs: this.tabs.iter().map(|t| t.id).collect(),
                    });
                }
                PanelEvent::Updated(before) => {
                    this.saved.shown = Some(ShownWorkspace {
                        name: before.name.clone(),
                        tabs: this.tabs.iter().map(|t| t.id).collect(),
                    });
                    this.offer_update_undo(before.clone(), cx);
                }
                PanelEvent::Deleted { ix, saved } => {
                    this.offer_workspace_undo(*ix, saved.clone(), cx);
                }
                PanelEvent::Closed => {
                    crate::motion::Leaving::start(
                        this,
                        panel.clone(),
                        |this| &mut this.saved.closing,
                        cx,
                    );
                }
                PanelEvent::Renamed { .. } => {}
            }
            this.focus_active(window, cx);
            cx.notify();
        });
        self.saved.panel = Some((panel, events));
        cx.notify();
    }

    /// A saved workspace was deleted in the panel, which closed so the toast is in reach: the
    /// toast says so and offers Undo for a while, as for a favorite taken off the sidebar. Undo
    /// puts it back in its place.
    fn offer_update_undo(&self, before: SavedWorkspace, cx: &mut Context<Self>) {
        let text = t!("workspaces.updated", name = before.name.as_str()).into_owned();
        self.active_view().update(cx, |view, cx| {
            view.notice.text = Some(text.clone());
            view.notice.actions = vec![crate::explorer::NoticeAction {
                text,
                label: t!("toast.undo").into_owned().into(),
                run: std::rc::Rc::new(move |cx: &mut App| {
                    WorkspaceStore::global(cx).update(cx, |store, cx| {
                        store.update(|w| w.put_back(before.clone()), cx);
                    });
                }),
            }];
            cx.notify();
        });
    }

    fn name_from_tabs(&self, count: usize, cx: &App) -> String {
        let tab = self
            .tabs
            .iter()
            .find(|t| !t.pinned)
            .or_else(|| self.tabs.first());
        let title = tab.map(|tab| {
            let view = tab.view();
            tab.name
                .clone()
                .filter(|_| tab.pinned)
                .or_else(|| self.page_title(view.entity_id()).map(|(title, _)| title))
                .unwrap_or_else(|| view.read(cx).folder_title().to_string())
        });
        match title.as_deref().map(clean_name).filter(|t| !t.is_empty()) {
            Some(title) if count > 1 => t!(
                "workspaces.name_more",
                name = title,
                count = arke_core::format::format_count(count - 1)
            )
            .into_owned(),
            Some(title) => title,
            None => t!("workspaces.default_name").into_owned(),
        }
    }

    fn offer_workspace_undo(&self, ix: usize, saved: SavedWorkspace, cx: &mut Context<Self>) {
        let text = t!("workspaces.deleted", name = saved.name.as_str()).into_owned();
        self.active_view().update(cx, |view, cx| {
            view.notice.text = Some(text.clone());
            view.notice.actions = vec![crate::explorer::NoticeAction {
                text,
                label: t!("toast.undo").into_owned().into(),
                run: std::rc::Rc::new(move |cx: &mut App| {
                    WorkspaceStore::global(cx).update(cx, |store, cx| {
                        store.update(|w| w.restore(ix, saved.clone()), cx);
                    });
                }),
            }];
            cx.notify();
        });
    }

    pub(super) fn update_deck_template(&mut self, name: &str, cx: &mut Context<Self>) {
        let session = self.workspace_snapshot(cx);
        let before = WorkspaceStore::global(cx).update(cx, |store, cx| {
            let old = store.workspaces().get(name).cloned()?;
            store.update(|w| w.save_session(name, session), cx).ok()?;
            Some(old)
        });
        if let Some(old) = before {
            self.offer_update_undo(old, cx);
        }
    }

    pub(crate) fn open_workspace_in_place(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved: Option<SavedWorkspace> = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get(name)
            .cloned();
        let Some((_, mut session)) = saved.and_then(session_from_saved) else {
            return;
        };
        if let Some(deck) = self
            .groups
            .decks
            .iter()
            .find(|d| d.source.as_deref() == Some(name))
            && let Some(ix) = self.tabs.iter().position(|t| t.id == deck.active)
        {
            self.activate(ix, window, cx);
            return;
        }
        session.migrate_groups();
        let mut opened = Vec::new();
        for tab in &session.tabs {
            let pinned = self
                .tabs
                .iter()
                .find(|t| {
                    tab.pinned
                        && t.pinned
                        && t.group == super::groups::FIRST_GROUP
                        && !opened.contains(&t.id)
                        && t.panes.len() == tab.panes.len()
                        && t.panes.iter().zip(&tab.panes).all(|(pane, path)| {
                            pane.view
                                .read(cx)
                                .display_path()
                                .is_some_and(|p| crate::explorer::same_folder(p, path))
                        })
                })
                .map(|t| t.id);
            if let Some(id) = pinned.or_else(|| self.open_saved_tab(tab, window, cx)) {
                opened.push(id);
            }
        }
        let Some(&active) = opened.get(session.active) else {
            return;
        };
        let original = session.groups.as_ref().and_then(|saved| {
            let ids = saved
                .groups
                .iter()
                .map(|g| Some((g.id, *opened.get(g.active)?)))
                .collect::<Option<std::collections::BTreeMap<_, _>>>()?;
            saved
                .layout
                .remap(&ids)
                .filter(|l| l.groups().len() == opened.len())
        });
        let manual = original.is_some();
        let layout = original.unwrap_or_else(|| super::groups::Layout::balanced(&opened, true));
        self.register_deck(layout, active, Some(name.to_owned()), manual);
        if let Some(d) = self.groups.decks.last_mut() {
            d.synced = session.groups.is_some_and(|g| g.synced);
        }
        self.saved.shown = Some(ShownWorkspace {
            name: name.to_owned(),
            tabs: opened,
        });
        self.keep_pins_first();
        if let Some(ix) = self.tabs.iter().position(|tab| tab.id == active) {
            self.activate(ix, window, cx);
        }
    }

    /// Opens one saved tab at the end; returns its id.
    fn open_saved_tab(
        &mut self,
        saved: &SessionTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let first = saved.panes.first()?.clone();
        let at = self.tabs.len();
        let ix = self.insert_tab(first, at, false, window, cx);
        if let Some(second) = saved.panes.get(1) {
            self.split(ix, second.clone(), window, cx);
        }
        let tab = self.tabs.get_mut(ix)?;
        if tab.is_split() {
            tab.active_pane = saved.active_pane.min(1);
            tab.ratio = saved.ratio.clamp(0.2, 0.8);
            tab.synced = saved.synced;
        }
        tab.pinned = saved.pinned;
        tab.name = saved.name.clone().filter(|_| saved.pinned);
        // The folders that were expanded in each side's list open again once it is listed (#760).
        for (pane, (path, names)) in tab
            .panes
            .iter()
            .zip(saved.panes.iter().zip(&saved.expanded))
        {
            if !names.is_empty() {
                pane.view
                    .update(cx, |e, _| e.restore_expanded(path.clone(), names));
            }
        }
        Some(tab.id)
    }

    /// Opens the saved workspace `name` in a new window, leaving this window's tabs and layout
    /// untouched.
    pub(crate) fn open_saved_workspace(&self, name: &str, cx: &mut Context<Self>) {
        let saved: Option<SavedWorkspace> = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get(name)
            .cloned();
        let Some((path, session)) = saved.and_then(session_from_saved) else {
            return;
        };
        let services = self.services.clone();
        cx.defer(move |cx| {
            crate::app_windows::open_saved_workspace_window(cx, &services, path, session);
        });
    }

    fn rename_shown_workspace(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        for d in &mut self.groups.decks {
            if d.source.as_deref() == Some(from) {
                d.source = Some(to.to_owned());
                if d.name.as_deref() == Some(from) {
                    d.name = Some(to.to_owned());
                }
            }
        }
        if let Some(shown) = self.saved.shown.as_mut()
            && shown.name.to_lowercase() == from.to_lowercase()
        {
            to.clone_into(&mut shown.name);
            cx.notify();
        }
    }
}

fn rename_shown_workspace_everywhere(
    from: &str,
    to: &str,
    skip: gpui::AnyWindowHandle,
    cx: &mut App,
) {
    for handle in cx.windows() {
        if handle == skip {
            continue;
        }
        if let Some(workspace) = handle.downcast::<Workspace>() {
            let _ = workspace.update(cx, |ws, _, cx| ws.rename_shown_workspace(from, to, cx));
        }
    }
}

/// Builds the session a new window restores for `saved`, along with its first folder.
/// Tabs without a folder (for example from a hand-edited file) are dropped and group/active
/// indices are remapped so `restore_session`'s `reuse_first` matches `tabs[0]`.
fn session_from_saved(saved: SavedWorkspace) -> Option<(PathBuf, crate::settings::Session)> {
    let mut tabs = Vec::with_capacity(saved.tabs.len());
    let mut remap = Vec::with_capacity(saved.tabs.len());
    for tab in saved.tabs {
        if tab.panes.is_empty() {
            remap.push(None);
        } else {
            let next = tabs.len();
            remap.push(Some(next));
            tabs.push(tab);
        }
    }
    let first = tabs.first()?.panes.first()?.clone();
    let active = remap
        .get(saved.active)
        .copied()
        .flatten()
        .unwrap_or_else(|| saved.active.min(tabs.len() - 1));
    let groups = saved.groups.and_then(|groups| {
        let mut remapped_groups = Vec::with_capacity(groups.groups.len());
        for group in groups.groups {
            let group_tabs: Vec<usize> = group
                .tabs
                .into_iter()
                .filter_map(|ix| remap.get(ix).copied().flatten())
                .collect();
            if group_tabs.is_empty() {
                continue;
            }
            let group_active = remap
                .get(group.active)
                .copied()
                .flatten()
                .filter(|ix| group_tabs.contains(ix))
                .unwrap_or(group_tabs[0]);
            remapped_groups.push(super::groups::SessionGroup {
                id: group.id,
                tabs: group_tabs,
                active: group_active,
            });
        }
        let layout = groups
            .layout
            .retain(|id| remapped_groups.iter().any(|group| group.id == id))?;
        layout.is_split().then_some(super::groups::SessionGroups {
            layout,
            groups: remapped_groups,
            synced: groups.synced,
        })
    });
    let workspace = Some(crate::settings::SessionWorkspace {
        name: saved.name,
        tabs: (0..tabs.len()).collect(),
        other: serde_json::Map::new(),
    });
    Some((
        first,
        crate::settings::Session {
            decks: Vec::new(),
            tabs,
            active,
            groups,
            workspace,
            other: serde_json::Map::new(),
        },
    ))
}

fn find_subfolder(
    fs: &dyn arke_core::Fs,
    base: &Path,
    names: &[std::ffi::OsString],
) -> Option<PathBuf> {
    let mut dir = base.to_path_buf();
    for name in names {
        let want = name.to_string_lossy().to_lowercase();
        let found = fs
            .read_dir(&dir)
            .ok()?
            .filter_map(Result::ok)
            .find(|e| e.is_dir_like() && *e.sort_key == *want.as_str())?;
        dir.push(&*found.name);
    }
    Some(dir)
}

/// The saved workspace a window shows (#269): opened from it, or saved as it last.
pub(super) struct ShownWorkspace {
    name: String,
    /// The tabs that came from it (or were saved in it): once they are all closed, the window
    /// no longer shows it.
    tabs: Vec<u64>,
}

impl ShownWorkspace {
    /// The workspace `name` shown by the tabs `tabs` (ids), as the last session left it.
    pub(super) const fn new(name: String, tabs: Vec<u64>) -> Self {
        Self { name, tabs }
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// Whether the tab `id` came from the workspace.
    pub(super) fn has(&self, id: u64) -> bool {
        self.tabs.contains(&id)
    }
}

impl Workspace {
    /// The name of the saved workspace this window shows, while one of its tabs is open and it
    /// is still saved.
    pub(crate) fn shown_workspace_name(&self, cx: &App) -> Option<String> {
        let active = self.tabs.get(self.active)?.id;
        if let Some(d) = self
            .groups
            .decks
            .iter()
            .find(|d| d.source.is_some() && d.layout.contains_tab(active))
        {
            return d.source.clone();
        }
        let shown = self.saved.shown.as_ref()?;
        if !shown.has(active) {
            return None;
        }
        if !self.tabs.iter().any(|t| shown.tabs.contains(&t.id)) {
            return None;
        }
        let store = WorkspaceStore::try_global(cx)?;
        store
            .read(cx)
            .workspaces()
            .get(&shown.name)
            .map(|w| w.name.clone())
    }

    /// The tab list's name for screen readers: "Tabs", then the workspace's name.
    pub(super) fn workspace_label(&self, cx: &mut App) -> Option<gpui::Div> {
        workspace_label_of(self.shown_workspace_name(cx))
    }

    pub(super) fn workspaces_button(ws: gpui::WeakEntity<Self>) -> gpui::Stateful<gpui::Div> {
        crate::components::IconButton::new(
            "open-workspaces",
            Icon::Workspaces,
            t!("workspaces.title").into_owned(),
        )
        .size(crate::components::IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .into_div()
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = ws.update(cx, |this, cx| this.open_workspaces(window, cx));
        })
        .tooltip_below(t!("workspaces.title").into_owned())
    }

    pub(super) fn tabs_label(&self, cx: &App) -> String {
        tabs_label_of(self.shown_workspace_name(cx))
    }

    /// Toggles the title bar's Workspaces dropdown.
    pub(super) fn toggle_workspaces_dropdown(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.saved.dropdown = !self.saved.dropdown;
        cx.notify();
    }

    /// Closes the title bar's Workspaces dropdown if it is open.
    pub(super) fn close_workspaces_dropdown(&mut self, cx: &mut Context<Self>) -> bool {
        if std::mem::take(&mut self.saved.dropdown) {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Title bar Workspaces control: dropdown button anchored on the left of the title bar.
    pub(super) fn title_workspaces_control(&self, cx: &mut Context<Self>) -> AnyElement {
        title_workspaces_control_of(
            cx.entity().downgrade(),
            self.shown_workspace_name(cx),
            self.saved.dropdown,
            Rc::clone(&self.saved.button_bounds),
        )
    }

    /// Floating dropdown menu under the title bar's Workspaces button: lists saved workspaces
    /// (clicking opens one in a new window) and a "New workspace…" action to create/manage them.
    pub(super) fn render_workspaces_dropdown(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.saved.dropdown {
            return None;
        }
        let list: Vec<SavedWorkspace> = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .list()
            .to_vec();
        let count = list.len() + 1;
        let saved_section: AnyElement = if list.is_empty() {
            div()
                .h(theme::h_ctl_md())
                .px(theme::s_12())
                .flex()
                .items_center()
                .text_size(theme::fs_13())
                .text_color(theme::text_subtle())
                .child(t!("workspaces.none").into_owned())
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = list
                .iter()
                .enumerate()
                .map(|(ix, saved)| {
                    let name = saved.name.clone();
                    crate::components::MenuRow::new(("ws-menu-row", ix), saved.name.clone())
                        .selector(format!("ws-menu-row-{ix}"))
                        .icon(Icon::Workspaces)
                        .detail(workspace_detail(saved))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.saved.dropdown = false;
                            this.open_workspace_in_place(&name, window, cx);
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect();
            div()
                .id("workspaces-dropdown-list")
                .max_h(theme::scaled_px(320.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .children(rows)
                .into_any_element()
        };
        let new_row =
            crate::components::MenuRow::new("ws-menu-new", t!("workspaces.new").into_owned())
                .selector("ws-menu-new")
                .icon(Icon::Plus)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.saved.dropdown = false;
                    this.open_workspaces(window, cx);
                }))
                .into_any_element();
        let bounds = self.saved.button_bounds.get();
        let pos = if bounds.size.width > px(0.) {
            point(bounds.left(), bounds.bottom() + theme::s_4())
        } else {
            point(theme::sidebar_width() + theme::s_8(), theme::h_bar())
        };
        let button_bounds = Rc::clone(&self.saved.button_bounds);
        let panel = crate::components::Dropdown::new("workspaces-dropdown", count)
            .label(t!("workspaces.title").into_owned())
            .min_w(theme::scaled_px(240.))
            .max_w(theme::scaled_px(340.))
            .child(saved_section)
            .child(crate::components::dropdown_divider())
            .child(new_row)
            .into_div()
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down_out(cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                if !button_bounds.get().contains(&e.position) && this.saved.dropdown {
                    this.saved.dropdown = false;
                    cx.notify();
                }
            }));
        Some(
            deferred(
                anchored()
                    .position(pos)
                    .snap_to_window_with_margin(theme::s_8())
                    .child(panel),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}

/// Title bar Workspaces dropdown button for `ws`, anchored at the left of the title bar.
pub(super) fn title_workspaces_control_of(
    ws: gpui::WeakEntity<Workspace>,
    name: Option<String>,
    open: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
) -> AnyElement {
    let has_name = name.is_some();
    let label = name.unwrap_or_else(|| t!("workspaces.title").into_owned());
    let button = crate::components::Button::new("open-workspaces", label)
        .variant(crate::components::ButtonVariant::Quiet)
        .size(crate::components::ButtonSize::Small)
        .icon(Icon::Workspaces)
        .key_stop()
        .into_div()
        .relative()
        .a11y_open_close(open, ws.clone(), |this: &mut Workspace, _, cx| {
            this.toggle_workspaces_dropdown(cx);
        })
        .max_w(theme::scaled_px(200.))
        .when(open, |d| {
            d.bg(theme::wash_strong()).text_color(theme::text())
        })
        .child(
            svg()
                .path(Icon::ChevronRight.path())
                .flex_none()
                .size(theme::icon_sm())
                .text_color(if open {
                    theme::text()
                } else {
                    theme::text_subtle()
                })
                .with_transformation(gpui::Transformation::rotate(gpui::radians(
                    std::f32::consts::FRAC_PI_2,
                ))),
        )
        .child(
            canvas(
                move |b, _, _| {
                    bounds.set(b);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = ws.update(cx, Workspace::toggle_workspaces_dropdown);
        })
        .tooltip_below(t!("workspaces.title").into_owned());
    div()
        .flex()
        .flex_none()
        .items_center()
        .when(has_name, |d| {
            d.debug_selector(|| "tabs-workspace".to_owned())
        })
        .child(button)
        .into_any_element()
}

/// Summary text for a saved workspace ("5 tabs, 4 panes" or "2 tabs").
fn workspace_detail(saved: &SavedWorkspace) -> String {
    if let Some(groups) = saved.groups.as_ref().filter(|g| g.layout.is_split()) {
        let panes = groups.layout.groups().len();
        tn!("workspaces.tabs_split", saved.tabs.len(), panes = panes).into_owned()
    } else {
        let panes: usize = saved.tabs.iter().map(|t| t.panes.len()).sum();
        if panes > saved.tabs.len() {
            tn!("workspaces.tabs_split", saved.tabs.len(), panes = panes).into_owned()
        } else {
            tn!("workspaces.tabs", saved.tabs.len()).into_owned()
        }
    }
}

/// The tab list's name for screen readers: "Tabs", then the name of the saved workspace shown.
pub(super) fn workspace_label_of(name: Option<String>) -> Option<gpui::Div> {
    let name = name?;
    Some(
        div()
            .debug_selector(|| "tabs-workspace".to_owned())
            .min_w_0()
            .truncate()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(name),
    )
}

pub(super) fn tabs_label_of(name: Option<String>) -> String {
    let tabs = t!("sidebar.tabs");
    match name {
        Some(name) => crate::a11y::item_label(&tabs, &[name]),
        None => tabs.into_owned(),
    }
}

/// What the panel asks the window to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PanelEvent {
    Open(String),
    /// The open tabs were saved under this name (the panel closes).
    Saved(String),
    /// A saved workspace now holds the open tabs instead of these (the panel closes): the window
    /// offers to undo it (#445).
    Updated(SavedWorkspace),
    /// A saved workspace was renamed (the panel stays open).
    Renamed {
        from: String,
        to: String,
    },
    /// The workspace that was at `ix` in the list was deleted (the panel closes): the window
    /// offers to undo it.
    Deleted {
        ix: usize,
        saved: SavedWorkspace,
    },
    Closed,
}

/// The Workspaces panel: a name field to save the open tabs, then the saved workspaces, each
/// opened with a click and updated with the open tabs, renamed or deleted from its row. It saves
/// and edits the list itself; only opening one, and Undo after updating or deleting one, go back
/// to the window.
pub(crate) struct WorkspacesPanel {
    /// The open tabs when the panel opened (it is modal, so they can't change meanwhile).
    session: crate::settings::Session,
    name: Entity<TextInput>,
    /// The dialog's own focus, which keeps Tab inside it (#795).
    focus: gpui::FocusHandle,
    error: Option<SharedString>,
    /// Row being renamed: its current name and the input.
    renaming: Option<(String, Entity<TextInput>, Subscription)>,
    rename_error: Option<SharedString>,
    /// Closed without a choice, and fading out until the window drops it.
    leaving: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for WorkspacesPanel {}

impl WorkspacesPanel {
    /// `base`: the name offered for the open tabs, made free of the saved ones' names.
    fn new(
        session: crate::settings::Session,
        base: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name =
            cx.new(|cx| TextInput::new(t!("workspaces.name_hint").into_owned(), cx).key_stop());
        // A free name ready to keep or type over.
        let suggested = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .free_name(&clean_name(base));
        name.update(cx, |input, cx| {
            input.set_text(suggested, cx);
            input.select_all_text(cx);
        });
        let focus = name.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let events = cx.subscribe_in(&name, window, |this, _, event, _, cx| match event {
            InputEvent::Confirm => this.save(cx),
            InputEvent::Cancel => this.close(cx),
            InputEvent::Changed => {
                this.error = None;
                cx.notify();
            }
        });
        let mut subscriptions = crate::redraw::follow(crate::redraw::Stores::WORKSPACES, cx);
        subscriptions.push(events);
        Self {
            session,
            name,
            focus: cx.focus_handle(),
            error: None,
            renaming: None,
            rename_error: None,
            leaving: false,
            _subscriptions: subscriptions,
        }
    }

    /// Saves the open tabs under the typed name (replacing a workspace of that name).
    /// Closes the panel without a choice (Esc, a press outside): it fades out.
    fn close(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.leaving, true) {
            cx.emit(PanelEvent::Closed);
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).committed_text();
        let result = WorkspaceStore::global(cx).update(cx, |store, cx| {
            store.update(|w| w.save_session(&name, self.session.clone()), cx)
        });
        match result {
            Ok(name) => cx.emit(PanelEvent::Saved(name)),
            Err(problem) => {
                self.error = Some(problem.to_string().into());
                cx.notify();
            }
        }
    }

    fn start_rename(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextInput::new(String::new(), cx).key_stop());
        input.update(cx, |input, cx| {
            input.set_text(name.clone(), cx);
            input.select_all_text(cx);
        });
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Confirm => this.finish_rename(window, cx),
            InputEvent::Cancel => this.cancel_rename(window, cx),
            InputEvent::Changed => {
                this.rename_error = None;
                cx.notify();
            }
        });
        self.renaming = Some((name, input, events));
        self.rename_error = None;
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((from, input, _)) = self.renaming.as_ref() else {
            return;
        };
        let (from, to) = (from.clone(), input.read(cx).committed_text());
        let result = WorkspaceStore::global(cx)
            .update(cx, |store, cx| store.update(|w| w.rename(&from, &to), cx));
        match result {
            Ok(to) => {
                cx.emit(PanelEvent::Renamed { from, to });
                self.cancel_rename(window, cx);
            }
            Err(problem) => {
                self.rename_error = Some(problem.to_string().into());
                cx.notify();
            }
        }
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = None;
        self.rename_error = None;
        let focus = self.name.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Puts the open tabs in the workspace `name` in place of the tabs it had, keeping its name
    /// and its place in the list (#445). Only when asked: a workspace is a starting point that
    /// stays as saved. Undo is offered on the toast, as for deleting.
    fn update_with_tabs(&mut self, name: &str, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let before = WorkspaceStore::global(cx).update(cx, |store, cx| {
            let before = store.workspaces().get(name).cloned()?;
            store
                .update(|w| w.save_session(&before.name, session), cx)
                .ok()?;
            Some(before)
        });
        if let Some(before) = before {
            cx.emit(PanelEvent::Updated(before));
        }
    }

    /// Deletes the workspace `name`. Undo is offered on the toast, not asked first: it can be
    /// put back as it was.
    fn delete(name: &str, cx: &mut Context<Self>) {
        let taken =
            WorkspaceStore::global(cx).update(cx, |store, cx| store.update(|w| w.take(name), cx));
        if let Some((ix, saved)) = taken {
            cx.emit(PanelEvent::Deleted { ix, saved });
        }
    }

    fn render_row(
        &self,
        ix: usize,
        saved: &SavedWorkspace,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let renaming = self
            .renaming
            .as_ref()
            .filter(|(name, _, _)| *name == saved.name)
            .map(|(_, input, _)| input.clone());
        if let Some(input) = renaming {
            return div()
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .child(field(&input, window, cx))
                .children(self.rename_error.clone().map(crate::components::error_line))
                .into_any_element();
        }
        let group = SharedString::from(format!("ws-row-{ix}"));
        let open = saved.name.clone();
        let update = saved.name.clone();
        let rename = saved.name.clone();
        let delete = saved.name.clone();
        let detail = workspace_detail(saved);
        let spoken = (saved.name.clone(), detail.clone());
        div()
            .id(("ws-row", ix))
            .debug_selector(move || format!("ws-row-{ix}"))
            .a11y_lazy(gpui::Role::ListItem, move || {
                crate::a11y::item_label(&spoken.0, &[&spoken.1])
            })
            .group(group.clone())
            .h(theme::h_row())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .child(
                svg()
                    .path(Icon::Workspaces.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(saved.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(detail),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(theme::s_2())
                    .invisible()
                    .group_hover(group, gpui::Styled::visible)
                    .child(
                        row_button(("ws-update", ix), Icon::Refresh, t!("workspaces.update"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.update_with_tabs(&update, cx);
                            })),
                    )
                    .child(
                        row_button(("ws-rename", ix), Icon::Rename, t!("workspaces.rename"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.start_rename(rename.clone(), window, cx);
                            })),
                    )
                    .child(
                        row_button(("ws-delete", ix), Icon::Trash, t!("workspaces.delete"))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                Self::delete(&delete, cx);
                            })),
                    ),
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(PanelEvent::Open(open.clone()));
            }))
            .into_any_element()
    }
}

/// A text field in the panel, growing with its row.
fn field(input: &Entity<TextInput>, window: &Window, cx: &App) -> impl IntoElement {
    crate::components::field(input, window, cx)
        .flex_1()
        .min_w_0()
}

/// A saved workspace's update, rename and delete buttons: 24 px icon buttons with their tooltip.
fn row_button(
    id: impl Into<gpui::ElementId>,
    icon: Icon,
    tip: impl std::fmt::Display,
) -> crate::components::IconButton {
    let tip = tip.to_string();
    crate::components::IconButton::new(id, icon, tip.clone())
        .size(crate::components::IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .tooltip(crate::workspace::tooltip(tip))
}

impl Render for WorkspacesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        let list: Vec<SavedWorkspace> = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .list()
            .to_vec();
        let typed = clean_name(self.name.read(cx).text());
        let replaces = list
            .iter()
            .any(|w| w.name.to_lowercase() == typed.to_lowercase());
        let rows: Vec<gpui::AnyElement> = list
            .iter()
            .enumerate()
            .map(|(ix, saved)| self.render_row(ix, saved, window, cx))
            .collect();
        let empty = rows.is_empty();
        crate::components::Dialog::new("workspaces-panel", t!("workspaces.title").into_owned())
            .width(crate::components::DialogWidth::Form)
            .message(t!("workspaces.intro").into_owned())
            .leaving(self.leaving.then(|| "workspaces-leave".into()))
            .focus_scope(&self.focus)
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.close(cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(field(&self.name, window, cx))
                    .child(
                        // Beside the name box, at its height.
                        crate::components::Button::new(
                            "workspaces-save",
                            if replaces {
                                t!("workspaces.replace").into_owned()
                            } else {
                                t!("workspaces.save").into_owned()
                            },
                        )
                        .variant(crate::components::ButtonVariant::Primary)
                        .size(crate::components::ButtonSize::Regular)
                        .key_stop()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
                    ),
            )
            // Read out as it appears: a screen reader hears why the name was refused.
            .children(self.error.clone().map(|error| {
                div()
                    .id("workspaces-error")
                    .a11y_live(gpui::Role::Alert, error.clone())
                    .child(crate::components::error_line(error))
            }))
            .child(
                theme::type_panel_label(div().pt(theme::s_4()))
                    .child(t!("workspaces.saved").into_owned()),
            )
            .child(
                div()
                    .id("workspaces-list")
                    .max_h(crate::theme::scaled_px(320.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .when(empty, |d| {
                        d.child(
                            div()
                                .h(theme::h_row())
                                .px(theme::s_8())
                                .flex()
                                .items_center()
                                .text_color(theme::text_subtle())
                                .child(t!("workspaces.none").into_owned()),
                        )
                    })
                    .children(rows),
            )
    }
}

impl Focusable for WorkspacesPanel {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.name.read(cx).focus_handle(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SessionTab;
    use crate::workspace::groups::{Layout, SessionGroup, SessionGroups};

    fn tab(paths: &[&str]) -> SessionTab {
        SessionTab {
            panes: paths.iter().map(PathBuf::from).collect(),
            active_pane: 0,
            ratio: 0.5,
            pinned: false,
            synced: false,
            home: false,
            page: None,
            name: None,
            expanded: Vec::new(),
            other: serde_json::Map::new(),
        }
    }

    #[test]
    fn session_from_saved_drops_empty_tabs_and_remaps_groups() {
        let saved = SavedWorkspace {
            name: "Work".to_owned(),
            tabs: vec![tab(&[]), tab(&[r"C:\a"]), tab(&[r"C:\b"])],
            active: 2,
            groups: Some(SessionGroups {
                layout: Layout::Split {
                    id: 1,
                    horizontal: true,
                    ratio: 0.4,
                    first: Box::new(Layout::Group(0)),
                    second: Box::new(Layout::Group(1)),
                },
                groups: vec![
                    SessionGroup {
                        id: 0,
                        tabs: vec![0, 1],
                        active: 0,
                    },
                    SessionGroup {
                        id: 1,
                        tabs: vec![2],
                        active: 2,
                    },
                ],
                synced: true,
            }),
        };
        let (first, session) = session_from_saved(saved).expect("valid saved workspace");
        assert_eq!(first, PathBuf::from(r"C:\a"));
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.active, 1);
        let groups = session.groups.expect("split groups kept");
        assert!(groups.synced);
        assert_eq!(groups.groups[0].tabs, [0]);
        assert_eq!(groups.groups[0].active, 0);
        assert_eq!(groups.groups[1].tabs, [1]);
        assert_eq!(groups.groups[1].active, 1);
        let ws = session.workspace.expect("workspace name set");
        assert_eq!(ws.name, "Work");
        assert_eq!(ws.tabs, [0, 1]);
    }

    #[test]
    fn session_from_saved_rejects_workspaces_with_no_folders() {
        let empty = SavedWorkspace {
            name: "Empty".to_owned(),
            tabs: vec![tab(&[])],
            active: 0,
            groups: None,
        };
        assert!(session_from_saved(empty).is_none());
    }
}
