//! Column view: ancestors | parent | current folder | preview.
//!
//! - Left column lists the parent folder with the current folder marked; clicking another folder
//!   goes there. At a drive root, which has no parent, it lists the computer's drives instead
//!   (#523): the drives of the sidebar's This PC, the current one marked.
//! - Middle column is the current folder (names only); Left goes up, Right enters a folder.
//! - Right column shows the preview without opening the preview pane.
//!
//! The parent has its own [`DirService`], like an expanded folder of the Details tree: listed off
//! the UI thread with the tab's sort and hidden-items setting, then watched, so items copied or
//! moved into it, or changed by other programs, show up (#524). It is listed again only when the
//! parent changes (moving among the folders it lists costs nothing), on F5 and when hidden items
//! are toggled, and its watch stops once the parent changes or the column view is left. A listing
//! that fails says why in the column and is tried again on the next navigation or F5.
//!
//! Directory columns share one width. Drag a divider to resize them or double-click to fit the
//! names in that column. The preview is sized independently.

use std::ops::Range;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::filetype::FileKind;
use arke_core::{DeltaOutcome, DirModel, DirService, Entry, IoEvent, NavKind, service};
use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, MouseDownEvent, Pixels, ScrollStrategy,
    SharedString, UniformListScrollHandle, Window, div, prelude::*, px, svg, uniform_list,
};
use rust_i18n::t;

use super::drop_policy::Role;
use super::view::cells::listed_visual;
use super::{
    AppEvent, DragPreview, DraggedFiles, DropPlace, Explorer, Look, TakesDrops as _, ViewMode,
    layout,
};
use crate::assets::Icon;
use crate::media::MediaKey;
use crate::prefs::ViewColumn;
use crate::settings::KeepsUnknownKeys;
use crate::shell::{Place, PlaceKind};
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// Default width of the left (parent) column
pub(super) fn parent_w() -> gpui::Pixels {
    crate::theme::scaled_px(240.)
}
/// Fitting measures at most this many names, the longest by character count: enough to find the
/// widest one without shaping every name of a huge folder.
const FIT_CANDIDATES: usize = 256;

/// Tells a parent listing's events apart from an earlier one's.
static NEXT_LISTING: AtomicU64 = AtomicU64::new(0);

/// What the parent column lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParentLevel {
    /// The current folder's parent (for a share root, its server's shares).
    Folder(PathBuf),
    /// The computer's drives: the current folder is a drive root (#523).
    Drives,
}

pub(crate) struct ParentColumn {
    pub(crate) level: ParentLevel,
    /// The parent folder's live listing (`None` for the drives, which are the sidebar's places).
    listing: Option<ParentListing>,
    pub(crate) scroll: UniformListScrollHandle,
}

/// The parent folder, listed and watched (#524). Dropping it stops the watch.
struct ParentListing {
    id: u64,
    service: DirService,
    model: DirModel,
    /// The current folder has been scrolled into view.
    placed: bool,
    failed: Option<ParentFailure>,
}

/// Why the parent folder couldn't be listed.
struct ParentFailure {
    reason: String,
    /// The current folder then: the parent is listed again once it changes.
    from: Option<PathBuf>,
}

/// `C:\`: a drive's root, which has no parent folder.
pub(super) fn is_drive_root(path: &Path) -> bool {
    let mut parts = path.components();
    let disk = match parts.next() {
        Some(Component::Prefix(p)) => matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        _ => false,
    };
    disk && parts.next() == Some(Component::RootDir) && parts.next().is_none()
}

/// What the parent column lists for the folder `here`: its parent (a share root's is its
/// server, listed as its shares), or the drives for a drive root, which has none.
fn parent_level(here: &Path) -> Option<ParentLevel> {
    match arke_core::path::parent(here) {
        Some(parent) => Some(ParentLevel::Folder(parent)),
        None => is_drive_root(here).then_some(ParentLevel::Drives),
    }
}

/// The visible path, scroll positions and directory divider being dragged.
pub(super) struct ColumnView {
    ancestors: Vec<ParentColumn>,
    pub(super) horizontal: gpui::ScrollHandle,
    path: Option<PathBuf>,
    geometry: Option<(Pixels, Pixels)>,
    /// Left column (the parent folder).
    parent: Option<ParentColumn>,
    /// A column was dragged but its width is not saved yet (saved on release).
    resized: Option<ViewColumn>,
    /// Pressed on a divider: which column, where (x), and the column's width then (until
    /// released).
    pub(super) drag: Option<(ViewColumn, Pixels, Pixels)>,
}

impl ColumnView {
    pub(super) fn new() -> Self {
        Self {
            ancestors: Vec::new(),
            horizontal: gpui::ScrollHandle::new(),
            path: None,
            geometry: None,
            parent: None,
            resized: None,
            drag: None,
        }
    }

    /// Drops the parent's column, and its watch with it.
    pub(super) fn close_parent(&mut self) {
        self.ancestors.clear();
        self.path = None;
        self.geometry = None;
        self.parent = None;
    }
}

impl Explorer {
    /// In the column view (not showing search results). Its preview is its own last column, so
    /// a split tab draws no shared preview for this side (#806).
    pub(crate) fn columns_active(&self) -> bool {
        self.view_mode == ViewMode::Columns && !self.search.mode
    }

    pub(super) fn column_lists_folder(&self, folder: &Path) -> bool {
        let Some(parent) = folder.parent() else {
            return false;
        };
        self.column_view
            .ancestors
            .iter()
            .chain(&self.column_view.parent)
            .any(|column| matches!(&column.level, ParentLevel::Folder(dir) if super::same_folder(dir, parent)))
    }

    /// Move the visible rows and their scroll handle together when a column changes roles.
    pub(super) fn transfer_column_scroll(&mut self, target: &Path) -> bool {
        if let Some(column) = self
            .column_view
            .ancestors
            .iter()
            .chain(&self.column_view.parent)
            .find(
                |c| matches!(&c.level, ParentLevel::Folder(dir) if super::same_folder(dir, target)),
            )
        {
            self.scroll = column.scroll.clone();
            return true;
        }
        if let Some(model) = &self.model
            && self.column_view.path.as_ref() == Some(&model.path)
            && arke_core::path::parent(target).as_ref() == Some(&model.path)
        {
            let mut listing = self.list_parent(model.path.clone());
            listing
                .model
                .set_snapshot(Arc::clone(&model.entries), model.sorted_by, model.complete);
            listing.placed = true;
            self.column_view
                .ancestors
                .extend(self.column_view.parent.take());
            self.column_view.parent = Some(ParentColumn {
                level: ParentLevel::Folder(model.path.clone()),
                listing: Some(listing),
                scroll: std::mem::replace(&mut self.scroll, UniformListScrollHandle::new()),
            });
        }
        false
    }

    /// Called on every render: in column view, list the parent after a folder change. Nothing to
    /// do while it stays the parent.
    pub(super) fn sync_parent_column(&mut self) {
        if self.view_mode != ViewMode::Columns {
            // Left the column view: the parent's watch goes with it.
            self.column_view.close_parent();
            return;
        }
        if self.search.mode {
            return;
        }
        let Some(level) = self.current_path().and_then(parent_level) else {
            self.column_view.close_parent();
            return;
        };
        let moved = self.column_view.path.as_deref() != self.current_path();
        if moved {
            self.column_view.path = self.current_path().map(Path::to_path_buf);
            // Keep the initial parent as the left edge while navigating below it.
            let mut previous = std::mem::take(&mut self.column_view.ancestors);
            previous.extend(self.column_view.parent.take());
            let mut dirs = Vec::new();
            if let (Some(first), ParentLevel::Folder(dir)) = (previous.first(), &level) {
                let mut next = arke_core::path::parent(dir);
                while let Some(path) = next {
                    next = arke_core::path::parent(&path);
                    dirs.push(ParentLevel::Folder(path));
                    if dirs.last() == Some(&first.level) {
                        break;
                    }
                }
                if first.level == ParentLevel::Drives
                    && is_drive_root(dir.ancestors().last().unwrap_or(dir))
                {
                    dirs.push(ParentLevel::Drives);
                }
                if dirs.last() != Some(&first.level) {
                    dirs.clear();
                }
            }
            for key in dirs.into_iter().rev() {
                if let Some(ix) = previous.iter().position(|c| c.level == key) {
                    self.column_view.ancestors.push(previous.swap_remove(ix));
                } else if let ParentLevel::Folder(dir) = &key {
                    let listing = self.list_parent(dir.clone());
                    self.column_view.ancestors.push(ParentColumn {
                        level: key,
                        listing: Some(listing),
                        scroll: UniformListScrollHandle::new(),
                    });
                }
            }
            self.column_view.parent = previous.into_iter().find(|c| c.level == level);
        }
        let width = self.parent_column_drawn();
        let room = self.measured.pane_width - self.paper_margin_right();
        // Reveal only the overflow, and leave manual scrolling alone between layout changes.
        if moved
            || (self.column_view.drag.is_none() && self.column_view.geometry != Some((room, width)))
        {
            self.column_view.geometry = Some((room, width));
            let overflow = (self.ancestor_width() + width * 2. - room).max(px(0.));
            self.column_view
                .horizontal
                .set_offset(gpui::point(-overflow, px(0.)));
        }
        if self
            .column_view
            .parent
            .as_ref()
            .is_some_and(|c| c.level == level)
        {
            // Couldn't be listed: try again once the user went to another folder.
            let moved = self
                .column_view
                .parent
                .as_ref()
                .and_then(|c| c.listing.as_ref())
                .and_then(|l| l.failed.as_ref())
                .is_some_and(|f| f.from.as_deref() != self.current_path());
            if moved {
                self.parent_relist();
            }
            return;
        }
        let scroll = UniformListScrollHandle::new();
        let listing = match &level {
            ParentLevel::Folder(dir) => Some(self.list_parent(dir.clone())),
            ParentLevel::Drives => {
                let here = self.current_path();
                let current = self
                    .column_drives()
                    .position(|d| here.is_some_and(|h| super::same_folder(&d.path, h)));
                if let Some(ix) = current {
                    scroll.scroll_to_item(ix, ScrollStrategy::Center);
                }
                None
            }
        };
        // Replacing the column drops the previous parent's service, which stops its watch.
        self.column_view.parent = Some(ParentColumn {
            level,
            listing,
            scroll,
        });
    }

    /// Starts listing and watching `dir` for the parent column.
    fn list_parent(&self, dir: PathBuf) -> ParentListing {
        let id = NEXT_LISTING.fetch_add(1, Ordering::Relaxed);
        let tx = self.events_tx.clone();
        let mut service = DirService::new(
            Arc::clone(&self.services.fs),
            Arc::new(move |event| {
                let _ = tx.send(AppEvent::ParentIo { column: id, event });
            }),
        );
        if let Some(probe) = self.services.shell.net_probe() {
            service = service.with_probe(probe);
        }
        // Sorted like the middle column (folders first, case-insensitive natural order, current
        // sort column).
        let generation = service.navigate(dir.clone(), self.tree_list_options());
        ParentListing {
            id,
            service,
            model: DirModel::new(dir, generation, self.sort),
            placed: false,
            failed: None,
        }
    }

    /// The parent folder's listing, when the column lists one.
    fn parent_listings_mut(&mut self) -> impl Iterator<Item = &mut ParentListing> {
        self.column_view
            .ancestors
            .iter_mut()
            .chain(&mut self.column_view.parent)
            .filter_map(|c| c.listing.as_mut())
    }

    /// F5, hidden items toggled, or a failed listing retried: list the parent folder again (what
    /// it shows stays until the new listing arrives).
    pub(super) fn parent_relist(&mut self) {
        let opts = self.tree_list_options();
        for listing in self.parent_listings_mut() {
            listing.failed = None;
            listing.model.generation = listing
                .service
                .navigate(listing.model.path.clone(), opts.clone());
        }
    }

    /// The sort changed: the parent column follows.
    pub(super) fn parent_resort(&mut self) {
        let spec = self.sort;
        let opts = self.tree_list_options();
        for listing in self.parent_listings_mut() {
            let model = &mut listing.model;
            if model.sorted_by == spec {
                continue;
            }
            if model.entries.len() <= super::tree::INLINE_RESORT_MAX {
                let sorted = service::resort(&model.entries, spec);
                model.replace_sorted(Arc::new(sorted), spec);
            } else {
                model.generation = listing.service.navigate(model.path.clone(), opts.clone());
            }
        }
    }

    /// A listing, change or failure for the parent column's folder.
    pub(super) fn handle_parent_io(&mut self, id: u64, event: IoEvent, cx: &mut Context<Self>) {
        let opts = self.tree_list_options();
        let here = self.current_path().map(Path::to_path_buf);
        let Some(column) = self
            .column_view
            .ancestors
            .iter_mut()
            .chain(&mut self.column_view.parent)
            .find(|c| c.listing.as_ref().is_some_and(|l| l.id == id))
        else {
            return;
        };
        let Some(listing) = column.listing.as_mut() else {
            return;
        };
        let here_name = here
            .as_deref()
            .and_then(|path| path.strip_prefix(&listing.model.path).ok())
            .and_then(|p| p.iter().next())
            .map(|n| n.to_string_lossy().into_owned());
        let current = listing.service.current_gen();
        let relist = match event {
            IoEvent::Listing {
                generation,
                entries,
                sorted_by,
                complete,
                ..
            } if generation == current => {
                listing.failed = None;
                let outcome = listing.model.set_snapshot(entries, sorted_by, complete);
                if !listing.placed
                    && let Some(ix) = here_name.and_then(|name| listing.model.index_of(&name))
                {
                    column.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                    listing.placed = true;
                }
                outcome == DeltaOutcome::NeedsRescan
            }
            IoEvent::Delta { generation, delta } if generation == current => {
                listing.model.apply_delta(delta) == DeltaOutcome::NeedsRescan
            }
            IoEvent::NeedsRescan { generation } if generation == current => true,
            IoEvent::ListFailed {
                generation,
                path,
                error,
                ..
            } if generation == current => {
                log::warn!("parent column: listing {} failed: {error}", path.display());
                listing.failed = Some(ParentFailure {
                    reason: error,
                    from: here,
                });
                false
            }
            // Stale: an earlier listing of this folder.
            _ => return,
        };
        if relist {
            listing.model.generation = listing.service.navigate(listing.model.path.clone(), opts);
        }
        // A listing requested before the sort last changed arrives in the old order.
        self.parent_resort();
        cx.notify();
    }

    /// The drives the column lists at a drive root: the ones under This PC, mapped network
    /// drives included (each is a drive root too).
    fn column_drives(&self) -> impl Iterator<Item = &Place> {
        self.places
            .iter()
            .filter(|p| matches!(p.kind, PlaceKind::Drive { .. }))
    }

    /// Asks for the side column's icons (queued after the middle column's) and returns the ones
    /// already loaded.
    fn side_images(
        &mut self,
        keys: &[Option<MediaKey>],
        cx: &mut Context<Self>,
    ) -> Vec<Option<Arc<gpui::RenderImage>>> {
        let view = cx.entity_id();
        let wanted: Vec<MediaKey> = keys.iter().flatten().cloned().collect();
        self.media.update(cx, |m, cx| m.want_side(view, wanted, cx));
        let media = self.media.read(cx);
        keys.iter()
            .map(|k| k.as_ref().and_then(|k| media.get(k)))
            .collect()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one row's look, hover, drop target and drag, read top to bottom"
    )]
    fn render_parent_rows(
        &mut self,
        depth: usize,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(column) = self
            .column_view
            .ancestors
            .get(depth)
            .or(self.column_view.parent.as_ref())
        else {
            return Vec::new();
        };
        let Some(listing) = &column.listing else {
            return self.render_drive_rows(range, window, cx);
        };
        let entries = Arc::clone(&listing.model.entries);
        let dir = listing.model.path.clone();
        let here = self.current_path().map(Path::to_path_buf);
        let shares = super::view::cells::lists_shares(Some(&dir));
        // System icons for .exe/.lnk/.ico like the middle column, loaded after it so they don't
        // compete.
        let images: Vec<Option<Arc<gpui::RenderImage>>> = if self.media_ok(&dir, cx) {
            let icon_px =
                crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
            let keys: Vec<Option<MediaKey>> = range
                .clone()
                .map(|ix| {
                    entries
                        .get(ix)
                        .and_then(|e| MediaKey::for_entry(&dir, e, false))
                        .map(|k| k.with_icon_px(icon_px))
                })
                .collect();
            self.side_images(&keys, cx)
        } else {
            Vec::new()
        };
        let known = self.known_folders(Some(&dir), &entries, range.clone(), cx);
        let show_ext = self.display.show_extensions;
        let width = self.parent_column_drawn();
        let parent_row_h = self.row_height();
        let me = cx.entity();
        let start = range.start;
        // Items cut from the parent stay faded here after going into a folder beside them, as
        // in the list.
        let immediate = depth == self.column_view.ancestors.len();
        let faded = self.parent_cut_flags(&entries, &dir, range.clone(), cx);
        range
            .filter_map(|ix| entries.get(ix).map(|e| (ix, e)))
            .map(|(ix, entry)| {
                let path = dir.join(&*entry.name);
                let current = here.as_deref().is_some_and(|p| p.starts_with(&path));
                let is_cut = faded.get(ix - start).copied().unwrap_or(false);
                let is_dir = entry.is_dir_like();
                let arrow = Self::column_row_tail_shown(entry);
                let name: Arc<str> = Arc::clone(&entry.name);
                let parent = dir.clone();
                let shown = super::view::cells::shown_name(entry, show_ext);
                let cut = name_width(window, &shown) > width - self.column_row_chrome(arrow);
                let drop_to = is_dir.then(|| path.clone());
                let group: SharedString = format!("column-{depth}-{ix}").into();
                div()
                    .id(("parent-col", ix))
                    .debug_selector(move || if immediate { format!("parent-row-{ix}") } else { format!("ancestor-{depth}-row-{ix}") })
                    // Its item drags like a list row's (#525).
                    .when(immediate, |row| row.on_drag(
                        DraggedFiles::from_parent_column(me.downgrade(), ix),
                        |dragged, grab, _, cx| {
                            let preview = DragPreview::start(dragged, grab, cx);
                            cx.new(|_| preview)
                        },
                    ))
                    .when(cut, |d| {
                        d.tooltip(crate::workspace::tooltip(SharedString::from(&*entry.name)))
                    })
                    .relative()
                    .w_full()
                    .h(parent_row_h)
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(layout::col_gap())
                    .cursor_pointer()
                    .group(group.clone())
                    .child(super::view::cells::row_wash(ix, &group, current, false, false, None))
                    .text_color(if entry.is_hidden() {
                        theme::text_subtle()
                    } else {
                        theme::text()
                    })
                    .when(is_cut, |d| d.opacity(0.5))
                    // Keep names aligned with the current column when checkboxes are enabled.
                    .when(self.display.show_checkboxes, |d| d.child(div().w(theme::icon()).flex_none()))
                    .child(listed_visual(
                        shares,
                        entry,
                        known.get(ix - start).copied().flatten(),
                        images.get(ix - start).cloned().flatten(),
                        theme::icon(),
                        theme::icon(),
                        self.measured.ui_scale,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .debug_selector(move || format!("column-name-{depth}-{ix}"))
                            .child(shown),
                    )
                    .when(arrow, |d| d.child(chevron()))
                    // A folder here takes drops like a folder row in the list.
                    .when_some(drop_to, |d, dest| accept_drops(d, dest, Role::Column, true, &me))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if is_dir {
                            // Sibling folder: go there
                            this.navigate(path.clone(), NavKind::New, cx);
                        } else {
                            // File in the parent: go up and select it
                            this.navigate_selecting(
                                parent.clone(),
                                NavKind::New,
                                Some(Arc::clone(&name)),
                                cx,
                            );
                        }
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// Rows of the drives (#523): like folder rows, with the sidebar's drive icons and names. A
    /// drop on a drive goes into it, as on the sidebar's drive.
    fn render_drive_rows(
        &self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let drives: Vec<(PathBuf, SharedString, Icon, bool)> = {
            let here = self.current_path();
            self.column_drives()
                .enumerate()
                .filter(|(ix, _)| range.contains(ix))
                .map(|(_, place)| {
                    let icon = if matches!(place.kind, PlaceKind::Drive { remote: true, .. }) {
                        Icon::NetDrive
                    } else {
                        Icon::Drive
                    };
                    let current = here.is_some_and(|h| super::same_folder(&place.path, h));
                    let label = crate::place_names::place_label(&self.display.place_names, place);
                    (place.path.clone(), label.into(), icon, current)
                })
                .collect()
        };
        let width = self.parent_column_drawn();
        let row_h = self.row_height();
        let me = cx.entity();
        let start = range.start;
        drives
            .into_iter()
            .enumerate()
            .map(|(i, (root, label, icon, current))| {
                let ix = start + i;
                let cut = name_width(window, &label) > width - self.column_row_chrome(true);
                let open = root.clone();
                let tip = label.clone();
                let group: SharedString = format!("drive-{ix}").into();
                let row = div()
                    .id(("parent-drive", ix))
                    .debug_selector(move || format!("parent-drive-{ix}"))
                    .when(cut, |d| d.tooltip(crate::workspace::tooltip(tip)))
                    .relative()
                    .w_full()
                    .h(row_h)
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(layout::col_gap())
                    .cursor_pointer()
                    .group(group.clone())
                    .child(super::view::cells::row_wash(
                        ix, &group, current, false, false, None,
                    ))
                    .text_color(theme::text())
                    .when(self.display.show_checkboxes, |d| {
                        d.child(div().w(theme::icon()).flex_none())
                    })
                    .child(crate::assets::tinted(
                        icon,
                        theme::icon(),
                        theme::text_muted(),
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(chevron());
                accept_drops(row, root, Role::Column, true, &me)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.navigate(open.clone(), NavKind::New, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// Left column of the column view.
    pub(super) fn ancestor_width(&self) -> Pixels {
        self.parent_column_drawn() * self.column_view.ancestors.len() as f32
    }

    pub(super) fn render_folder_columns(
        &self,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let horizontal = self.column_view.horizontal.clone();
        let current = div()
            .debug_selector(|| "current-column".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .w(self.parent_column_drawn())
            .h_full()
            .pt(theme::s_4())
            .border_r_1()
            .border_color(theme::line())
            .overflow_hidden()
            .child(body);
        let strip = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .id("folder-columns")
            .overflow_x_scroll()
            .track_scroll(&horizontal)
            .children(self.render_parent_columns(cx))
            .child(current)
            .child(self.render_column_divider(ViewColumn::Parent, cx))
            .child(self.render_column_divider(ViewColumn::Current, cx));
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(strip)
            .child(crate::scrollbar::hscrollbar(
                horizontal,
                std::rc::Rc::clone(&self.hscrollbar_drag),
            ))
            .into_any_element()
    }

    fn render_parent_columns(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        (0..=self.column_view.ancestors.len())
            .map(|depth| self.render_parent_column(depth, cx))
            .collect()
    }

    fn render_parent_column(&self, depth: usize, cx: &mut Context<Self>) -> AnyElement {
        let immediate = depth == self.column_view.ancestors.len();
        let column = div()
            .debug_selector(move || {
                if immediate {
                    "parent-column".to_owned()
                } else {
                    format!("ancestor-{depth}")
                }
            })
            .w(self.parent_column_drawn())
            .overflow_hidden()
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .pt(theme::s_4())
            .border_r_1()
            .border_color(theme::line());
        let Some(parent) = self
            .column_view
            .ancestors
            .get(depth)
            .or(self.column_view.parent.as_ref())
        else {
            return column.into_any_element();
        };
        let (column, len) = match &parent.listing {
            Some(listing) => {
                let dir = &listing.model.path;
                // The empty space takes drops for the folder the column shows, like the list's
                // own.
                let column = accept_drops(column, dir.clone(), Role::Column, false, &cx.entity());
                if let Some(failed) = &listing.failed {
                    return parent_failed(column, dir, &failed.reason);
                }
                let model = &listing.model;
                if model.entries.is_empty() {
                    return if model.complete {
                        parent_empty(column, dir)
                    } else {
                        column
                            .items_center()
                            .justify_center()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(t!("info.loading").to_string())
                            .into_any_element()
                    };
                }
                (column, model.entries.len())
            }
            None => (column, self.column_drives().count()),
        };
        column
            .child(
                uniform_list(
                    ("parent-column", depth),
                    len + super::view::list::tail_items(self.row_height()),
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        this.render_parent_rows(depth, range, window, cx)
                    }),
                )
                .track_scroll(&parent.scroll)
                .px(theme::s_8())
                .flex_1(),
            )
            // A drag resting near its top or bottom scrolls it, as it does the current column.
            .children(super::dnd::edge_scroller(
                parent.scroll.0.borrow().base_handle.clone(),
                super::dnd::ScrollAxis::Vertical,
                cx,
            ))
            .into_any_element()
    }

    /// The names the parent column shows, for fitting its width.
    fn parent_shown_names(&self) -> Vec<SharedString> {
        let Some(column) = &self.column_view.parent else {
            return Vec::new();
        };
        match &column.listing {
            Some(listing) => listing
                .model
                .entries
                .iter()
                .map(|e| super::view::cells::shown_name(e, self.display.show_extensions))
                .collect(),
            None => self
                .column_drives()
                .map(|p| crate::place_names::place_label(&self.display.place_names, p).into())
                .collect(),
        }
    }

    /// Middle column rows show only the name; folders get a trailing arrow.
    pub(super) fn column_row_tail(entry: &Entry) -> Option<AnyElement> {
        Self::column_row_tail_shown(entry).then(|| chevron().into_any_element())
    }

    /// Prefer the saved parent width; older settings may have only a current width.
    pub(super) fn parent_column_drawn(&self) -> Pixels {
        crate::prefs::view_column_width(ViewColumn::Parent)
            .or_else(|| crate::prefs::view_column_width(ViewColumn::Current))
            .unwrap_or_else(parent_w)
            .min(self.view_column_room())
    }

    fn view_column_room(&self) -> Pixels {
        (self.measured.pane_width - self.paper_margin_right()).max(layout::view_column_min())
    }

    /// A divider moved during a drag: size `col` to `width`, kept between the minimum and what
    /// the pane leaves. Saved on release (see `before_render`).
    pub(super) fn drag_view_column(
        &mut self,
        col: ViewColumn,
        width: Pixels,
        cx: &mut Context<Self>,
    ) {
        let width = width.clamp(layout::view_column_min(), self.view_column_room());
        crate::prefs::set_view_column_width(ViewColumn::Parent, Some(width), cx);
        self.column_view.resized = Some(col);
        cx.notify();
    }

    /// A divider was double-clicked: fit `col` to its longest name (within the fit bounds and
    /// what the pane leaves), and save it.
    pub(super) fn fit_view_column(
        &mut self,
        col: ViewColumn,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let show_ext = self.display.show_extensions;
        let mut names: Vec<SharedString> = match col {
            ViewColumn::Parent => self.parent_shown_names(),
            ViewColumn::Current => self.view().map_or_else(Vec::new, |entries| {
                entries
                    .iter()
                    .map(|e| super::view::cells::shown_name(e, show_ext))
                    .collect()
            }),
        };
        if names.is_empty() {
            return;
        }
        names.sort_unstable_by_key(|n| std::cmp::Reverse(n.chars().count()));
        names.truncate(FIT_CANDIDATES);
        let widest = names
            .iter()
            .map(|n| name_width(window, n))
            .fold(px(0.), Ord::max);
        let chrome = self.column_row_chrome(true);
        // A little air so subpixel rounding never truncates the widest name.
        let width = (chrome + widest + theme::s_4())
            .ceil()
            .clamp(layout::view_column_min(), layout::view_column_fit_max())
            .min(self.view_column_room());
        log::info!("column view fit: {col:?} {width:?}");
        crate::prefs::set_view_column_width(ViewColumn::Parent, Some(width), cx);
        self.column_view.resized = Some(col);
        self.save_view_column_widths(cx);
    }

    /// After sizing a column view column: save the widths to settings (shared by all windows).
    pub(crate) fn save_view_column_widths(&mut self, cx: &mut Context<Self>) {
        if self.column_view.resized.take().is_none() {
            return;
        }
        let widths = crate::prefs::stored_view_column_widths();
        log::info!("column view widths: {widths:?}");
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |st| {
                    let mut widths = widths;
                    widths.keep_unknown_keys_of(Some(&st.column_view_widths));
                    st.column_view_widths = widths;
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Border, list and row padding, checkbox if enabled, icon and folder arrow.
    fn column_row_chrome(&self, chevron: bool) -> Pixels {
        let mut w = px(1.) + theme::s_8() * 4. + self.name_lead(None);
        if chevron {
            w += layout::col_gap() + theme::icon_sm();
        }
        w
    }

    /// Which of the current column's rows in `range` cut their name off (they get a tooltip with
    /// the whole name). Empty outside the column view.
    pub(super) fn column_name_tips(&self, range: Range<usize>, window: &Window) -> Vec<bool> {
        if !self.columns_active() {
            return Vec::new();
        }
        let Some(entries) = self.view() else {
            return Vec::new();
        };
        let width = self.parent_column_drawn();
        let in_cloud = self.current_path().is_some_and(|p| self.in_cloud(p));
        range
            .filter_map(|ix| entries.get(ix))
            .map(|entry| {
                let mut room = width - self.column_row_chrome(Self::column_row_tail_shown(entry));
                // The sync or compare badge after the name, roughly.
                if in_cloud {
                    room -= theme::s_12() + theme::icon();
                }
                if self.compare_mark(&entry.name).is_some() {
                    room -= theme::s_12() + crate::theme::scaled_px(64.);
                }
                name_width(
                    window,
                    &super::view::cells::shown_name(entry, self.display.show_extensions),
                ) > room
            })
            .collect()
    }

    /// Whether a middle column row ends with a folder arrow.
    fn column_row_tail_shown(entry: &Entry) -> bool {
        entry.is_dir_like() && arke_core::filetype::file_kind(entry) == FileKind::Folder
    }

    /// Both dividers size the shared width, but fit to the names on their own left.
    fn render_column_divider(&self, col: ViewColumn, cx: &mut Context<Self>) -> impl IntoElement {
        let (id, count) = match col {
            ViewColumn::Parent => ("parent-column-resize", self.column_view.ancestors.len() + 1),
            ViewColumn::Current => (
                "current-column-resize",
                self.column_view.ancestors.len() + 2,
            ),
        };
        let count = count as f32;
        // Keep the last hit area within the strip so it doesn't add scrollable space.
        let inset = if col == ViewColumn::Current {
            theme::s_8()
        } else {
            theme::s_4()
        };
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(self.parent_column_drawn() * count - inset)
            .w(theme::s_8())
            // Presses stay here: the list under it would clear the selection.
            .occlude();
        let line = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(inset - px(1.))
            .w(px(2.));
        let dragging = self
            .column_view
            .drag
            .is_some_and(|(active, ..)| active == col);
        Splitter::new(id, gpui::CursorStyle::ResizeColumn)
            .dragging(dragging)
            .on_start(cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.activate_on_press(cx);
                this.column_view.drag = Some((col, e.position.x, this.parent_column_drawn()));
            }))
            .on_double_click(cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                this.activate_on_press(cx);
                this.fit_view_column(col, window, cx);
            }))
            .on_drag(cx.listener(move |this, e: &gpui::MouseMoveEvent, _, cx| {
                if let Some((active, from, start)) = this.column_view.drag
                    && active == col
                {
                    // Every column to the left grows by the same share of the drag.
                    this.drag_view_column(col, start + (e.position.x - from) / count, cx);
                }
            }))
            .on_end(cx.listener(move |this, _: &DragEnd, _, cx| {
                if this
                    .column_view
                    .drag
                    .is_some_and(|(active, ..)| active == col)
                {
                    this.column_view.drag = None;
                    this.save_view_column_widths(cx);
                    cx.notify();
                }
            }))
            .render(hit, line)
    }
}

/// Makes `d` take drops into `dest`, as the drop policy says for `role`, with the list's own
/// functions: the same move or copy, drop menu, undo and card label as a folder row or the list's
/// background. `highlight`: tinted while a drag that `dest` takes is over it (rows are; the empty
/// space isn't, like the list).
pub(super) fn accept_drops<E: InteractiveElement>(
    d: E,
    dest: PathBuf,
    role: Role,
    highlight: bool,
    target: &Entity<Explorer>,
) -> E {
    let place = DropPlace::folder(
        dest,
        role,
        crate::spring::Target::Explorer(target.downgrade()),
    );
    // The column's blank space is a list's, as the list's own (`DropPlace::not_for_favorites`).
    let place = if highlight {
        place
    } else {
        place.look(Look::Not).not_for_favorites()
    };
    d.drop_target(place)
}

/// The parent column when its folder couldn't be listed: why, like the list's own error page.
fn parent_failed(column: Div, dir: &Path, reason: &str) -> AnyElement {
    let name = arke_core::path::leaf_name(dir).unwrap_or_else(|| dir.display().to_string());
    let icon = svg()
        .path(Icon::Close.path())
        .size(theme::s_24())
        .text_color(theme::danger())
        .into_any_element();
    column
        .child(
            div()
                .debug_selector(|| "parent-column-error".to_owned())
                .flex_1()
                .flex()
                .flex_col()
                .px(theme::s_12())
                .text_center()
                .child(Explorer::empty_state(
                    icon,
                    t!("list.failed_title", name = name).into_owned(),
                    Some(reason.to_owned()),
                )),
        )
        .into_any_element()
}

/// The parent column when its folder lists nothing (all hidden, or a server without shares),
/// like the list's empty state.
fn parent_empty(column: Div, dir: &Path) -> AnyElement {
    let state = if super::view::cells::lists_shares(Some(dir)) {
        Explorer::empty_state(
            crate::assets::tinted(Icon::NetDrive, theme::icon_empty(), theme::text_subtle()),
            t!("list.no_shares").into_owned(),
            None,
        )
    } else {
        Explorer::empty_state(
            super::kind_icon(FileKind::Folder, theme::icon_empty()),
            t!("list.empty").into_owned(),
            None,
        )
    };
    column
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .px(theme::s_12())
                .child(state),
        )
        .into_any_element()
}

/// Width of a row's name as drawn.
fn name_width(window: &Window, name: &str) -> Pixels {
    super::details::text_width(window, name, theme::fs_14(), gpui::FontWeight::NORMAL)
}

fn chevron() -> impl IntoElement {
    gpui::svg()
        .path(crate::assets::Icon::ChevronRight.path())
        .size(theme::icon_sm())
        .flex_none()
        .text_color(theme::text_subtle())
}

impl Explorer {
    /// The item of the parent column's row `ix` (its path and whether it is a folder), for a
    /// drag from it (#525). `None` for the drives, which drag from the sidebar.
    pub(super) fn parent_column_item(&self, ix: usize) -> Option<(PathBuf, bool)> {
        let listing = self.column_view.parent.as_ref()?.listing.as_ref()?;
        let entry = listing.model.entries.get(ix)?;
        Some((listing.model.path.join(&*entry.name), entry.is_dir_like()))
    }

    /// The kind of the parent column's row `ix`, for the drag card's icon.
    pub(super) fn parent_column_kind(&self, ix: usize) -> FileKind {
        self.column_view
            .parent
            .as_ref()
            .and_then(|c| c.listing.as_ref())
            .and_then(|l| l.model.entries.get(ix))
            .map_or(FileKind::Other, arke_core::filetype::file_kind)
    }

    /// Which of the parent column's items in `range` (of `entries`, the listing of `dir`) are
    /// cut and pending paste: drawn faded, as in the list.
    fn parent_cut_flags(
        &self,
        entries: &[Entry],
        dir: &Path,
        range: Range<usize>,
        cx: &gpui::App,
    ) -> Vec<bool> {
        let names: Vec<Arc<str>> = range
            .filter_map(|ix| entries.get(ix).map(|e| Arc::clone(&e.name)))
            .collect();
        self.cut_flags_in(dir, &names, cx)
    }
}

#[cfg(test)]
impl Explorer {
    /// The names of the parent column's items drawn faded as cut, in its order.
    pub(crate) fn parent_column_cut(&self, cx: &gpui::App) -> Vec<String> {
        let Some(listing) = self
            .column_view
            .parent
            .as_ref()
            .and_then(|c| c.listing.as_ref())
        else {
            return Vec::new();
        };
        let entries = &listing.model.entries;
        let flags = self.parent_cut_flags(entries, &listing.model.path, 0..entries.len(), cx);
        entries
            .iter()
            .zip(flags)
            .filter(|(_, cut)| *cut)
            .map(|(e, _)| e.name.to_string())
            .collect()
    }

    /// How far the parent column is scrolled down (`None` without one).
    pub(crate) fn parent_column_scrolled(&self) -> Option<Pixels> {
        let parent = self.column_view.parent.as_ref()?;
        Some(-parent.scroll.0.borrow().base_handle.offset().y)
    }

    pub(crate) fn parent_column_names(&self) -> Vec<String> {
        let Some(listing) = self
            .column_view
            .parent
            .as_ref()
            .and_then(|c| c.listing.as_ref())
            .filter(|l| l.failed.is_none())
        else {
            return Vec::new();
        };
        listing
            .model
            .entries
            .iter()
            .map(|e| e.name.to_string())
            .collect()
    }

    /// The drives the parent column lists at a drive root, and which of them is current; `None`
    /// when it lists a folder.
    pub(crate) fn parent_column_drives(&self) -> Option<(Vec<PathBuf>, Option<usize>)> {
        let column = self.column_view.parent.as_ref()?;
        if column.listing.is_some() {
            return None;
        }
        let here = self.current_path();
        let drives: Vec<PathBuf> = self.column_drives().map(|d| d.path.clone()).collect();
        let current = drives
            .iter()
            .position(|d| here.is_some_and(|h| super::same_folder(d, h)));
        Some((drives, current))
    }

    /// Why the parent column's folder couldn't be listed.
    pub(crate) fn parent_column_error(&self) -> Option<String> {
        self.column_view
            .parent
            .as_ref()
            .and_then(|c| c.listing.as_ref())
            .and_then(|l| l.failed.as_ref())
            .map(|f| f.reason.clone())
    }

    /// The folder the parent column lists and watches (`None`: no service, so no watch).
    pub(crate) fn parent_column_lists(&self) -> Option<PathBuf> {
        self.column_view
            .parent
            .as_ref()
            .and_then(|c| c.listing.as_ref())
            .map(|l| l.model.path.clone())
    }
}
