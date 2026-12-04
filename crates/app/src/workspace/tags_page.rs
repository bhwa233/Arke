//! Tag navigation & custom-tag popover host in Workspace: opens tag views directly inside
//! [`Explorer`] tabs (reusing its list, menus, preview, toolbar, and history) and hosts the
//! floating "Add new tag" popover.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Entity, MouseButton, MouseDownEvent, Pixels, Point, Subscription,
    Window, anchored, deferred, div, point, prelude::*,
};

use super::Workspace;
use crate::tag_popover::{TagPopover, TagPopoverEvent};
use crate::tags::TagStore;
use crate::theme;

/// Open floating "Add new tag" popover anchored in the window.
pub(super) struct TagPopoverHost {
    pub(super) view: Entity<TagPopover>,
    at: Point<Pixels>,
    _events: Subscription,
}

impl Workspace {
    /// Whether the active tab is currently showing a tag view (not covered by another page).
    pub(super) fn tags_open(&self, cx: &App) -> bool {
        !self.page_shown() && self.active_view().read(cx).in_tag_view()
    }

    /// Specific tag id currently shown in the active tab, if any.
    pub(super) fn active_tag_filter(&self, cx: &App) -> Option<String> {
        if self.page_shown() {
            return None;
        }
        self.active_view()
            .read(cx)
            .active_tag_view()
            .map(str::to_owned)
    }

    /// Opens the floating "Add new tag" popover anchored near `at`.
    pub(super) fn open_tag_popover(
        &mut self,
        at: Point<Pixels>,
        targets: Vec<(PathBuf, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        let view = cx.new(|cx| TagPopover::new(targets, window, cx));
        let events = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &TagPopoverEvent, window, cx| match event {
                TagPopoverEvent::Close => this.close_tag_popover(window, cx),
            },
        );
        self.tag_popover = Some(TagPopoverHost {
            view,
            at,
            _events: events,
        });
        cx.notify();
    }

    /// Closes the floating "Add new tag" popover and restores focus.
    pub(super) fn close_tag_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tag_popover.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    /// Renders the floating "Add new tag" popover over the workspace when open.
    pub(super) fn render_tag_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let host = self.tag_popover.as_ref()?;
        let at = host.at;
        let view = host.view.clone();
        Some(
            div()
                .id("tag-popover-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.close_tag_popover(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.close_tag_popover(window, cx);
                    }),
                )
                .child(
                    deferred(
                        anchored()
                            .position(point(at.x, at.y))
                            .snap_to_window_with_margin(theme::s_8())
                            .child(view),
                    )
                    .with_priority(3),
                )
                .into_any_element(),
        )
    }

    /// Navigates to a tag view (`None` = all tags, `Some(id)` = one tag) inside the active
    /// [`Explorer`] tab, or in a new tab when `new_tab` is true or the active tab is pinned.
    pub(super) fn open_tags(
        &mut self,
        tag_id: Option<String>,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open_new = new_tab || self.tabs.get(self.active).is_some_and(|t| t.pinned);
        if open_new {
            self.open_page_tab(window, cx);
        } else {
            self.clear_pages_here();
        }
        let view = self.active_view().clone();
        let stepped = view.update(cx, |e, cx| {
            e.open_tag(tag_id, arke_core::NavKind::New, open_new, cx)
        });
        if stepped {
            self.note_navigation(view.entity_id(), cx);
        }
        self.recheck_tags(cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(super) fn recheck_tags(&self, cx: &mut Context<Self>) {
        let fs = std::sync::Arc::clone(&self.services.fs);
        TagStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
    }

    #[cfg(test)]
    pub(crate) fn tag_popover_for_test(&self) -> Option<Entity<TagPopover>> {
        self.tag_popover.as_ref().map(|h| h.view.clone())
    }

    #[cfg(test)]
    pub(crate) fn open_tags_for_test(
        &mut self,
        tag_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tags(tag_id, false, window, cx);
    }
}
