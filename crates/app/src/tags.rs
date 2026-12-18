//! Color and custom tags for files and folders (8 preset colors + custom named tags).
//!
//! - New profiles start with a removable red tag. Definitions retain their sidebar order.
//! - Tagging stores only paths and tag IDs; nothing on disk is moved or copied.
//! - Kept across restarts in `%APPDATA%\Arke\tags.json`, read and written on background threads
//!   only (atomic replace via `arke_core::fs::replace_file`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arke_core::Fs;
use gpui::{
    AnyElement, App, AppContext, Context, ElementId, Entity, Global, Rgba, Task, div, prelude::*,
    px,
};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use crate::folder_views::folder_key;
use crate::theme;

/// A burst of changes becomes one write.
const SAVE_DELAY: Duration = Duration::from_millis(400);
/// Most tagged items kept; adding past this drops the oldest.
pub(crate) const MAX_ITEMS: usize = 10_000;
/// Maximum length of a custom tag name (in characters).
const NAME_MAX: usize = 48;
/// File format version (`defs` + `items` referencing tag IDs).
const FILE_VERSION: u32 = 3;

/// The eight preset tag colors, in canonical display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TagColor {
    Red = 0,
    Orange = 1,
    Yellow = 2,
    Green = 3,
    Cyan = 4,
    Blue = 5,
    Purple = 6,
    Gray = 7,
}

impl TagColor {
    /// All eight preset colors in canonical display order.
    pub(crate) const ALL: [Self; 8] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Cyan,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    /// Zero-based index in [`Self::ALL`].
    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    /// Stable lowercase key (also used as the built-in tag ID and debug selector suffix).
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Cyan => "cyan",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Gray => "gray",
        }
    }

    /// Semantic fill color in the active light or dark theme.
    pub(crate) fn color(self) -> Rgba {
        theme::tag_color(self.index())
    }

    /// Localized default color name.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Red => t!("tag.red"),
            Self::Orange => t!("tag.orange"),
            Self::Yellow => t!("tag.yellow"),
            Self::Green => t!("tag.green"),
            Self::Cyan => t!("tag.cyan"),
            Self::Blue => t!("tag.blue"),
            Self::Purple => t!("tag.purple"),
            Self::Gray => t!("tag.gray"),
        }
        .into_owned()
    }
}

/// Definition of one tag (either one of the 8 built-in color tags or a user-created custom tag).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TagDef {
    /// Stable unique identifier (`"red"`..`"gray"` for built-ins, `"custom-..."` for user tags).
    pub(crate) id: String,
    /// User-chosen name. Empty on a built-in tag means "use the localized default name for `color`".
    #[serde(default)]
    pub(crate) name: String,
    /// Dot color from the 8-color preset palette.
    pub(crate) color: TagColor,
    /// A blank name uses the localized color label for an original preset.
    #[serde(default)]
    pub(crate) builtin: bool,
}

impl TagDef {
    fn builtin(color: TagColor) -> Self {
        Self {
            id: color.key().to_owned(),
            name: String::new(),
            color,
            builtin: true,
        }
    }

    /// Display name shown in the sidebar, popover, tooltips and Tags page.
    pub(crate) fn display_name(&self) -> String {
        if self.name.is_empty() {
            self.color.label()
        } else {
            self.name.clone()
        }
    }
}

/// Summary of which tags are applied across a selection of paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TagSelectionState {
    /// Tag IDs present on every selected target.
    pub(crate) all: HashSet<String>,
    /// Tag IDs present on at least one selected target.
    pub(crate) some: HashSet<String>,
    /// Whether at least one selected target has any tag.
    pub(crate) any_tagged: bool,
}

/// One tagged file or folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaggedItem {
    pub(crate) path: PathBuf,
    #[serde(default)]
    pub(crate) is_dir: bool,
    /// Tag IDs applied to this item (referencing [`TagDef::id`]).
    #[serde(default)]
    pub(crate) tags: Vec<String>,
    /// Gone from its folder at the last check (not stored).
    #[serde(skip)]
    pub(crate) missing: bool,
}

/// Cleans a user-entered tag name: strips control chars, trims whitespace, caps length.
pub(crate) fn clean_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(NAME_MAX)
        .collect()
}

/// In-memory tag index without GPUI or file I/O.
///
/// `defs` holds the tags in display order. `items` stores tagged paths in recency order paired
/// with a `folder_key` map for O(1) lookups during file-list rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TagIndex {
    defs: Vec<TagDef>,
    items: Vec<TaggedItem>,
    by_key: HashMap<String, usize>,
    next_id: u64,
}

impl Default for TagIndex {
    fn default() -> Self {
        Self {
            defs: vec![TagDef::builtin(TagColor::Red)],
            items: Vec::new(),
            by_key: HashMap::new(),
            next_id: 1,
        }
    }
}

impl TagIndex {
    pub(crate) const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[cfg(test)]
    pub(crate) const fn total_count(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn defs(&self) -> &[TagDef] {
        &self.defs
    }

    pub(crate) fn def(&self, id: &str) -> Option<&TagDef> {
        self.defs.iter().find(|d| d.id == id)
    }

    #[cfg(test)]
    pub(crate) fn items(&self) -> &[TaggedItem] {
        &self.items
    }

    fn rebuild_index(&mut self) {
        self.by_key.clear();
        self.by_key.reserve(self.items.len());
        for (ix, item) in self.items.iter().enumerate() {
            self.by_key.insert(folder_key(&item.path), ix);
        }
    }

    #[cfg(test)]
    /// Tag IDs applied to `path`, ordered by `defs`. Allocates nothing when no items are tagged.
    pub(crate) fn tag_ids_of(&self, path: &Path) -> Vec<String> {
        if self.by_key.is_empty() {
            return Vec::new();
        }
        let Some(&ix) = self.by_key.get(&folder_key(path)) else {
            return Vec::new();
        };
        let Some(item) = self.items.get(ix) else {
            return Vec::new();
        };
        self.defs
            .iter()
            .filter(|d| item.tags.iter().any(|id| id == &d.id))
            .map(|d| d.id.clone())
            .collect()
    }

    /// Resolved `(TagColor, display_name)` pairs for `path`, in `defs` order.
    /// Zero allocation when nothing is tagged.
    pub(crate) fn dots_of(&self, path: &Path) -> Vec<(TagColor, String)> {
        if self.by_key.is_empty() {
            return Vec::new();
        }
        let Some(&ix) = self.by_key.get(&folder_key(path)) else {
            return Vec::new();
        };
        let Some(item) = self.items.get(ix) else {
            return Vec::new();
        };
        self.dots_for_ids(&item.tags)
    }

    /// Resolves a list of tag IDs into `(TagColor, display_name)` pairs in `defs` order.
    pub(crate) fn dots_for_ids(&self, ids: &[String]) -> Vec<(TagColor, String)> {
        if ids.is_empty() {
            return Vec::new();
        }
        self.defs
            .iter()
            .filter(|d| ids.iter().any(|id| id == &d.id))
            .map(|d| (d.color, d.display_name()))
            .collect()
    }

    /// Count of tagged items per tag ID.
    pub(crate) fn counts(&self) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for item in &self.items {
            for id in &item.tags {
                *counts.entry(id.clone()).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Items matching `tag_id` (`None` = all tagged items), most-recently-tagged first.
    pub(crate) fn items_with(&self, tag_id: Option<&str>) -> Vec<TaggedItem> {
        self.items
            .iter()
            .rev()
            .filter(|item| tag_id.is_none_or(|id| item.tags.iter().any(|t| t == id)))
            .cloned()
            .collect()
    }

    /// Summarizes the tag state across a selection of paths.
    pub(crate) fn selection_state(&self, paths: &[PathBuf]) -> TagSelectionState {
        if paths.is_empty() || self.by_key.is_empty() {
            return TagSelectionState::default();
        }
        let mut iter = paths.iter().map(|path| {
            self.by_key
                .get(&folder_key(path))
                .and_then(|&ix| self.items.get(ix))
                .map_or_default(|item| item.tags.iter().cloned().collect::<HashSet<_>>())
        });
        let Some(first) = iter.next() else {
            return TagSelectionState::default();
        };
        let mut all = first.clone();
        let mut some = first;
        for set in iter {
            all.retain(|id| set.contains(id));
            some.extend(set);
        }
        let any_tagged = !some.is_empty();
        TagSelectionState {
            all,
            some,
            any_tagged,
        }
    }

    /// Whether any existing tag already has display name `name` (case-insensitive).
    pub(crate) fn has_name(&self, name: &str) -> bool {
        let needle = clean_name(name).to_lowercase();
        if needle.is_empty() {
            return false;
        }
        self.defs
            .iter()
            .any(|d| d.display_name().to_lowercase() == needle)
    }

    /// Creates a new custom tag appended to the end of `defs`. Returns `None` if `name` is empty
    /// or duplicates an existing tag's display name.
    pub(crate) fn create_tag(&mut self, name: &str, color: TagColor) -> Option<TagDef> {
        let name = clean_name(name);
        if name.is_empty() || self.has_name(&name) {
            return None;
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let mut id = format!("custom-{stamp}-{}", self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        while self.defs.iter().any(|d| d.id == id) {
            id = format!("custom-{stamp}-{}", self.next_id);
            self.next_id = self.next_id.wrapping_add(1);
        }
        let def = TagDef {
            id,
            name,
            color,
            builtin: false,
        };
        self.defs.push(def.clone());
        Some(def)
    }

    /// Renames a tag (`id`). Clearing a built-in tag's name restores its localized default.
    /// Rejects duplicate names or clearing a custom tag's name.
    pub(crate) fn rename_tag(&mut self, id: &str, raw: &str) -> bool {
        let Some(pos) = self.defs.iter().position(|d| d.id == id) else {
            return false;
        };
        let cleaned = clean_name(raw);
        let builtin = self.defs[pos].builtin;
        let default_label = self.defs[pos].color.label();
        if cleaned.is_empty() || (builtin && cleaned.eq_ignore_ascii_case(&default_label)) {
            if !builtin {
                return false;
            }
            if self.defs[pos].name.is_empty() {
                return false;
            }
            self.defs[pos].name.clear();
            return true;
        }
        let lower = cleaned.to_lowercase();
        if self
            .defs
            .iter()
            .enumerate()
            .any(|(i, d)| i != pos && d.display_name().to_lowercase() == lower)
        {
            return false;
        }
        if self.defs[pos].name == cleaned {
            return false;
        }
        self.defs[pos].name = cleaned;
        true
    }

    /// Keep the tag ID stable when its color changes.
    pub(crate) fn recolor_tag(&mut self, id: &str, color: TagColor) -> bool {
        let Some(def) = self.defs.iter_mut().find(|d| d.id == id) else {
            return false;
        };
        if def.color == color {
            return false;
        }
        def.color = color;
        true
    }

    /// Deletes a definition and its associations, leaving the files untouched.
    pub(crate) fn delete_tag(&mut self, id: &str) -> bool {
        let Some(pos) = self.defs.iter().position(|d| d.id == id) else {
            return false;
        };
        self.defs.remove(pos);
        self.clear_tag(id);
        true
    }

    /// Moves tag `from_id` to the position of `to_id` in `defs` (sidebar drag-to-reorder).
    pub(crate) fn move_tag(&mut self, from_id: &str, to_id: &str) -> bool {
        if from_id == to_id {
            return false;
        }
        let (Some(from), Some(to)) = (
            self.defs.iter().position(|d| d.id == from_id),
            self.defs.iter().position(|d| d.id == to_id),
        ) else {
            return false;
        };
        let def = self.defs.remove(from);
        self.defs.insert(to, def);
        true
    }

    /// Finder-style toggle on a selection: if every item already has `tag_id`, removes it from
    /// all of them; otherwise adds `tag_id` to every item in `targets`.
    pub(crate) fn toggle(&mut self, targets: &[(PathBuf, bool)], tag_id: &str) -> bool {
        if targets.is_empty() || self.def(tag_id).is_none() {
            return false;
        }
        let all_have = targets.iter().all(|(path, _)| {
            self.by_key
                .get(&folder_key(path))
                .and_then(|&ix| self.items.get(ix))
                .is_some_and(|i| i.tags.iter().any(|t| t == tag_id))
        });
        if all_have {
            let mut changed = false;
            for (path, _) in targets {
                changed |= self.remove_tag_inner(path, tag_id);
            }
            if changed {
                self.rebuild_index();
            }
            return changed;
        }
        let mut changed = false;
        for (path, is_dir) in targets {
            changed |= self.add_tag_inner(path.clone(), *is_dir, tag_id);
        }
        self.trim_oldest();
        if changed {
            self.rebuild_index();
        }
        changed
    }

    /// Adds `tag_id` to `path` (moving it to newest position). Does not rebuild `by_key`.
    fn add_tag_inner(&mut self, path: PathBuf, is_dir: bool, tag_id: &str) -> bool {
        let key = folder_key(&path);
        if let Some(pos) = self.items.iter().position(|i| folder_key(&i.path) == key) {
            if self.items[pos].tags.iter().any(|t| t == tag_id) {
                return false;
            }
            let mut item = self.items.remove(pos);
            item.tags.push(tag_id.to_owned());
            item.is_dir = is_dir;
            item.missing = false;
            self.items.push(item);
            true
        } else {
            self.items.push(TaggedItem {
                path,
                is_dir,
                tags: vec![tag_id.to_owned()],
                missing: false,
            });
            true
        }
    }

    /// Removes `tag_id` from `path`, dropping the item if no tags remain.
    fn remove_tag_inner(&mut self, path: &Path, tag_id: &str) -> bool {
        let key = folder_key(path);
        let Some(pos) = self.items.iter().position(|i| folder_key(&i.path) == key) else {
            return false;
        };
        let before = self.items[pos].tags.len();
        self.items[pos].tags.retain(|t| t != tag_id);
        if self.items[pos].tags.len() == before {
            return false;
        }
        if self.items[pos].tags.is_empty() {
            self.items.remove(pos);
        }
        true
    }

    fn trim_oldest(&mut self) {
        let over = self.items.len().saturating_sub(MAX_ITEMS);
        if over > 0 {
            self.items.drain(..over);
        }
    }

    /// Removes all tags from `paths`. Returns whether anything changed.
    pub(crate) fn clear_paths(&mut self, paths: &[PathBuf]) -> bool {
        if paths.is_empty() || self.items.is_empty() {
            return false;
        }
        let keys: HashSet<String> = paths.iter().map(|p| folder_key(p)).collect();
        let before = self.items.len();
        self.items.retain(|i| !keys.contains(&folder_key(&i.path)));
        if self.items.len() == before {
            false
        } else {
            self.rebuild_index();
            true
        }
    }

    /// Removes `tag_id` from every tagged item, dropping items left with no tags.
    pub(crate) fn clear_tag(&mut self, tag_id: &str) -> usize {
        let mut removed = 0usize;
        self.items.retain_mut(|item| {
            let before = item.tags.len();
            item.tags.retain(|t| t != tag_id);
            if item.tags.len() != before {
                removed += 1;
            }
            !item.tags.is_empty()
        });
        if removed > 0 {
            self.rebuild_index();
        }
        removed
    }

    /// Updates a tagged path when an item is renamed inside Arke.
    pub(crate) fn rename_path(&mut self, from: &Path, to: PathBuf) -> bool {
        let from_key = folder_key(from);
        let Some(&from_ix) = self.by_key.get(&from_key) else {
            return false;
        };
        let to_key = folder_key(&to);
        if from_key == to_key {
            self.items[from_ix].path = to;
            return true;
        }
        if let Some(&to_ix) = self.by_key.get(&to_key) {
            let extra = self.items[from_ix].tags.clone();
            for id in extra {
                if !self.items[to_ix].tags.contains(&id) {
                    self.items[to_ix].tags.push(id);
                }
            }
            self.items[to_ix].path = to;
            self.items[to_ix].missing = false;
            self.items.remove(from_ix);
        } else {
            self.items[from_ix].path = to;
            self.items[from_ix].missing = false;
        }
        self.rebuild_index();
        true
    }

    /// Merges items while deduplicating paths and filtering out unknown tag IDs.
    fn upsert_items(&mut self, items: impl IntoIterator<Item = TaggedItem>) {
        let known: HashSet<String> = self.defs.iter().map(|d| d.id.clone()).collect();
        for mut incoming in items {
            let mut seen_tags = HashSet::new();
            incoming
                .tags
                .retain(|id| known.contains(id) && seen_tags.insert(id.clone()));
            if incoming.tags.is_empty() {
                continue;
            }
            let key = folder_key(&incoming.path);
            if let Some(pos) = self.items.iter().position(|i| folder_key(&i.path) == key) {
                for id in incoming.tags {
                    if !self.items[pos].tags.contains(&id) {
                        self.items[pos].tags.push(id);
                    }
                }
                self.items[pos].is_dir = incoming.is_dir;
            } else {
                self.items.push(incoming);
            }
        }
        self.trim_oldest();
        self.rebuild_index();
    }

    /// Applies a background existence check: `found` holds `Some(is_dir)` for items that exist.
    fn apply_check(&mut self, found: &[(PathBuf, Option<bool>)]) -> bool {
        let mut stored_changed = false;
        for (path, state) in found {
            let Some(&ix) = self.by_key.get(&folder_key(path)) else {
                continue;
            };
            let item = &mut self.items[ix];
            match state {
                None => item.missing = true,
                Some(is_dir) => {
                    item.missing = false;
                    stored_changed |= item.is_dir != *is_dir;
                    item.is_dir = *is_dir;
                }
            }
        }
        stored_changed
    }
}

/// Errors reading or writing the tags file. Logged, never shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TagError {
    #[error("could not read {}: {source}", .path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} is not a tags file: {source}", .path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("could not encode the tags: {0}")]
    Encode(#[source] serde_json::Error),
    #[error("could not write {}: {source}", .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    #[serde(default)]
    defs: Vec<TagDef>,
    #[serde(default)]
    items: Vec<TaggedItem>,
}

/// Version 2 always supplied eight presets. Version 3 stores the exact list, including an empty one.
fn parse(bytes: &[u8], path: &Path) -> Result<TagIndex, TagError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|source| TagError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    let version = value.get("version").and_then(serde_json::Value::as_u64);
    if version != Some(2) && version != Some(u64::from(FILE_VERSION)) {
        return Ok(TagIndex::default());
    }
    let mut defs: Vec<TagDef> = Vec::new();
    let mut seen_ids = HashSet::new();
    if let Some(list) = value.get("defs").and_then(serde_json::Value::as_array) {
        for raw in list {
            if let Ok(mut def) = serde_json::from_value::<TagDef>(raw.clone())
                && !def.id.is_empty()
                && seen_ids.insert(def.id.clone())
            {
                def.name = clean_name(&def.name);
                if def.builtin || !def.name.is_empty() {
                    defs.push(def);
                }
            }
        }
    }
    let items: Vec<TaggedItem> = value
        .get("items")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|list| {
            list.iter()
                .filter_map(|v| serde_json::from_value::<TaggedItem>(v.clone()).ok())
                .filter(|item| !item.tags.is_empty())
                .collect()
        });
    let mut index = TagIndex {
        defs,
        items: Vec::new(),
        by_key: HashMap::new(),
        next_id: 1,
    };
    if version == Some(2) {
        let used: HashSet<_> = items.iter().flat_map(|i| &i.tags).collect();
        index.defs.retain(|d| {
            !d.builtin
                || d.id == "red"
                || !d.name.is_empty()
                || d.id != d.color.key()
                || used.contains(&d.id)
        });
    }
    index.upsert_items(items);
    Ok(index)
}

/// Reads the file; a missing file is a new index with just red.
pub(crate) fn load(path: &Path) -> Result<TagIndex, TagError> {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes, path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(TagIndex::default()),
        Err(source) => Err(TagError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes through a temporary file and an atomic rename.
fn save(path: &Path, snapshot: StoredFile) -> Result<(), TagError> {
    let write_err = |source| TagError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(write_err)?;
    }
    let json = serde_json::to_vec_pretty(&snapshot).map_err(TagError::Encode)?;
    let tmp = path.with_extension("json.tmp");
    arke_core::fs::replace_file(path, &tmp, json).map_err(write_err)
}

/// `%APPDATA%\Arke\tags.json`, next to settings and shelf.
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("tags.json")
}

/// The app-wide tag store, shared by every window and tab.
pub(crate) struct TagStore {
    index: TagIndex,
    path: Option<PathBuf>,
    loaded: bool,
    edited: bool,
    writer: Option<flume::Sender<StoredFile>>,
    save_task: Option<Task<()>>,
    check_task: Option<Task<()>>,
}

struct GlobalTags(Entity<TagStore>);

impl Global for GlobalTags {}

impl TagStore {
    /// Creates the tag store and loads the file in the background. `None` keeps it in memory only.
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            index: TagIndex::default(),
            path: path.clone(),
            loaded: path.is_none(),
            edited: false,
            writer: None,
            save_task: None,
            check_task: None,
        });
        cx.set_global(GlobalTags(store.clone()));
        let Some(path) = path else {
            return store;
        };
        let (tx, rx) = flume::bounded::<TagIndex>(1);
        crate::explorer::spawn_thread("tags-load", move || {
            let index = load(&path).unwrap_or_else(|err| {
                log::warn!("{err}");
                TagIndex::default()
            });
            let _ = tx.send(index);
        });
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            let index = rx.recv_async().await.unwrap_or_default();
            let _ = weak.update(cx, |store, cx| store.finish_loading(index, cx));
        })
        .detach();
        store
    }

    /// The app-wide tag store; in memory only if nothing set it up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalTags>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// The app-wide tag store if it exists, for read-only lookups on hot render paths.
    pub(crate) fn global_ref(cx: &App) -> Option<&Self> {
        cx.try_global::<GlobalTags>().map(|g| g.0.read(cx))
    }

    fn finish_loading(&mut self, mut loaded: TagIndex, cx: &mut Context<Self>) {
        if !self.edited {
            let pending = std::mem::take(&mut self.index.items);
            loaded.upsert_items(pending);
            self.index = loaded;
        }
        self.loaded = true;
        cx.notify();
    }

    pub(crate) const fn index(&self) -> &TagIndex {
        &self.index
    }

    pub(crate) fn dots_of(&self, path: &Path) -> Vec<(TagColor, String)> {
        self.index.dots_of(path)
    }

    pub(crate) fn toggle(
        &mut self,
        targets: &[(PathBuf, bool)],
        tag_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.index.toggle(targets, tag_id) {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn create_tag(
        &mut self,
        name: &str,
        color: TagColor,
        cx: &mut Context<Self>,
    ) -> Option<TagDef> {
        let def = self.index.create_tag(name, color)?;
        self.edited = true;
        self.schedule_save(cx);
        cx.notify();
        Some(def)
    }

    pub(crate) fn rename_tag(&mut self, id: &str, new_name: &str, cx: &mut Context<Self>) -> bool {
        if self.index.rename_tag(id, new_name) {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn recolor_tag(&mut self, id: &str, color: TagColor, cx: &mut Context<Self>) {
        if self.index.recolor_tag(id, color) {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn delete_tag(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if self.index.delete_tag(id) {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn move_tag(&mut self, from_id: &str, to_id: &str, cx: &mut Context<Self>) -> bool {
        if self.index.move_tag(from_id, to_id) {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn clear_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) -> bool {
        if self.index.clear_paths(paths) {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(crate) fn clear_tag(&mut self, tag_id: &str, cx: &mut Context<Self>) -> usize {
        let removed = self.index.clear_tag(tag_id);
        if removed > 0 {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
        removed
    }

    pub(crate) fn rename_path(&mut self, from: &Path, to: PathBuf, cx: &mut Context<Self>) -> bool {
        let children: Vec<_> = self
            .index
            .items
            .iter()
            .filter_map(|item| {
                let rest = item.path.strip_prefix(from).ok()?;
                (!rest.as_os_str().is_empty()).then(|| (item.path.clone(), to.join(rest)))
            })
            .collect();
        let mut changed = self.index.rename_path(from, to);
        for (old, new) in children {
            changed |= self.index.rename_path(&old, new);
        }
        if changed {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Checks on a background thread which tagged items still exist on disk.
    pub(crate) fn recheck(&mut self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) {
        if self.index.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = self.index.items.iter().map(|i| i.path.clone()).collect();
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("tags-check", move || {
            let found: Vec<(PathBuf, Option<bool>)> = paths
                .into_iter()
                .map(|p| {
                    let state = fs.stat(&p).ok().map(|e| e.is_dir_like());
                    (p, state)
                })
                .collect();
            let _ = tx.send(found);
        });
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let Ok(found) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |store, cx| {
                let before = store.index.clone();
                if store.index.apply_check(&found) {
                    store.edited = true;
                    store.schedule_save(cx);
                }
                if store.index != before {
                    cx.notify();
                }
            });
        }));
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if self.path.is_none() {
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let _ = this.update(cx, |store, _| store.send_to_writer());
        }));
    }

    fn send_to_writer(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let snapshot = StoredFile {
            version: FILE_VERSION,
            defs: self.index.defs.clone(),
            items: self.index.items.clone(),
        };
        let writer = self.writer.get_or_insert_with(|| {
            let (tx, rx) = flume::unbounded::<StoredFile>();
            crate::explorer::spawn_thread("tags-save", move || {
                while let Ok(mut snap) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        snap = newer;
                    }
                    if let Err(err) = save(&path, snap) {
                        log::warn!("{err}");
                    }
                }
            });
            tx
        });
        if writer.send(snapshot).is_err() {
            self.writer = None;
        }
    }
}

/// Crisp row of 10px colored tag dots drawn beside a file or folder name (spaced cleanly without
/// dark borders that blur 1x edges, with hover tooltip showing all tag names). Returns `None` when
/// the item has no tags.
pub(crate) fn render_dots(
    id: impl Into<ElementId>,
    dots: &[(TagColor, String)],
) -> Option<AnyElement> {
    if dots.is_empty() {
        return None;
    }
    let dot = theme::tag_dot();
    let tip = dots
        .iter()
        .map(|(_, name)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Some(
        div()
            .id(id)
            .debug_selector(|| "tag-dots".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .mt(px(1.))
            .tooltip(crate::workspace::tooltip(tip))
            .children(dots.iter().map(|(color, _)| {
                let color = *color;
                div()
                    .debug_selector(move || format!("tag-dot-{}", color.key()))
                    .size(dot)
                    .flex_none()
                    .rounded(theme::R_FULL)
                    .bg(color.color())
            }))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn toggle_adds_and_removes_multiple_tags() {
        let mut idx = TagIndex::default();
        assert_eq!(idx.defs(), &[TagDef::builtin(TagColor::Red)]);
        idx.defs.push(TagDef::builtin(TagColor::Cyan));
        let a = (p(r"C:\docs\a.txt"), false);
        let b = (p(r"C:\docs\b.txt"), false);

        assert!(idx.toggle(std::slice::from_ref(&a), "red"));
        assert!(idx.toggle(std::slice::from_ref(&a), "cyan"));
        assert_eq!(
            idx.tag_ids_of(if cfg!(windows) {
                Path::new(r"c:\DOCS\A.TXT")
            } else {
                &a.0
            }),
            vec!["red".to_owned(), "cyan".to_owned()]
        );

        // Partial selection: `a` has red, `b` does not -> toggle adds red to `b` too.
        assert!(idx.toggle(&[a.clone(), b.clone()], "red"));
        assert!(idx.tag_ids_of(&b.0).contains(&"red".to_owned()));

        // Now all selected have red -> toggle removes red from both (`b` leaves the index).
        assert!(idx.toggle(&[a.clone(), b.clone()], "red"));
        assert_eq!(idx.tag_ids_of(&a.0), vec!["cyan".to_owned()]);
        assert!(idx.tag_ids_of(&b.0).is_empty());
        assert_eq!(idx.total_count(), 1);
    }

    #[test]
    fn custom_tags_create_rename_recolor_reorder_and_delete() {
        let mut idx = TagIndex::default();
        let tag = idx.create_tag("  test  ", TagColor::Red).unwrap();
        assert_eq!(tag.name, "test");
        assert!(!tag.builtin);
        assert_eq!(idx.defs().last().unwrap().id, tag.id);
        // Duplicate name rejected (case-insensitive).
        assert!(idx.create_tag("TEST", TagColor::Blue).is_none());

        // Apply to a file and reorder above "red".
        let file = (p(r"C:\a.txt"), false);
        assert!(idx.toggle(std::slice::from_ref(&file), &tag.id));
        assert!(idx.move_tag(&tag.id, "red"));
        assert_eq!(idx.defs()[0].id, tag.id);

        // Rename and recolor.
        assert!(idx.rename_tag(&tag.id, "Urgent"));
        assert!(idx.recolor_tag(&tag.id, TagColor::Orange));
        assert_eq!(
            idx.dots_of(&file.0),
            vec![(TagColor::Orange, "Urgent".to_owned())]
        );

        // Deleting removes the tag from definitions and from all items.
        assert!(idx.delete_tag("red"));
        assert!(idx.delete_tag(&tag.id));
        assert!(idx.def(&tag.id).is_none());
        assert!(idx.is_empty());
    }

    #[test]
    fn deleting_the_last_preset_survives_reload() {
        let mut idx = TagIndex::default();
        let path = p("a.txt");
        assert!(idx.toggle(&[(path.clone(), false)], "red"));
        assert!(idx.recolor_tag("red", TagColor::Blue));
        assert_eq!(idx.dots_of(&path)[0].0, TagColor::Blue);
        assert!(idx.delete_tag("red"));
        assert!(idx.items().is_empty());
        let bytes = serde_json::to_vec(&StoredFile {
            version: FILE_VERSION,
            defs: idx.defs,
            items: idx.items,
        })
        .unwrap();
        assert!(
            parse(&bytes, Path::new("tags.json"))
                .unwrap()
                .defs()
                .is_empty()
        );
    }

    #[test]
    fn migrate_preserves_used_renamed_and_custom_tags() {
        let mut idx = TagIndex {
            defs: TagColor::ALL.into_iter().map(TagDef::builtin).collect(),
            ..TagIndex::default()
        };
        idx.rename_tag("blue", "Projects");
        idx.toggle(&[(p("a.txt"), false)], "orange");
        let custom = idx.create_tag("Later", TagColor::Red).unwrap();
        let bytes = serde_json::to_vec(&StoredFile {
            version: 2,
            defs: idx.defs,
            items: idx.items,
        })
        .unwrap();
        let loaded = parse(&bytes, Path::new("tags.json")).unwrap();
        assert_eq!(
            loaded
                .defs()
                .iter()
                .map(|d| d.id.as_str())
                .collect::<Vec<_>>(),
            ["red", "orange", "blue", custom.id.as_str()]
        );
        assert_eq!(loaded.tag_ids_of(Path::new("a.txt")), ["orange"]);
    }

    #[test]
    fn file_round_trip_preserves_custom_tags_and_order() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("tags.json");
        let mut idx = TagIndex::default();
        let custom = idx.create_tag("Sprint", TagColor::Cyan).unwrap();
        assert!(idx.move_tag(&custom.id, "red"));
        idx.defs.push(TagDef::builtin(TagColor::Blue));
        idx.toggle(&[(p(r"C:\a\report.pdf"), false)], &custom.id);
        idx.toggle(&[(p(r"C:\a\report.pdf"), false)], "red");
        idx.toggle(&[(p(r"D:\Photos"), true)], "blue");

        let snap = StoredFile {
            version: FILE_VERSION,
            defs: idx.defs().to_vec(),
            items: idx.items().to_vec(),
        };
        save(&file, snap).unwrap();
        let loaded = load(&file).unwrap();
        assert_eq!(loaded.defs(), idx.defs());
        assert_eq!(loaded.items(), idx.items());

        // Old v1 file is ignored cleanly and starts with red.
        std::fs::write(
            &file,
            br#"{"version":1,"items":[{"path":"C:\\x","tags":["red"]}]}"#,
        )
        .unwrap();
        let fresh = load(&file).unwrap();
        assert_eq!(fresh.defs().len(), 1);
        assert!(fresh.is_empty());
    }
}
