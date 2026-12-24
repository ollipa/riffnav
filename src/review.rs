//! Persistent "viewed" review state: which file-diffs the user has marked as
//! reviewed, in the spirit of GitHub's per-file "Viewed" checkbox.
//!
//! State is keyed on the *content* of each change (a hash of the file's diff),
//! not its path, so a file automatically reverts to unviewed when its diff
//! changes — exactly like GitHub un-ticking a file the author has pushed to.
//!
//! Scope is per repository **and** per branch, like GitHub's per-PR model: the
//! same change reviewed on another branch is reviewed independently. Abandoned
//! branch files are swept on startup and stale entries dropped on load; the
//! location, scoping and sweeping are shared with inline comments (see
//! [`crate::state`]).
//!
//! A mark also remembers what was seen, to tell later what's new since (see
//! [`crate::since`]). The text of the file goes in a directory beside the scope's
//! file, readable only by the user, and is deleted once no mark refers to it.
//!
//! Outside a git repo (e.g. an arbitrary diff piped in) the store is
//! session-only: toggling still works, nothing persists.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use twox_hash::XxHash3_128;

use crate::comment::snapshot::Text;
use crate::since::{Seen, same_blob};
use crate::state::{self, DAY_SECS, Scope};

/// One reviewed file: enough to prune by age and to make the on-disk file
/// human-readable when debugging.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    path: String,
    /// Unix seconds when this file was last marked viewed.
    seen: u64,
    /// The blobs on each side of what was seen, as [`Seen`] has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    new: Option<String>,
    /// The name its text is kept under, while there's a use for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

/// An earlier version of a file that was marked viewed.
#[derive(Debug, PartialEq, Eq)]
pub struct Earlier {
    /// Unix seconds when it was marked.
    pub at: u64,
    /// The old side's blob then, if known.
    pub old: Option<String>,
    /// The new side then.
    pub text: String,
}

/// On-disk shape of a single `<branch>.json`. `files` maps a hex diff-hash to
/// its entry; `repo`/`branch` are stored only so the hash-named file is
/// self-describing.
#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    repo: String,
    branch: String,
    files: HashMap<String, Entry>,
}

/// Tracks which file-diffs are marked viewed for the current (repo, branch)
/// scope, persisting changes to disk. A `path` of `None` means session-only.
pub struct ReviewStore {
    path: Option<PathBuf>,
    /// The directory every scope's marks are under, which is what gets locked.
    root: PathBuf,
    /// Seconds a mark is kept.
    retention: u64,
    repo: String,
    branch: String,
    /// Diff hashes currently marked viewed, with their metadata.
    files: HashMap<u128, Entry>,
}

impl ReviewStore {
    /// A store that never persists. Used before review is enabled (and in tests),
    /// and as the fallback whenever no repo scope can be determined.
    pub fn disabled() -> Self {
        Self {
            path: None,
            root: PathBuf::new(),
            retention: u64::MAX,
            repo: String::new(),
            branch: String::new(),
            files: HashMap::new(),
        }
    }

    /// Load the viewed state for the current repo+branch, sweeping stale branch
    /// files first. Falls back to a session-only store when not in a repo or the
    /// state directory can't be located.
    pub fn load(retention_days: u64) -> Self {
        Self::load_in(state::detect_scope(), retention_days)
    }

    /// [`Self::load`] for a `scope` already looked up.
    pub fn load_in(scope: Option<Scope>, retention_days: u64) -> Self {
        let store = Self::open_in(scope, retention_days);
        if let Some(path) = &store.path {
            // Reap branch files we haven't touched in `retention`, but never the one
            // we're about to use — opening a branch counts as keeping it alive.
            state::sweep(&store.root, store.retention, path);
        }
        store
    }

    /// [`Self::load_in`] without the sweep, for a command that only looks.
    pub fn open_in(scope: Option<Scope>, retention_days: u64) -> Self {
        let (Some((repo, branch)), Some(root)) = (scope, state::dir("viewed")) else {
            return Self::disabled();
        };
        let mut store = Self {
            path: Some(state::scope_path(&root, &repo, &branch)),
            root,
            retention: retention_days.saturating_mul(DAY_SECS),
            repo,
            branch,
            ..Self::disabled()
        };
        store.reload();
        store
    }

    /// Where this scope persists, for the filesystem watcher. `None` when
    /// session-only.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Re-read the marks from disk, keeping the ones there are if that fails.
    pub fn reload(&mut self) {
        let _ = self.read();
    }

    /// [`Self::reload`], saying whether the file could be read. A missing file has
    /// no marks in it, and neither does one that doesn't parse.
    fn read(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let stored = serde_json::from_str::<StoreFile>(&text).unwrap_or_default();
        let now = state::now_unix();
        // Drop entries older than retention; skip anything unparseable.
        let entries = stored.files.into_iter().filter_map(|(hex, entry)| {
            let hash = u128::from_str_radix(&hex, 16).ok()?;
            (now.saturating_sub(entry.seen) <= self.retention).then_some((hash, entry))
        });
        self.files = entries.collect();
        Ok(())
    }

    /// Change the marks as they are on disk now, not as this store last read them,
    /// and write the result: another window, or `riffnav json viewed`, may have
    /// marked files since. Fails without writing if the store can't be locked, read
    /// or written. A session-only store just applies `f`.
    fn update(&mut self, f: impl FnOnce(&mut Self)) -> io::Result<()> {
        if self.path.is_none() {
            f(self);
            return Ok(());
        }
        let Some(_lock) = state::lock(&self.root) else {
            return Err(io::Error::other(format!(
                "couldn't lock {}",
                self.root.join(".lock").display()
            )));
        };
        self.read()?;
        f(self);
        self.save()?;
        self.prune();
        Ok(())
    }

    pub fn is_viewed(&self, hash: u128) -> bool {
        self.files.contains_key(&hash)
    }

    /// Move marks kept under a legacy hash to the key they have now, given as
    /// pairs of the two.
    pub fn rekey(&mut self, mut hashes: Vec<(u128, u128)>) {
        let stale = |store: &Self, &(legacy, hash): &(u128, u128)| {
            legacy != hash && !store.is_viewed(hash) && store.is_viewed(legacy)
        };
        hashes.retain(|pair| stale(self, pair));
        if hashes.is_empty() {
            return;
        }
        let _ = self.update(|store| {
            for pair in hashes {
                if stale(store, &pair)
                    && let Some(entry) = store.files.remove(&pair.0)
                {
                    store.files.insert(pair.1, entry);
                }
            }
        });
    }

    pub fn count_viewed(&self, hashes: &[u128]) -> usize {
        hashes.iter().filter(|h| self.is_viewed(**h)).count()
    }

    /// Mark `hash` viewed or not in this window and on disk. A change that can't be
    /// saved still stands in this window.
    pub fn mark(&mut self, hash: u128, path: &str, viewed: bool, seen: Option<Seen>) {
        if self.set(hash, path, viewed, seen).is_err() {
            self.apply(hash, path, viewed, None);
        }
    }

    /// Mark `hash` viewed or not, and save it, along with what was `seen` if that's
    /// known. Taking a mark away forgets every version of the file at `path`.
    pub fn set(
        &mut self,
        hash: u128,
        path: &str,
        viewed: bool,
        seen: Option<Seen>,
    ) -> io::Result<()> {
        self.update(|store| store.apply(hash, path, viewed, seen))
    }

    fn apply(&mut self, hash: u128, path: &str, viewed: bool, seen: Option<Seen>) {
        if !viewed {
            self.files.remove(&hash);
            for entry in self.files.values_mut().filter(|e| e.path == path) {
                (entry.old, entry.new, entry.text) = (None, None, None);
            }
            return;
        }
        let mut entry = Entry {
            path: path.to_string(),
            seen: state::now_unix(),
            old: None,
            new: None,
            text: None,
        };
        if let Some(seen) = seen
            && let Some(key) = self.keep(&seen.text)
        {
            let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
                (Some(a), Some(b)) => same_blob(a, b),
                _ => false,
            };
            (entry.old, entry.new) = (seen.old, Some(seen.new));
            // One that goes on from where an earlier one ended, as the next commit
            // does, means both have been seen.
            let others = self.files.iter().filter(|(other, _)| **other != hash);
            let before = others
                .map(|(_, e)| e)
                .filter(|e| e.path == path && e.old.is_some() && same(&e.new, &entry.old))
                .max_by_key(|e| e.seen);
            if let Some(before) = before {
                entry.old = before.old.clone();
            }
            // The latest from the same start is the only one to compare with.
            for other in self.files.values_mut().filter(|e| e.path == path) {
                if same(&other.old, &entry.old) {
                    other.text = None;
                }
            }
            entry.text = Some(key);
        }
        self.files.insert(hash, entry);
    }

    /// Whether an earlier version of `path` is kept.
    pub fn knows(&self, path: &str) -> bool {
        let mut entries = self.files.values();
        entries.any(|e| e.path == path && e.text.is_some())
    }

    /// The version of `path` to compare with, for a diff whose old side is blob
    /// `old`: the latest marked in a diff from the same start, or else the latest.
    pub fn earlier(&self, path: &str, old: Option<&str>) -> Option<Earlier> {
        let entries = self.files.values();
        let entry = entries
            .filter(|e| e.path == path && e.text.is_some())
            .max_by_key(|e| {
                let start = e.old.as_deref().zip(old);
                (start.is_some_and(|(a, b)| same_blob(a, b)), e.seen)
            })?;
        let key = entry.text.as_deref()?;
        // It came from a file anyone could edit, so it's not trusted as a path.
        let valid = key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit());
        let file = self.texts().filter(|_| valid)?.join(key);
        Some(Earlier {
            at: entry.seen,
            old: entry.old.clone(),
            text: std::fs::read_to_string(file).ok()?,
        })
    }

    /// The directory the texts of this scope are in.
    fn texts(&self) -> Option<PathBuf> {
        Some(self.path.as_ref()?.with_extension("seen"))
    }

    /// Write `text` where only the user can read it, and return the name it's under.
    fn keep(&self, text: &str) -> Option<String> {
        let dir = self.texts()?;
        let text = Text::new(text);
        std::fs::create_dir_all(dir.parent()?).ok()?;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir).ok()?;
        // Written aside, as someone may be reading the same text. The lock keeps other
        // writers out, and what an interrupted one leaves is pruned.
        let aside = dir.join("new");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&aside).ok()?;
        file.write_all(text.text.as_bytes()).ok()?;
        std::fs::rename(&aside, dir.join(&text.key)).ok()?;
        Some(text.key)
    }

    /// Delete the texts no mark refers to any more.
    fn prune(&self) {
        let Some(dir) = self.texts() else { return };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let used: HashSet<&str> = self
            .files
            .values()
            .filter_map(|e| e.text.as_deref())
            .collect();
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_none_or(|name| !used.contains(name)) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        if used.is_empty() {
            let _ = std::fs::remove_dir(&dir);
        }
    }

    /// Write the marks out. Writing refreshes the file's mtime so the active branch
    /// survives the next sweep; an emptied scope deletes its file rather than
    /// leaving a husk behind.
    fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if self.files.is_empty() {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let stored = StoreFile {
            repo: self.repo.clone(),
            branch: self.branch.clone(),
            files: self
                .files
                .iter()
                .map(|(h, e)| (format!("{h:032x}"), e.clone()))
                .collect(),
        };
        let json = serde_json::to_vec_pretty(&stored)?;
        if !state::write_atomic(path, &json) {
            return Err(io::Error::other(format!(
                "couldn't write {}",
                path.display()
            )));
        }
        Ok(())
    }
}

/// The stable identity of a file's change: an XXH3-128 hash of
/// [`crate::diff::change_identity`], so neither blob-SHA churn nor a wider or
/// narrower context re-flags a file. 128 bits makes a collision (a wrongly
/// shared viewed mark) a non-issue.
pub fn file_hash(raw: &str) -> u128 {
    XxHash3_128::oneshot(&crate::diff::change_identity(raw))
}

/// The hash marks were keyed on before 1.1.1: the whole diff but its `index`
/// lines, context included. Only read, to carry old marks over.
pub fn legacy_file_hash(raw: &str) -> u128 {
    let mut buf = Vec::with_capacity(raw.len());
    for line in raw.lines() {
        if line.starts_with("index ") {
            continue;
        }
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
    }
    XxHash3_128::oneshot(&buf)
}

#[cfg(test)]
impl ReviewStore {
    /// Build a persistent store pointed at an explicit file, bypassing git scope
    /// detection so the save/load IO path is testable in isolation.
    fn with_path(path: PathBuf) -> Self {
        Self {
            root: path.parent().unwrap().to_path_buf(),
            path: Some(path),
            ..Self::disabled()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    const RAW: &str = "diff --git a/f b/f\nindex 1111111..2222222 100644\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n";

    #[test]
    fn hash_is_stable_for_identical_diffs() {
        assert_eq!(file_hash(RAW), file_hash(RAW));
    }

    /// `+`/`-` shows more or fewer rows: the same change with more context.
    #[test]
    fn hash_ignores_context() {
        let narrow = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@ fn x\n b\n-c\n+C\n d\n";
        let wide =
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,5 +1,5 @@\n a\n b\n-c\n+C\n d\n e\n";
        assert_eq!(file_hash(narrow), file_hash(wide));
        // The same edit on another line is another change.
        let elsewhere = narrow.replace("-2,3 +2,3", "-7,3 +7,3");
        assert_ne!(file_hash(narrow), file_hash(&elsewhere));
        assert_ne!(file_hash(narrow), file_hash(&narrow.replace("+C", "+X")));
        // A missing newline counts on a changed line, not on a context one.
        let eof = |ctx: &str| format!("{narrow}{ctx}");
        assert_eq!(
            file_hash(&eof("\\ No newline at end of file\n")),
            file_hash(narrow)
        );
        let changed_eof = narrow.replace(" d\n", "\\ No newline at end of file\n d\n");
        assert_ne!(file_hash(&changed_eof), file_hash(narrow));
    }

    #[test]
    fn hash_of_a_merge_ignores_context() {
        let narrow = "diff --cc f\n--- a/f\n+++ b/f\n@@@ -2,2 -2,2 +2,3 @@@\n  b\n++C\n  d\n";
        let wide = "diff --cc f\n--- a/f\n+++ b/f\n@@@ -1,3 -1,3 +1,4 @@@\n  a\n  b\n++C\n  d\n";
        assert_eq!(file_hash(narrow), file_hash(wide));
        assert_ne!(file_hash(narrow), file_hash(&narrow.replace("++C", " +C")));
    }

    #[test]
    fn old_marks_move_to_the_new_hash() {
        let mut store = ReviewStore::disabled();
        store.mark(legacy_file_hash(RAW), "f", true, None);
        store.rekey(vec![(legacy_file_hash(RAW), file_hash(RAW))]);
        assert!(store.is_viewed(file_hash(RAW)));
        assert!(!store.is_viewed(legacy_file_hash(RAW)));
    }

    #[test]
    fn hash_ignores_index_line_churn() {
        // Only the blob SHAs on the `index` line differ; the visible change is
        // identical, so the hash — and thus the viewed mark — must not change.
        let churned = RAW.replace("1111111..2222222", "abcdef0..fedcba9");
        assert_ne!(RAW, churned);
        assert_eq!(file_hash(RAW), file_hash(&churned));
    }

    #[test]
    fn hash_changes_when_content_changes() {
        let edited = RAW.replace("+new", "+newer");
        assert_ne!(file_hash(RAW), file_hash(&edited));
    }

    #[test]
    fn a_mark_can_be_set_and_taken_away() {
        let mut store = ReviewStore::disabled();
        let h = file_hash(RAW);
        assert!(!store.is_viewed(h));
        store.mark(h, "f", true, None);
        assert!(store.is_viewed(h));
        store.mark(h, "f", false, None);
        assert!(!store.is_viewed(h));
    }

    #[test]
    fn count_viewed_counts_only_marked() {
        let mut store = ReviewStore::disabled();
        let a = file_hash("a");
        let b = file_hash("b");
        store.mark(a, "a", true, None);
        assert_eq!(store.count_viewed(&[a, b]), 1);
    }

    #[test]
    fn disabled_store_never_records_a_path() {
        let mut store = ReviewStore::disabled();
        store.mark(file_hash(RAW), "f", true, None);
        assert!(store.path.is_none());
    }

    #[test]
    fn save_persists_and_empties_clean_up() {
        let dir = TempDir::new("review");
        let path = dir.join("nested").join("scope.json");
        let mut store = ReviewStore::with_path(path.clone());
        let hash = file_hash(RAW);

        store.mark(hash, "f", true, None);
        let text = std::fs::read_to_string(&path).expect("file written");
        let parsed: StoreFile = serde_json::from_str(&text).expect("valid json");
        assert!(parsed.files.contains_key(&format!("{hash:032x}")));

        store.mark(hash, "f", false, None);
        assert!(!path.exists());
    }

    /// Two windows, or a window and `riffnav json viewed`, on one branch.
    #[test]
    fn a_mark_made_elsewhere_survives_our_next_one() {
        let dir = TempDir::new("review-shared");
        let path = dir.join("scope.json");
        let mut ours = ReviewStore::with_path(path.clone());
        let mut theirs = ReviewStore::with_path(path);
        let (a, b) = (file_hash("a"), file_hash("b"));

        theirs.set(a, "a", true, None).unwrap();
        ours.mark(b, "b", true, None);
        assert!(ours.is_viewed(a), "read back with our own write");
        theirs.reload();
        assert!(theirs.is_viewed(a) && theirs.is_viewed(b));

        theirs.set(a, "a", false, None).unwrap();
        ours.reload();
        assert!(!ours.is_viewed(a) && ours.is_viewed(b));
    }
}
