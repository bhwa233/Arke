//! Floating "Add / Manage Tags" popover (triggered by `+` on the context menu's color strip or
//! on the sidebar Tags section header).
//!
//! - Auto-focused input box filters existing tags and lets the user create a new custom tag with
//!   any of the 8 preset colors.
//! - When the input is empty, all existing custom tags are listed for one-click toggling; typing
//!   filters across both custom and built-in tags.
//! - Clicking a tag toggles it on the current targets while keeping the popover open; `Esc` or
//!   clicking outside closes it.

use std::path::PathBuf;

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    SharedString, Subscription, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::tags::{TagColor, TagDef, TagStore, clean_name};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TagPopoverEvent {
    Close,
}

pub(crate) struct TagPopover {
    focus: FocusHandle,
    input: Entity<TextInput>,
    targets: Vec<(PathBuf, bool)>,
    color: TagColor,
    editing: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<TagPopoverEvent> for TagPopover {}

impl Focusable for TagPopover {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl TagPopover {
    pub(crate) fn new(
        targets: Vec<(PathBuf, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let input = cx.new(|cx| TextInput::new(t!("tag.search_or_create").into_owned(), cx));
        let input_focus = input.read(cx).focus_handle(cx);
        let store = TagStore::global(cx);
        let subscriptions = [
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Confirm => this.submit(cx),
                    InputEvent::Cancel => cx.emit(TagPopoverEvent::Close),
                    InputEvent::Changed => cx.notify(),
                },
            ),
        ];
        window.focus(&input_focus, cx);
        Self {
            focus,
            input,
            targets,
            color: TagColor::Red,
            editing: None,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn pick_color(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(tag) = TagStore::global(cx).read(cx).index().def(&id) {
            self.color = tag.color;
            self.editing = Some(id);
            cx.notify();
        }
    }

    fn query(&self, cx: &App) -> String {
        clean_name(&self.input.read(cx).committed_text())
    }

    /// Enter in the box: if the typed name matches an existing tag exactly, toggles it on targets;
    /// otherwise creates a new custom tag with the selected color and applies it to targets.
    fn submit(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if self.editing.is_some() || query.is_empty() {
            cx.emit(TagPopoverEvent::Close);
            return;
        }
        let existing_id = {
            let store = TagStore::global(cx).read(cx);
            let lower = query.to_lowercase();
            store
                .index()
                .defs()
                .iter()
                .find(|d| d.display_name().to_lowercase() == lower)
                .map(|d| d.id.clone())
        };
        if let Some(id) = existing_id {
            if !self.targets.is_empty() {
                let targets = self.targets.clone();
                TagStore::global(cx).update(cx, |s, cx| {
                    s.toggle(&targets, &id, cx);
                });
            }
            self.input.update(cx, |i, cx| i.set_text(String::new(), cx));
            cx.notify();
            return;
        }
        self.create_and_apply(&query, cx);
    }

    fn create_and_apply(&mut self, name: &str, cx: &mut Context<Self>) {
        let color = self.color;
        let created = TagStore::global(cx).update(cx, |s, cx| s.create_tag(name, color, cx));
        if let Some(def) = created {
            if !self.targets.is_empty() {
                let targets = self.targets.clone();
                TagStore::global(cx).update(cx, |s, cx| {
                    s.toggle(&targets, &def.id, cx);
                });
            }
            self.input.update(cx, |i, cx| i.set_text(String::new(), cx));
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn set_query_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.set_text(text.to_owned(), cx));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_color_for_test(&mut self, color: TagColor, cx: &mut Context<Self>) {
        self.color = color;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn submit_for_test(&mut self, cx: &mut Context<Self>) {
        self.submit(cx);
    }
}

impl Render for TagPopover {
    #[expect(
        clippy::too_many_lines,
        reason = "the popover is one vertical card (header, input, tag rows, color picker, create row)"
    )]
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.query(cx);
        let lower = query.to_lowercase();
        let has_targets = !self.targets.is_empty();
        let paths: Vec<PathBuf> = self.targets.iter().map(|(p, _)| p.clone()).collect();

        let (listed, selection, can_create) = {
            let store = TagStore::global(cx).read(cx);
            let index = store.index();
            let listed: Vec<TagDef> = index
                .defs()
                .iter()
                .filter(|d| {
                    self.editing.is_none() && d.display_name().to_lowercase().contains(&lower)
                })
                .cloned()
                .collect();
            let selection = index.selection_state(&paths);
            let can_create = self.editing.is_none() && !query.is_empty() && !index.has_name(&query);
            (listed, selection, can_create)
        };

        let tag_rows: Vec<_> = listed
            .into_iter()
            .enumerate()
            .map(|(ix, def)| {
                let id = def.id.clone();
                let name = def.display_name();
                let fill = def.color.color();
                let is_all = has_targets && selection.all.contains(&id);
                let is_some = has_targets && !is_all && selection.some.contains(&id);
                let targets = self.targets.clone();
                div()
                    .id(("tag-pop-row", ix))
                    .debug_selector({
                        let name = name.clone();
                        move || format!("tag-pop-row:{name}")
                    })
                    .a11y(gpui::Role::Button, SharedString::from(name.clone()))
                    .h(theme::h_row())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(has_targets, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(theme::wash_strong()))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                TagStore::global(cx)
                                    .update(cx, |s, cx| s.toggle(&targets, &id, cx));
                            }))
                    })
                    .child(
                        div()
                            .size(theme::tag_swatch())
                            .flex_none()
                            .rounded(theme::R_FULL)
                            .bg(fill),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(is_all, |d| {
                        d.child(
                            svg()
                                .path(Icon::Check.path())
                                .size(theme::icon())
                                .flex_none()
                                .text_color(theme::text()),
                        )
                    })
                    .when(is_some, |d| {
                        d.child(
                            div()
                                .size(theme::s_6())
                                .flex_none()
                                .rounded(theme::R_FULL)
                                .bg(theme::text_subtle()),
                        )
                    })
            })
            .collect();

        let chosen_color = self.color;
        let color_dots = TagColor::ALL.into_iter().map(|color| {
            let fill = color.color();
            let active = color == chosen_color;
            div()
                .id(("tag-pop-color", color.index()))
                .debug_selector(move || format!("tag-pop-color-{}", color.key()))
                .a11y(gpui::Role::Button, SharedString::from(color.label()))
                .size(theme::tag_swatch_hit())
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::R_FULL)
                .cursor_pointer()
                .hover(|s| s.bg(theme::wash_strong()))
                .tooltip(crate::workspace::tooltip(color.label()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(id) = &this.editing {
                        TagStore::global(cx).update(cx, |s, cx| s.recolor_tag(id, color, cx));
                        cx.emit(TagPopoverEvent::Close);
                        return;
                    }
                    this.color = color;
                    cx.notify();
                }))
                .child(
                    div()
                        .size(theme::tag_swatch())
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::R_FULL)
                        .bg(fill)
                        .when(active, |d| {
                            d.child(
                                svg()
                                    .path(Icon::Check.path())
                                    .size(theme::icon_sm())
                                    .text_color(theme::on_tag(fill)),
                            )
                        }),
                )
        });

        let create_row = can_create.then(|| {
            let query_click = query.clone();
            let label = t!("tag.create_named", name = query.as_str()).into_owned();
            div()
                .id("tag-pop-create")
                .debug_selector(|| "tag-pop-create".to_owned())
                .a11y(gpui::Role::Button, SharedString::from(label.clone()))
                .h(theme::h_row() + theme::s_4())
                .px(theme::s_8())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .rounded(theme::r_8())
                .bg(theme::signal_wash())
                .cursor_pointer()
                .hover(|s| s.bg(theme::wash_strong()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.create_and_apply(&query_click, cx);
                }))
                .child(
                    div()
                        .size(theme::tag_swatch())
                        .flex_none()
                        .rounded(theme::R_FULL)
                        .bg(chosen_color.color()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(theme::FW_STRONG)
                        .child(label),
                )
        });

        let clear_row = (has_targets && selection.any_tagged).then(|| {
            let paths = paths.clone();
            let clear_label = t!("tag.clear_all").into_owned();
            div()
                .id("tag-pop-clear")
                .debug_selector(|| "tag-pop-clear".to_owned())
                .a11y(gpui::Role::Button, SharedString::from(clear_label.clone()))
                .h(theme::h_ctl_sm())
                .px(theme::s_8())
                .flex()
                .items_center()
                .gap(theme::s_6())
                .rounded(theme::r_8())
                .cursor_pointer()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    TagStore::global(cx).update(cx, |s, cx| {
                        s.clear_paths(&paths, cx);
                    });
                }))
                .child(svg().path(Icon::Close.path()).size(theme::icon_sm()))
                .child(clear_label)
        });

        let heading = if self.editing.is_some() {
            t!("tag.recolor")
        } else {
            t!("tag.add_new")
        }
        .into_owned();
        div()
            .id("tag-popover")
            .debug_selector(|| "tag-popover".to_owned())
            .a11y(gpui::Role::Dialog, SharedString::from(heading.clone()))
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .w(theme::tag_popover_w())
            .p(theme::s_12())
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .border_1()
            .border_color(theme::line())
            .shadow(theme::elev_3())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(heading),
            )
            .when(self.editing.is_none(), |d| {
                d.child(
                    div()
                        .h(theme::h_ctl())
                        .px(theme::s_8())
                        .flex()
                        .items_center()
                        .rounded(theme::r_8())
                        .bg(theme::wash_strong())
                        .border_1()
                        .border_color(theme::line_strong())
                        .child(self.input.clone()),
                )
            })
            .when(!tag_rows.is_empty(), |d| {
                d.child(
                    div()
                        .id("tag-pop-list")
                        .max_h(theme::scaled_px(180.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .children(tag_rows),
                )
            })
            .child(div().h(px(1.)).bg(theme::line()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .children(color_dots),
            )
            .children(create_row)
            .children(clear_row)
    }
}
