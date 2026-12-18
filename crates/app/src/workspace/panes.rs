//! Dual pane: splitting a tab and merging two, the panes' layout, and drawing the area under the
//! title row with the divider between the panes and their shared preview.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{AnyElement, Context, MouseDownEvent, MouseMoveEvent, Window, div, prelude::*, px};

use super::{Tab, Workspace};
use crate::explorer::PaneInfo;
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// Minimum width of each side in dual pane.
fn pane_min() -> gpui::Pixels {
    crate::theme::scaled_px(420.)
}

/// A split tab put together by dragging a tab onto another (`merge_tabs`): what the dragged tab
/// had of its own, so closing the split gives both tabs back (#1300).
pub(super) struct Merged {
    /// The dragged tab's id and its side.
    id: u64,
    side: gpui::EntityId,
    pinned: bool,
    name: Option<String>,
    /// The split tab took its pin from the dragged tab.
    carried: bool,
}

impl Merged {
    /// The split tab was pinned or unpinned since: that is the choice for the tab left after
    /// closing the split, and the dragged tab comes back without a pin.
    pub(super) fn repinned(&mut self) {
        self.pinned = false;
        self.name = None;
        self.carried = false;
    }
}

impl Workspace {
    /// Splits a tab into two panes, opening `path` on the right as the active side. In a pinned
    /// tab that side isn't pinned: it opens on the tab's own folder, so kept there it could never
    /// show another one (#1366).
    pub(crate) fn split(
        &mut self,
        tab_ix: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_ix).is_none_or(Tab::is_split) {
            return;
        }
        let mut pane = self.make_pane(path, None, Instant::now(), window, cx);
        self.split_cue.0 = Some(pane.view.entity_id());
        self.split_cue.1.fire();
        let tab = &mut self.tabs[tab_ix];
        tab.hold_all();
        pane.free = tab.pinned;
        tab.panes.push(pane);
        tab.active_pane = 1;
        tab.ratio = 0.5;
        self.active = tab_ix;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Unsplits, keeping `keep` and closing the other side, as closing a tab does: Ctrl+Shift+T
    /// brings it back as a tab of its own. Splitting and unsplitting over and over doesn't pile
    /// up tabs (#796). A split put together from two tabs comes apart into them instead (#1300).
    pub(super) fn unsplit(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix).filter(|t| t.is_split()) else {
            return;
        };
        if tab.merged.is_some() {
            self.take_apart(tab_ix, keep, window, cx);
            return;
        }
        self.close_pane(tab_ix, 1 - keep.min(1), window, cx);
    }

    /// Splits tab `tab_ix`, put together from two tabs (`merge_tabs`), into them again: the side
    /// that came from the dragged tab is that tab once more, right after this one, with its id,
    /// pin and name. Side `keep` is the one shown after.
    fn take_apart(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = &mut self.tabs[tab_ix];
        let Some(merged) = tab.merged.take() else {
            return;
        };
        let Some(side) = tab
            .panes
            .iter()
            .position(|p| p.view.entity_id() == merged.side)
        else {
            return;
        };
        let shown = tab.panes[keep.min(1)].view.entity_id();
        let mut pane = tab.panes.remove(side);
        pane.free = false;
        tab.active_pane = 0;
        tab.synced = false;
        if tab.compare.take().is_some() {
            for half in [&tab.panes[0], &pane] {
                half.view.update(cx, |e, cx| e.set_compare(None, cx));
            }
        }
        if merged.carried {
            tab.pinned = false;
            tab.name = None;
        }
        let mut back = Tab::new(pane);
        back.id = merged.id;
        back.pinned = merged.pinned;
        back.name = merged.name;
        // A new tab takes its share again.
        self.release_tab_widths();
        self.tabs.insert(tab_ix + 1, back);
        self.keep_pins_first();
        self.active = self
            .tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == shown))
            .unwrap_or(0);
        self.sync_locks(cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Before paint, gives each pane its layout info (split, active, the other side's folder).
    pub(super) fn sync_panes(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.groups.layout.is_split() {
            self.sync_group_panes(window, cx);
            return;
        }
        let tab = &self.tabs[self.active];
        let split = tab.is_split();
        // A side showing Home (#1031) has no folder in sight to preview or to send items to.
        let home = |i: usize| {
            tab.panes
                .get(i)
                .is_some_and(|p| self.home_of(p.view.entity_id()).is_some())
        };
        // Split view shows one preview for the tab, at its right end, following the active side.
        // A side in the column view previews in its own last column instead, so none is drawn
        // then: it would only say so, in a panel taking room from the columns (#806).
        let active = tab.view().read(cx);
        let shared = if split
            && !home(tab.active_pane)
            && active.display.preview_pane
            && !active.columns_active()
        {
            let mins = [0, 1].map(|i| tab.panes[i].view.read(cx).bare_list_width());
            let wants = [0, 1].map(|i| tab.panes[i].view.read(cx).comfy_list_width());
            crate::explorer::shared_preview(
                self.last_viewport_width,
                self.panes_width_hint(),
                tab.ratio,
                mins,
                wants,
                crate::prefs::preview_width(),
            )
        } else {
            None
        };
        let reserve = shared.map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let paths: Vec<Option<PathBuf>> = tab
            .panes
            .iter()
            .map(|p| p.view.read(cx).current_path().map(Path::to_path_buf))
            .collect();
        let can_split = if split {
            [false; 4]
        } else {
            super::groups::DIRECTIONS
                .map(|d| self.can_split_group(super::groups::FIRST_GROUP, d, window))
        };
        let can_move = if split {
            [false; 4]
        } else {
            super::groups::DIRECTIONS
                .map(|d| self.can_move_group(super::groups::FIRST_GROUP, d, window))
        };
        let can_move_to_window =
            !split && self.can_open_group_in_new_window(super::groups::FIRST_GROUP, cx);
        let last = tab.panes.len() - 1;
        for (i, pane) in tab.panes.iter().enumerate() {
            let info = PaneInfo {
                deck_accent: None,
                group_count: 1,
                split,
                active: i == tab.active_pane,
                peer: if split && !home(1 - i.min(1)) {
                    paths[1 - i.min(1)].clone()
                } else {
                    None
                },
                synced: split && tab.synced && !tab.pinned,
                syncable: split && !tab.pinned,
                comparing: split && tab.compare.is_some(),
                pair_toggles: split && i == last,
                share: match (split, i) {
                    (false, _) => 1.,
                    (true, 0) => tab.ratio,
                    (true, _) => 1. - tab.ratio,
                },
                reserve,
                trailing: shared.is_some() && i == last,
                preview_host: shared.filter(|_| i == tab.active_pane),
                can_split,
                can_move,
                has_neighbor: [false; 4],
                can_move_to_window,
            };
            pane.view.update(cx, |e, cx| e.set_pane_info(info, cx));
        }
        self.shared_preview = shared;
    }

    /// The divider between the panes moved: they share what the tab's preview leaves at that
    /// ratio, each keeping at least `pane_min()` so the top bar and columns don't get crushed.
    fn drag_pane_gutter(&mut self, x: gpui::Pixels, window: &Window, cx: &mut Context<Self>) {
        let reserve = self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let width =
            window.viewport_size().width - theme::sidebar_width() - theme::paper_gap() - reserve;
        let ratio = (x - theme::sidebar_width()) / width;
        let min = (pane_min() / width).min(0.5);
        self.tabs[self.active].ratio = ratio.clamp(min, 1. - min);
        cx.notify();
    }

    /// The title row (search box, window buttons) over the tab's panes. The active pane draws it,
    /// with its own search box; it spans both panes of a split, so splitting doesn't move it.
    /// With the tabs in the title bar the window draws the title row (`title_bar.rs`), and the
    /// search is in each pane's path box.
    /// A side showing Home has Home's title row while it is the active one (#1031).
    pub(super) fn render_panes(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.groups.layout.is_split() {
            return self.render_groups(window, cx);
        }
        let home_row = self.home_title_row(window, cx);
        let title_row = home_row.or_else(|| {
            if Self::tabs_in_title(cx) {
                return None;
            }
            let view = self.active_view().clone();
            let title = self.title_layout.clone();
            let lead = self.title_workspaces_control(cx);
            let row = view.update(cx, |e, cx| {
                e.render_title_row(&title, Some(lead), window, cx)
            });
            // Without the sidebar's column (`theme::sidebar_gone`), the row starts with what its
            // top row had: the mark and Settings.
            if !theme::sidebar_gone() {
                return Some(row);
            }
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(Self::window_lead(cx))
                    .child(div().flex_1().min_w_0().child(row))
                    .into_any_element(),
            )
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(title_row)
            .children(self.tab_strip_under_bar(window, cx))
            .child(self.render_pane_area(window, cx))
            .into_any_element()
    }

    fn render_pane_area(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[self.active];
        // While the layout editor is open a split tab shows both panes, the other one faded
        // (`edit_layout.rs`): one pane bar is arranged for both, and both draw it.
        if !tab.is_split() {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(tab.view().clone())
                .into_any_element();
        }
        // Flush hairline divider inside the unified paper: 1 px resting line with an 8 px hit
        // area centered on it that lights up to 2 px on hover/drag.
        let gap = theme::paper_gap();
        let hairline = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(1.))
            .bg(theme::line());
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(-theme::s_4())
            .w(theme::s_8())
            .occlude();
        let line = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(theme::s_4() - px(1.))
            .w(px(2.));
        let handle = Splitter::new("pane-gutter", gpui::CursorStyle::ResizeColumn)
            .dragging(self.dividers.panes)
            .on_start(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.dividers.panes = true;
                cx.notify();
            }))
            // Double click resets to 50/50.
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.tabs[this.active].ratio = 0.5;
                cx.notify();
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                this.drag_pane_gutter(e.position.x, window, cx);
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if std::mem::take(&mut this.dividers.panes) {
                    cx.notify();
                }
            }))
            .render(hit, line);
        // The divider's ratio applies to what the shared preview leaves. The right pane's box runs
        // on under the preview, and the preview sits on top of it.
        let reserve = self
            .shared_preview
            .map_or(px(0.), crate::explorer::SharedPreview::reserve);
        let left_w = (self.panes_width_hint() - gap - reserve).max(px(0.)) * tab.ratio;
        let gutter = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(left_w)
            .w(px(0.))
            .child(hairline)
            .child(handle);
        let shared = self.shared_preview.and_then(|shared| {
            let host = tab.view().clone();
            let preview = host.update(cx, |e, cx| e.render_shared_preview(window, cx))?;
            Some(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(shared.width)
                    .child(preview),
            )
        });
        // A side showing Home draws it in its place; the other side stays (#1031).
        let left = self
            .render_home_side(0, window, cx)
            .unwrap_or_else(|| tab.panes[0].view.clone().into_any_element());
        let right = self
            .render_home_side(1, window, cx)
            .unwrap_or_else(|| tab.panes[1].view.clone().into_any_element());
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .mr(gap)
            .mb(gap)
            .rounded(theme::r_paper())
            .bg(theme::paper())
            .shadow(theme::elev_2())
            .overflow_hidden()
            .children(crate::explorer::backdrop_layer())
            .child(div().h_full().w(left_w).flex_none().child(left))
            .child(gutter)
            .child(self.render_split_right(tab, right, window))
            .children(shared)
            .into_any_element()
    }

    /// The right pane of a split tab, `right` drawn. Just split, it slides in from the right as
    /// it fades in, already laid out (the left pane has its new width at once) and taking clicks.
    fn render_split_right(&self, tab: &Tab, right: AnyElement, window: &Window) -> gpui::Div {
        let id = tab.panes[1].view.entity_id();
        let pane = div().h_full().flex_1().min_w_0().child(right);
        if self.split_cue.0 == Some(id) {
            let ease = crate::motion::ease_out;
            self.split_cue
                .1
                .slide(pane, window, ease, crate::motion::SLIDE_LG, 0.)
        } else {
            pane
        }
    }

    /// Content area width (right of the sidebar), from the last painted viewport width.
    pub(super) fn panes_width_hint(&self) -> gpui::Pixels {
        self.last_viewport_width - theme::sidebar_width()
    }
}
