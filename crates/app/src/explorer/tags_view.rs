//! Tag browsing mode inside [`Explorer`]: shows files and folders carrying a tag (or any tag)
//! across all directories by reusing Explorer's native multi-folder list (`search.mode` +
//! `SearchResults`), selection, sorting, column resizing, context menu, toolbar, preview pane,
//! Quick Look, drag-and-drop, and navigation history.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::{Entry, EntryKind, History, Location, NavKind, SearchHit, SearchResults};
use gpui::{AnyElement, App, Context, SharedString, Task, div, prelude::*, svg};
use rust_i18n::t;

use super::{Explorer, ExplorerEvent, spawn_thread};
use crate::assets::Icon;
use crate::folder_views::folder_key;
use crate::tags::{TagColor, TagStore, TaggedItem};
use crate::theme;

/// Active tag view inside an [`Explorer`] pane.
pub(crate) struct TagView {
    /// `None` = all tagged items; `Some(id)` = built-in or custom tag id.
    pub(crate) tag_id: Option<String>,
    /// Cached display name shown in the path bar, tab title, and search chip.
    pub(crate) title: SharedString,
    /// Color dot for a specific tag (`None` for "All tags").
    pub(crate) color: Option<TagColor>,
    /// Monotonic counter so stale background `fs.stat` batches are ignored.
    serial: u64,
    /// Background `fs.stat` task populating modified date, size, and entry kind.
    stat: Option<Task<()>>,
    /// Cached live `Entry` metadata keyed by `folder_key(&path)`.
    meta: HashMap<String, Entry>,
    pub(super) retained: std::collections::HashSet<PathBuf>,
}

impl TagView {
    fn new(tag_id: Option<String>, meta: HashMap<String, Entry>, cx: &App) -> Self {
        let (title, color) = resolve_tag_header(tag_id.as_deref(), cx);
        Self {
            tag_id,
            title,
            color,
            serial: 0,
            stat: None,
            meta,
            retained: std::collections::HashSet::new(),
        }
    }
}

/// Resolves the display title and color for `tag_id` from [`TagStore`].
pub(crate) fn resolve_tag_header(
    tag_id: Option<&str>,
    cx: &App,
) -> (SharedString, Option<TagColor>) {
    let Some(id) = tag_id else {
        return (t!("tag.all_tags").into_owned().into(), None);
    };
    TagStore::global_ref(cx)
        .and_then(|s| s.index().def(id))
        .map_or_else(
            || (t!("tag.all_tags").into_owned().into(), None),
            |def| (def.display_name().into(), Some(def.color)),
        )
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

fn matches_query(item: &TaggedItem, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let name = file_name_of(&item.path).to_lowercase();
    if name.contains(needle) {
        return true;
    }
    item.path.to_string_lossy().to_lowercase().contains(needle)
}

fn fallback_entry(item: &TaggedItem) -> Entry {
    Entry::new(
        file_name_of(&item.path),
        if item.is_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        },
        0,
        None,
        0,
    )
}

impl Explorer {
    /// Whether this pane is currently displaying a tag view.
    pub(crate) const fn in_tag_view(&self) -> bool {
        self.tag_view.is_some()
    }

    /// Specific tag id this pane is filtering by, or `None` for "All tags" or non-tag views.
    pub(crate) fn active_tag_view(&self) -> Option<&str> {
        self.tag_view.as_ref().and_then(|tv| tv.tag_id.as_deref())
    }

    /// Display title of the active tag view, if any.
    pub(crate) fn tag_view_title(&self) -> Option<&SharedString> {
        self.tag_view.as_ref().map(|tv| &tv.title)
    }

    /// Opens a tag view (`None` = all tags, `Some(id)` = one tag) in this pane, recording history
    /// like a folder navigation unless `start` is true (a newly opened tab). Returns whether the
    /// history recorded a new step.
    pub(crate) fn open_tag(
        &mut self,
        tag_id: Option<String>,
        kind: NavKind,
        start: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let to = Location::Tag(tag_id.clone());
        let from = self.here();
        let stepped =
            kind == NavKind::New && !start && from.as_ref().is_some_and(|from| *from != to);
        if start {
            self.history = History::default();
        } else if kind != NavKind::Refresh {
            self.history.commit(kind, from, &to);
        }

        // Leave any page or transient folder state behind.
        self.page = None;
        self.path_bar.editing = false;
        self.clear_suggestions();
        self.error = None;
        self.failed = None;
        self.blank_disc = None;
        self.error_action = None;
        self.notice.text = None;
        self.renaming = None;
        self.compare = None;
        self.close_quick_look(cx);

        // Clear any running folder/global search and filter query.
        if !self.query.is_empty() {
            self.filter_input
                .update(cx, |input, cx| input.set_text("", cx));
        }
        self.query.clear();
        self.filter_terms.clear();
        self.search.end();
        self.search.mode = true;
        self.search.global = false;
        self.pc_query.cancel();
        self.reset_search_pick();

        // Reuse already-statted entries when switching between tags.
        let meta = self.tag_view.take().map_or_default(|tv| tv.meta);
        self.tag_view = Some(TagView::new(tag_id, meta, cx));
        self.refresh_placeholders(&rust_i18n::locale(), cx);
        self.refresh_tag_view(false, cx);
        cx.emit(ExplorerEvent::TagViewChanged);
        stepped
    }

    /// Exits tag view cleanly (called when navigating to a folder).
    pub(super) fn leave_tag_view(&mut self) {
        if self.tag_view.take().is_some() {
            self.search.mode = false;
            self.search.end();
            self.reset_search_pick();
        }
    }

    /// Called whenever [`TagStore`] notifies: refreshes the active tag view if open, and repaints
    /// tag dots in regular folder/search views.
    pub(super) fn on_tags_changed(&mut self, cx: &mut Context<Self>) {
        if self.tag_view.is_some() {
            self.refresh_tag_view(false, cx);
        } else {
            cx.notify();
        }
    }

    /// Rebuilds the [`SearchResults`] list from [`TagStore`] and the current filter query, and
    /// schedules background `fs.stat` for any paths missing live metadata (or all paths on
    /// `force_stat`).
    pub(crate) fn refresh_tag_view(&mut self, force_stat: bool, cx: &mut Context<Self>) {
        let Some(tag_id) = self.tag_view.as_ref().map(|tv| tv.tag_id.clone()) else {
            return;
        };
        let (title, color) = resolve_tag_header(tag_id.as_deref(), cx);
        if let Some(tv) = self.tag_view.as_mut() {
            let header_changed = tv.title != title || tv.color != color;
            tv.title = title;
            tv.color = color;
            if force_stat {
                tv.meta.clear();
                tv.retained.clear();
            }
            if header_changed {
                cx.emit(ExplorerEvent::TagViewChanged);
            }
        }

        let items: Vec<TaggedItem> = TagStore::global_ref(cx).map_or_else(Vec::new, |store| {
            store.index().items_with(tag_id.as_deref())
        });

        let to_stat: Vec<PathBuf> = self.tag_view.as_ref().map_or_else(Vec::new, |tv| {
            items
                .iter()
                .filter(|item| !tv.meta.contains_key(&folder_key(&item.path)))
                .map(|item| item.path.clone())
                .collect()
        });

        self.rebuild_tag_results(&items);

        if !to_stat.is_empty() {
            let serial = self.tag_view.as_mut().map_or(0, |tv| {
                tv.serial = tv.serial.wrapping_add(1);
                tv.serial
            });
            let fs = Arc::clone(&self.services.fs);
            let (tx, rx) = flume::bounded(1);
            spawn_thread("tags-stat", move || {
                let mut results: Vec<(String, Entry)> = Vec::with_capacity(to_stat.len());
                for path in to_stat {
                    if let Ok(entry) = fs.stat(&path) {
                        results.push((folder_key(&path), entry));
                    }
                }
                let _ = tx.send(results);
            });
            let task = cx.spawn(async move |this, cx| {
                let Ok(results) = rx.recv_async().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let Some(tv) = this.tag_view.as_mut() else {
                        return;
                    };
                    if tv.serial != serial {
                        return;
                    }
                    for (key, entry) in results {
                        tv.meta.insert(key, entry);
                    }
                    let tag_id = tv.tag_id.clone();
                    let items: Vec<TaggedItem> = TagStore::global_ref(cx)
                        .map_or_else(Vec::new, |store| {
                            store.index().items_with(tag_id.as_deref())
                        });
                    this.rebuild_tag_results(&items);
                    cx.notify();
                });
            });
            if let Some(tv) = self.tag_view.as_mut() {
                tv.stat = Some(task);
            }
        }
        cx.notify();
    }

    fn rebuild_tag_results(&mut self, items: &[TaggedItem]) {
        let needle = self.query.trim().to_lowercase();
        let hits: Vec<Arc<SearchHit>> = {
            let meta = self.tag_view.as_ref().map(|tv| &tv.meta);
            items
                .iter()
                .filter(|item| {
                    matches_query(item, &needle)
                        || self
                            .tag_view
                            .as_ref()
                            .is_some_and(|tv| tv.retained.contains(&item.path))
                })
                .map(|item| {
                    let entry = meta
                        .and_then(|m| m.get(&folder_key(&item.path)))
                        .cloned()
                        .unwrap_or_else(|| fallback_entry(item));
                    Arc::new(SearchHit {
                        rel: Arc::from(item.path.to_string_lossy().as_ref()),
                        entry,
                        snippet: None,
                    })
                })
                .collect()
        };
        let matched = u32::try_from(hits.len()).unwrap_or(u32::MAX);
        let results = SearchResults {
            generation: 0,
            root: PathBuf::new(),
            hits: Arc::new(hits),
            matched,
            scanned: 0,
            errors: 0,
            searching: false,
            truncated: false,
            contents: false,
            read: 0,
            similar: 0,
        };
        let results = self.without_gone(results);
        let results = self.arrange_results(results);
        self.show_search_results(results);
    }

    /// Breadcrumb element shown in the path bar while viewing a tag.
    pub(super) fn tag_crumb(&self) -> Option<AnyElement> {
        let tv = self.tag_view.as_ref()?;
        let lead = match tv.color {
            Some(color) => div()
                .size(theme::tag_dot_lg())
                .flex_none()
                .rounded(theme::R_FULL)
                .bg(color.color())
                .into_any_element(),
            None => svg()
                .path(Icon::Tag.path())
                .size(theme::icon())
                .flex_none()
                .text_color(theme::text_muted())
                .into_any_element(),
        };
        Some(
            div()
                .debug_selector(|| "crumb-tag".to_owned())
                .flex()
                .items_center()
                .gap(theme::s_6())
                .px(theme::s_6())
                .py(theme::s_2())
                .min_w_0()
                .child(lead)
                .child(
                    div()
                        .whitespace_nowrap()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::fs_15())
                        .font_weight(theme::FW_STRONG)
                        .text_color(theme::text())
                        .child(tv.title.clone()),
                )
                .into_any_element(),
        )
    }

    /// Empty state rendered inside `list_body` when a tag view has no matching items.
    pub(super) fn tag_empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.query.trim().is_empty() {
            return self.no_match_state(t!("tag.no_matches").into_owned(), None, cx);
        }
        let title = match self.tag_view.as_ref() {
            Some(tv) if tv.tag_id.is_some() => {
                t!("tag.empty_color", color = tv.title.as_ref()).into_owned()
            }
            _ => t!("tag.empty").into_owned(),
        };
        Self::empty_state(
            crate::assets::tinted(Icon::Tag, theme::icon_empty(), theme::text_subtle()),
            title,
            Some(t!("tag.empty_hint").into_owned()),
        )
    }

    #[cfg(test)]
    pub(crate) fn visible_tag_paths_for_test(&self) -> Vec<PathBuf> {
        self.search.results.as_ref().map_or_else(Vec::new, |r| {
            r.hits.iter().map(|h| r.root.join(&*h.rel)).collect()
        })
    }
}
