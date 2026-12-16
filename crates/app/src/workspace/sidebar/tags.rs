//! Sidebar Tags section: collapsible heading with `+`, drag-reorderable tag rows with FLIP slides,
//! inline rename box, and row context menu.

use std::rc::Rc;

use gpui::{
    AnyElement, ClickEvent, Context, DragMoveEvent, Entity, Focusable as _, MouseButton,
    MouseDownEvent, SharedString, Subscription, Window, div, prelude::*,
};
use rust_i18n::t;

use super::sections::{section_id, section_rule};
use super::{Sidebar, SidebarAction, SidebarEvent};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{IconButton, IconButtonSize};
use crate::settings::SidebarSection;
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};
use crate::workspace::{TooltipBelowExt as _, Workspace};

/// A tag being renamed in place in the sidebar.
pub(in crate::workspace) struct TagRename {
    id: String,
    input: Entity<TextInput>,
    _subscriptions: [Subscription; 2],
}

/// Drag payload when reordering a tag row in the sidebar.
#[derive(Clone)]
struct DraggedTag {
    id: String,
    label: SharedString,
    color: crate::tags::TagColor,
}

/// Floating preview drawn under the pointer while dragging a sidebar tag row.
struct TagDragPreview {
    label: SharedString,
    color: crate::tags::TagColor,
}

impl Render for TagDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(theme::h_row_side())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .border_1()
            .border_color(theme::line())
            .shadow(theme::elev_3())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .size(theme::tag_dot_lg())
                    .flex_none()
                    .rounded(theme::R_FULL)
                    .bg(self.color.color()),
            )
            .child(self.label.clone())
    }
}

/// Button next to the Tags header: opens the "Add new tag" popover.
fn add_tag_button(cx: &mut Context<Sidebar>) -> impl IntoElement + use<> {
    IconButton::new(
        "sidebar-add-tag",
        Icon::Plus,
        t!("tag.add_new").into_owned(),
    )
    .size(IconButtonSize::Compact)
    .icon_color(theme::text_subtle())
    .into_div()
    .on_click(cx.listener(|_, e: &ClickEvent, _, cx| {
        cx.emit(SidebarEvent::Action(SidebarAction::AddCustomTag(
            e.position(),
        )));
    }))
    .tooltip_below(t!("tag.add_new"))
}

impl Sidebar {
    /// Tags section: collapsible heading (with `+` to add custom tags) and all tags in user order
    /// (freely drag-reorderable with smooth FLIP slides).
    #[expect(
        clippy::too_many_lines,
        reason = "renders the Tags heading, drag-reorderable rows, inline rename box and row menu"
    )]
    pub(super) fn render_tags(
        &self,
        collapsed: bool,
        out: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        if !out.is_empty() {
            out.push(section_rule(section_id(SidebarSection::Tags).0));
        }
        let add_btn = add_tag_button(cx).into_any_element();
        out.push(
            self.section_header(SidebarSection::Tags, collapsed, vec![add_btn], cx)
                .into_any_element(),
        );
        let dragging_tag = cx.has_active_drag();
        self.tag_reorder.frame(dragging_tag);
        if collapsed {
            return;
        }
        let start = out.len();
        let (defs, counts) = {
            let store = crate::tags::TagStore::global(cx).read(cx);
            (store.index().defs().to_vec(), store.index().counts())
        };
        let active_tag = self.props.active_tag.as_deref();
        for (ix, def) in defs.into_iter().enumerate() {
            let id = def.id.clone();
            let id_click = id.clone();
            let id_mid = id.clone();
            let id_menu = id.clone();
            let id_drag = id.clone();
            let id_move = id.clone();
            let count = counts.get(&id).copied().unwrap_or(0);
            let label = def.display_name();
            let menu_label = label.clone();
            let builtin = def.builtin;
            let selected = active_tag == Some(id.as_str());
            let dot = def.color.color();
            let lifted = self.tag_reorder.is_lifted(&id);
            let rename_input = self
                .tag_rename
                .as_ref()
                .filter(|r| r.id == id)
                .map(|r| r.input.clone());
            let drag_payload = DraggedTag {
                id: id_drag,
                label: SharedString::from(label.clone()),
                color: def.color,
            };
            let reorder_lift = Rc::clone(&self.tag_reorder);
            let reorder_move = Rc::clone(&self.tag_reorder);
            let reorder_drop = Rc::clone(&self.tag_reorder);
            let row = div()
                .id(("sidebar-tag", ix))
                .debug_selector({
                    let sel = if builtin {
                        format!("sidebar-tag-{}", def.color.key())
                    } else {
                        format!("sidebar-tag-custom-{label}")
                    };
                    move || sel
                })
                .a11y(gpui::Role::Button, SharedString::from(label.clone()))
                .h(theme::h_row_side())
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_8())
                .pl(theme::s_12())
                .pr(theme::s_8())
                .rounded(theme::r_8())
                .cursor_pointer()
                .when(selected, |d| {
                    d.bg(theme::signal_wash()).font_weight(theme::FW_STRONG)
                })
                .when(!selected, |d| d.hover(|s| s.bg(theme::wash())))
                .child(
                    div()
                        .size(theme::icon())
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .size(theme::tag_dot_lg())
                                .rounded(theme::R_FULL)
                                .bg(dot),
                        ),
                )
                .child(match rename_input {
                    Some(input) => crate::place_names::rename_box(input),
                    None => div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(label)
                        .into_any_element(),
                })
                .when(count > 0, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(arke_core::format::format_count(count)),
                    )
                })
                .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                    this.open_tags(Some(id_click.clone()), e.modifiers().control, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    self.on_window(move |this, _: &MouseDownEvent, window, cx| {
                        this.open_tags(Some(id_mid.clone()), true, window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                        let mut items = vec![
                            (
                                t!("menu.open_in_new_tab").into_owned().into(),
                                SidebarAction::OpenTagsInNewTab(Some(id_menu.clone())),
                            ),
                            (
                                t!("tag.all_tags").into_owned().into(),
                                SidebarAction::OpenTags(None),
                            ),
                            (
                                t!("menu.rename").into_owned().into(),
                                SidebarAction::RenameTag(id_menu.clone()),
                            ),
                            (
                                t!("tag.recolor").into_owned().into(),
                                SidebarAction::RecolorTag(id_menu.clone(), e.position),
                            ),
                        ];
                        if count > 0 {
                            items.push((
                                t!("tag.clear_color", color = menu_label.as_str())
                                    .into_owned()
                                    .into(),
                                SidebarAction::ClearTag(id_menu.clone()),
                            ));
                        }
                        items.push((
                            t!("tag.delete_tag").into_owned().into(),
                            SidebarAction::DeleteTag(id_menu.clone()),
                        ));
                        this.open_sidebar_menu(e.position, items, cx);
                    }),
                );
            let row = crate::reorder::draggable(row, lifted)
                .on_drag(drag_payload, move |drag, grab, _, cx| {
                    reorder_lift.lift(drag.id.clone(), grab);
                    cx.new(|_| TagDragPreview {
                        label: drag.label.clone(),
                        color: drag.color,
                    })
                })
                .on_drag_move(move |e: &DragMoveEvent<DraggedTag>, _, cx| {
                    let dragged = e.drag(cx);
                    if dragged.id == id_move || !e.bounds.contains(&e.event.position) {
                        return;
                    }
                    let dragged_id = dragged.id.clone();
                    let (from, to) = {
                        let store = crate::tags::TagStore::global(cx).read(cx);
                        let defs = store.index().defs();
                        (
                            defs.iter().position(|d| d.id == dragged_id),
                            defs.iter().position(|d| d.id == id_move),
                        )
                    };
                    let (Some(from), Some(to)) = (from, to) else {
                        return;
                    };
                    let (y, middle) = (e.event.position.y, e.bounds.center().y);
                    let past = (to > from && y >= middle) || (to < from && y <= middle);
                    if !past {
                        return;
                    }
                    reorder_move.moving();
                    crate::tags::TagStore::global(cx).update(cx, |s, cx| {
                        s.move_tag(&dragged_id, &id_move, cx);
                    });
                });
            let slot = div()
                .id(("sidebar-tag-slot", ix))
                .flex()
                .flex_col()
                .child(self.tag_reorder.item(id, row.into_any_element()))
                .on_drop(move |drag: &DraggedTag, window, _| {
                    reorder_drop.settle(drag.id.clone(), window.mouse_position(), 1.);
                });
            out.push(slot.into_any_element());
        }
        self.drop_in(SidebarSection::Tags, out, start);
    }
}

impl Workspace {
    pub(super) fn start_tag_rename(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = crate::tags::TagStore::global(cx)
            .read(cx)
            .index()
            .def(id)
            .map(crate::tags::TagDef::display_name)
        else {
            return;
        };
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text(text, cx);
            input.select_all_text(cx);
            input
        });
        let focus = input.read(cx).focus_handle(cx);
        let subscriptions =
            [
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Confirm => this.commit_tag_rename(window, cx),
                        InputEvent::Cancel => this.cancel_tag_rename(window, cx),
                        InputEvent::Changed => {}
                    }
                }),
                cx.on_blur(&focus, window, |this, window, cx| {
                    this.commit_tag_rename(window, cx);
                }),
            ];
        let id = id.to_owned();
        self.sidebar.update(cx, |s, _| {
            s.tag_rename = Some(TagRename {
                id,
                input,
                _subscriptions: subscriptions,
            });
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_tag_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.sidebar.update(cx, |s, _| s.tag_rename.take()) else {
            return;
        };
        let typed = rename.input.read(cx).committed_text();
        crate::tags::TagStore::global(cx).update(cx, |s, cx| {
            s.rename_tag(&rename.id, &typed, cx);
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    fn cancel_tag_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .sidebar
            .update(cx, |s, _| s.tag_rename.take().is_some())
        {
            self.focus_active(window, cx);
            cx.notify();
        }
    }
}
