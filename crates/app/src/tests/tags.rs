//! GPUI integration tests for 8-color & custom file/folder tags:
//! - Context menu 8-color dot strip toggles tags and `+` opens the custom tag popover.
//! - Custom tag popover lists existing custom tags, creates new named tags, and applies them.
//! - Tagged items render 12px color dots in the file list.
//! - Sidebar Tags section shows built-ins + custom tags below, supports reordering, collapses/hides,
//!   and opens the aggregated Tags page.
//! - Tags page filters across directories by built-in and custom tag pills, and reveals files.

use gpui::{Bounds, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, point, px};

use super::*;
use crate::explorer::{GoBack, MenuEntryForTest};
use crate::settings::{SettingsStore, SidebarSection};
use crate::tags::{TagColor, TagStore};

fn refresh(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    let id: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(id).is_some()
}

fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let id: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn click(cx: &mut VisualTestContext, at: gpui::Point<Pixels>) {
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    cx.run_until_parked();
    refresh(cx);
}

fn setup_tagged_workspace(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        fixture_path!("work"),
        vec![dir("sub"), file("alpha.txt", 10), file("beta.md", 20)],
    );
    fs.insert_dir(fixture_path!("work", "sub"), vec![file("gamma.rs", 30)]);
    let (ws, cx) = setup_workspace(cx, fs, fixture_path!("work"));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(fixture_path!("work")));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    refresh(cx);
    (ws, cx)
}

#[gpui::test]
fn context_menu_tags_and_untags_files_and_shows_dots(cx: &mut TestAppContext) {
    let (ws, cx) = setup_tagged_workspace(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let alpha = PathBuf::from(fixture_path!("work", "alpha.txt"));

    let row = view.update(cx, |v, _| {
        let b = v.list_bounds_for_test();
        point(b.left() + px(60.), b.top() + v.row_height() * 1.5)
    });
    click(cx, row);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_context_menu(row, window, cx));
    });
    refresh(cx);

    let labels = view.update(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .map_or_default(|m| m.labels_at(0))
    });
    assert!(
        labels
            .iter()
            .any(|l| l == &format!("({})", t!("tag.title"))),
        "context menu includes the tags row: {labels:?}"
    );

    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::ToggleTag(0), window, cx);
        });
    });
    refresh(cx);

    let tags = cx.update(|_, cx| TagStore::global(cx).read(cx).index().tag_ids_of(&alpha));
    assert_eq!(tags, vec!["red".to_owned()]);
    assert!(drawn(cx, "tag-dots"), "tagged file draws its color dot");
    assert!(drawn(cx, "tag-dot-red"), "red dot is drawn");

    // Add a custom cyan tag and verify both dots appear.
    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| {
            store.create_tag("Review", TagColor::Cyan, cx).unwrap()
        })
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_context_menu(row, window, cx));
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::ToggleTag(1), window, cx);
        });
    });
    refresh(cx);
    assert!(drawn(cx, "tag-dot-red") && drawn(cx, "tag-dot-cyan"));

    // Toggle Red and Cyan again to remove both tags; dots disappear.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_context_menu(row, window, cx));
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::ToggleTag(0), window, cx);
        });
        view.update(cx, |v, cx| v.open_context_menu(row, window, cx));
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::ToggleTag(1), window, cx);
        });
    });
    refresh(cx);
    assert!(cx.update(|_, cx| {
        TagStore::global(cx)
            .read(cx)
            .index()
            .tag_ids_of(&alpha)
            .is_empty()
    }));
    assert!(!drawn(cx, "tag-dots"), "dots disappear once cleared");

    // The most recently added tag shares red's color, but owns a distinct menu action.
    let other = cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |s, cx| {
            s.create_tag("Priority", TagColor::Red, cx).unwrap().id
        })
    });
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_context_menu(row, window, cx));
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::ToggleTag(2), window, cx);
        });
    });
    assert_eq!(
        cx.update(|_, cx| TagStore::global(cx).read(cx).index().tag_ids_of(&alpha)),
        [other]
    );
}

#[gpui::test]
fn custom_tag_popover_creates_applies_and_lists_after_red(cx: &mut TestAppContext) {
    let (ws, cx) = setup_tagged_workspace(cx);
    assert!(!drawn(cx, "sidebar-tag-gray"));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    let alpha = PathBuf::from(fixture_path!("work", "alpha.txt"));

    let row = view.update(cx, |v, _| {
        let b = v.list_bounds_for_test();
        point(b.left() + px(60.), b.top() + v.row_height() * 1.5)
    });
    click(cx, row);

    // Open the custom tag popover via context menu `+`.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.open_context_menu(row, window, cx));
        view.update(cx, |v, cx| {
            v.run_menu_command(MenuCommand::OpenTagPopover, window, cx);
        });
    });
    refresh(cx);
    assert!(drawn(cx, "tag-popover"), "custom tag popover opened");

    let popover = ws
        .update(cx, |ws, _| ws.tag_popover_for_test())
        .expect("popover entity exists");

    // Type "test", pick Cyan color, and submit -> creates custom tag and applies it to alpha.txt.
    cx.update(|_, cx| {
        popover.update(cx, |p, cx| {
            p.set_color_for_test(TagColor::Cyan, cx);
            p.set_query_for_test("test", cx);
        });
    });
    refresh(cx);
    assert!(drawn(cx, "tag-pop-create"), "create row shown for new name");

    cx.update(|_, cx| {
        popover.update(cx, super::super::tag_popover::TagPopover::submit_for_test);
    });
    refresh(cx);

    // Custom tags follow the initial red tag.
    assert!(
        drawn(cx, "tag-pop-row:test"),
        "new custom tag listed in popover"
    );
    assert!(
        drawn(cx, "sidebar-tag-custom-test"),
        "custom tag shown in sidebar"
    );
    assert!(
        bounds(cx, "sidebar-tag-custom-test").top()
            > bounds(cx, "sidebar-tag-red").bottom() - px(1.),
        "custom tag sits below red"
    );
    let dots = cx.update(|_, cx| TagStore::global(cx).read(cx).dots_of(&alpha));
    assert_eq!(dots, vec![(TagColor::Cyan, "test".to_owned())]);
}

#[gpui::test]
fn sidebar_tags_section_opens_aggregated_page_and_filters_across_folders(cx: &mut TestAppContext) {
    let (ws, cx) = setup_tagged_workspace(cx);
    let alpha = PathBuf::from(fixture_path!("work", "alpha.txt"));
    let gamma = PathBuf::from(fixture_path!("work", "sub", "gamma.rs"));
    let beta = PathBuf::from(fixture_path!("work", "beta.md"));

    let custom_id = cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |store, cx| {
            store.toggle(&[(alpha.clone(), false), (gamma.clone(), false)], "red", cx);
            let def = store.create_tag("Urgent", TagColor::Orange, cx).unwrap();
            store.toggle(&[(beta.clone(), false)], &def.id, cx);
            def.id
        })
    });
    refresh(cx);

    assert!(drawn(cx, "tags-header"), "Tags section heading is drawn");
    assert!(drawn(cx, "sidebar-tag-red"), "Red tag row is drawn");
    assert!(
        drawn(cx, "sidebar-tag-custom-Urgent"),
        "Custom tag row is drawn"
    );

    // Click Red in the sidebar -> opens Red tag view inside Explorer directly.
    let at = bounds(cx, "sidebar-tag-red").center();
    click(cx, at);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(
        view.read_with(cx, |v, _| v.in_tag_view()),
        "Explorer entered tag view"
    );
    assert!(drawn(cx, "crumb-tag"), "tag crumb shown in path bar");
    let red_paths = view.read_with(cx, |v, _| v.visible_tag_paths_for_test());
    assert_eq!(red_paths.len(), 2, "shows red items across both folders");
    assert!(red_paths.contains(&alpha) && red_paths.contains(&gamma));

    // Click custom "Urgent" in the sidebar -> switches filter to Urgent and shows only beta.md.
    let urgent_row = bounds(cx, "sidebar-tag-custom-Urgent").center();
    click(cx, urgent_row);
    let urgent_paths = view.read_with(cx, |v, _| v.visible_tag_paths_for_test());
    assert_eq!(urgent_paths, vec![beta]);
    assert_eq!(
        view.read_with(cx, |v, _| v.active_tag_view().map(str::to_owned)),
        Some(custom_id)
    );

    // Switch to "All tags" -> shows all 3 tagged items.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tags_for_test(None, window, cx);
    });
    refresh(cx);
    let all_paths = view.read_with(cx, |v, _| v.visible_tag_paths_for_test());
    assert_eq!(all_paths.len(), 3);

    // Navigating Back steps through the tag history back to Urgent -> Red -> original folder.
    view.update_in(cx, |v, window, cx| v.go_back(&GoBack, window, cx));
    refresh(cx);
    assert!(view.read_with(cx, |v, _| v.in_tag_view()));
    assert_eq!(
        view.read_with(cx, |v, _| v.visible_tag_paths_for_test().len()),
        1
    );

    view.update_in(cx, |v, window, cx| v.go_back(&GoBack, window, cx));
    refresh(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.active_tag_view().map(str::to_owned)),
        Some("red".to_owned())
    );

    view.update_in(cx, |v, window, cx| v.go_back(&GoBack, window, cx));
    refresh(cx);
    assert!(
        !view.read_with(cx, |v, _| v.in_tag_view()),
        "Back returned to C:\\work"
    );
}

#[gpui::test]
fn sidebar_tags_section_collapses_and_hides(cx: &mut TestAppContext) {
    let (_ws, cx) = setup_tagged_workspace(cx);
    assert!(drawn(cx, "tags-header") && drawn(cx, "sidebar-tag-red"));

    // Collapse Tags section by clicking its header.
    let header = bounds(cx, "tags-header").center();
    click(cx, header);
    assert!(cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .is_collapsed(SidebarSection::Tags)
    }));
    assert!(!drawn(cx, "sidebar-tag-red"), "tag rows fold away");

    // Expand again.
    let header = bounds(cx, "tags-header").center();
    click(cx, header);
    assert!(drawn(cx, "sidebar-tag-red"), "tag rows return");

    // Hide Tags section via settings.
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.set_hidden(SidebarSection::Tags, true), cx);
        });
    });
    refresh(cx);
    assert!(!drawn(cx, "tags-header") && !drawn(cx, "sidebar-tag-red"));
}

#[gpui::test]
fn tags_view_reveals_item_in_parent_folder_and_back_returns(cx: &mut TestAppContext) {
    let (ws, cx) = setup_tagged_workspace(cx);
    let gamma = PathBuf::from(fixture_path!("work", "sub", "gamma.rs"));
    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |s, cx| {
            s.toggle(&[(gamma.clone(), false)], "red", cx);
        });
    });
    refresh(cx);

    ws.update_in(cx, |ws, window, cx| {
        ws.open_tags_for_test(Some("red".to_owned()), window, cx);
    });
    refresh(cx);
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_eq!(
        view.read_with(cx, |v, _| v.visible_tag_paths_for_test()),
        vec![gamma.clone()]
    );

    // Double-clicking the Location cell navigates to C:\work\sub and selects gamma.rs.
    let loc = bounds(cx, &format!("location:{}", gamma.display())).center();
    cx.simulate_event(MouseDownEvent {
        position: loc,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: loc,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();
    wait_until(
        cx,
        &view,
        "navigated to sub",
        loaded(fixture_path!("work", "sub")),
    );
    refresh(cx);
    assert!(!view.read_with(cx, |v, _| v.in_tag_view()), "left tag view");
    assert!(view.read_with(cx, |v, _| v.selection.contains("gamma.rs")));

    // Back returns right back to the Purple tag view.
    view.update_in(cx, |v, window, cx| v.go_back(&GoBack, window, cx));
    refresh(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.active_tag_view().map(str::to_owned)),
        Some("red".to_owned())
    );
}

#[gpui::test]
fn tags_view_uses_native_explorer_context_menu(cx: &mut TestAppContext) {
    let (ws, cx) = setup_tagged_workspace(cx);
    let alpha = PathBuf::from(fixture_path!("work", "alpha.txt"));

    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |s, cx| {
            s.create_tag("Later", TagColor::Orange, cx).unwrap();
            s.toggle(&[(alpha.clone(), false)], "red", cx);
        });
    });
    refresh(cx);

    ws.update_in(cx, |ws, window, cx| {
        ws.open_tags_for_test(Some("red".to_owned()), window, cx);
    });
    refresh(cx);

    // Right-click alpha.txt inside the tag view -> opens Explorer's full context menu.
    let row_pos = bounds(cx, "name:alpha.txt").center();
    cx.simulate_mouse_down(row_pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row_pos, MouseButton::Right, Modifiers::none());
    refresh(cx);

    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(
        view.read_with(cx, |v, _| v.context_menu.open.is_some()),
        "native Explorer context menu opened in tag view"
    );

    // Trigger ToggleTag(Orange) via Explorer's context menu command.
    view.update_in(cx, |v, window, cx| {
        v.run_menu_command(MenuCommand::ToggleTag(1), window, cx);
    });
    refresh(cx);

    let dots = cx.update(|_, cx| TagStore::global(cx).read(cx).dots_of(&alpha));
    assert_eq!(dots.len(), 2, "alpha.txt now carries Red and Orange");
    assert!(dots.iter().any(|(c, _)| *c == TagColor::Orange));

    // Removing Red via ToggleTag(Red) updates the Red tag view live (alpha.txt leaves the list).
    cx.simulate_mouse_down(row_pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row_pos, MouseButton::Right, Modifiers::none());
    refresh(cx);
    view.update_in(cx, |v, window, cx| {
        v.run_menu_command(MenuCommand::ToggleTag(0), window, cx);
    });
    refresh(cx);
    assert!(
        view.read_with(cx, |v, _| v.visible_tag_paths_for_test().is_empty()),
        "removing Red tag updates the active Red tag view immediately"
    );
}

#[gpui::test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end test covering regular folder, tag menu order, Ctrl+click new tab, and plain click"
)]
fn open_containing_folder_menu_item_works_and_ctrl_opens_new_tab(cx: &mut TestAppContext) {
    let (ws, cx) = setup_tagged_workspace(cx);
    let gamma = PathBuf::from(fixture_path!("work", "sub", "gamma.rs"));

    cx.update(|_, cx| {
        TagStore::global(cx).update(cx, |s, cx| {
            s.toggle(&[(gamma.clone(), false)], "red", cx);
        });
    });
    refresh(cx);

    let view = ws.update(cx, |ws, _| ws.active_view().clone());

    // 1. In a regular folder, "Open containing folder" is NOT offered.
    let alpha_pos = bounds(cx, "name:alpha.txt").center();
    cx.simulate_mouse_down(alpha_pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(alpha_pos, MouseButton::Right, Modifiers::none());
    refresh(cx);
    let has_in_folder = view.read_with(cx, |v, _| {
        v.context_menu
            .open
            .as_ref()
            .expect("menu open")
            .entries
            .iter()
            .any(|e| {
                matches!(
                    e,
                    MenuEntryForTest::Item(item)
                        if item.command == MenuCommand::OpenContainingFolder
                )
            })
    });
    assert!(!has_in_folder, "not shown in regular folder view");
    cx.simulate_keystrokes("escape");
    refresh(cx);

    // 2. In a multi-folder tag/search view, "Open containing folder" appears right above RevealInExplorer.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tags_for_test(Some("red".to_owned()), window, cx);
    });
    refresh(cx);
    let gamma_pos = bounds(cx, "name:gamma.rs").center();
    cx.simulate_mouse_down(gamma_pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(gamma_pos, MouseButton::Right, Modifiers::none());
    refresh(cx);
    let (open_ix, reveal_ix) = view.read_with(cx, |v, _| {
        let entries = &v.context_menu.open.as_ref().expect("menu open").entries;
        let open = entries.iter().position(|e| {
            matches!(
                e,
                MenuEntryForTest::Item(item) if item.command == MenuCommand::OpenContainingFolder
            )
        });
        let reveal = entries.iter().position(|e| {
            matches!(
                e,
                MenuEntryForTest::Item(item) if item.command == MenuCommand::RevealInExplorer
            )
        });
        (open, reveal)
    });
    assert_eq!(
        open_ix.map(|i| i + 1),
        reveal_ix,
        "OpenContainingFolder sits directly above RevealInExplorer: open={open_ix:?} reveal={reveal_ix:?}"
    );

    // 3. Ctrl+click (OpenContainingFolderInNewTab) keeps the Cyan tag tab and opens C:\work\sub in a new tab.
    let tabs_before = ws.read_with(cx, |ws, _| ws.tab_views().count());
    view.update_in(cx, |v, window, cx| {
        v.run_menu_command(MenuCommand::OpenContainingFolderInNewTab, window, cx);
    });
    cx.run_until_parked();
    let new_view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(
        cx,
        &new_view,
        "new tab loaded sub",
        loaded(fixture_path!("work", "sub")),
    );
    refresh(cx);
    let tabs_after = ws.read_with(cx, |ws, _| ws.tab_views().count());
    assert_eq!(
        tabs_after,
        tabs_before + 1,
        "opened containing folder in a new tab"
    );
    assert!(
        new_view.read_with(cx, |v, _| v.selection.contains("gamma.rs")),
        "gamma.rs is selected in the new tab"
    );
    assert!(
        view.read_with(cx, |v, _| v.in_tag_view()),
        "original tag tab stayed on the tag view"
    );

    // 4. Plain click (OpenContainingFolder) navigates the active tab directly to C:\work\sub and selects gamma.rs.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tags_for_test(Some("red".to_owned()), window, cx);
    });
    refresh(cx);
    let gamma_pos = bounds(cx, "name:gamma.rs").center();
    cx.simulate_mouse_down(gamma_pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(gamma_pos, MouseButton::Right, Modifiers::none());
    refresh(cx);
    new_view.update_in(cx, |v, window, cx| {
        v.run_menu_command(MenuCommand::OpenContainingFolder, window, cx);
    });
    cx.run_until_parked();
    wait_until(
        cx,
        &new_view,
        "current tab navigated to sub",
        loaded(fixture_path!("work", "sub")),
    );
    refresh(cx);
    assert!(!new_view.read_with(cx, |v, _| v.in_tag_view()));
    assert!(new_view.read_with(cx, |v, _| v.selection.contains("gamma.rs")));
}
