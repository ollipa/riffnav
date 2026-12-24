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
//! Outside a git repo (e.g. an arbitrary diff piped in) the store is
//! session-only: toggling still works, nothing persists.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use twox_hash::XxHash3_128;

use crate::state::{self, DAY_SECS};

/// One reviewed file: enough to prune by age and to make the on-disk file
/// human-readable when debugging.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    path: String,
    /// Unix seconds when this file was last marked viewed.
    seen: u64,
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
        let store = Self::open(retention_days);
        if let Some(path) = &store.path {
            // Reap branch files we haven't touched in `retention`, but never the one
            // we're about to use — opening a branch counts as keeping it alive.
            state::sweep(&store.root, store.retention, path);
        }
        store
    }

    /// [`Self::load`] without the sweep, for a command that only looks.
    pub fn open(retention_days: u64) -> Self {
        let (Some((repo, branch)), Some(root)) = (state::detect_scope(), state::dir("viewed"))
        else {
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
        self.save()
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

    /// Flip the viewed state of `hash`, returning the new state (`true` = now
    /// viewed). A mark that can't be saved still stands in this window.
    pub fn toggle(&mut self, hash: u128, path: &str) -> bool {
        let viewed = !self.is_viewed(hash);
        if self.set(hash, path, viewed).is_err() {
            self.apply(hash, path, viewed);
        }
        viewed
    }

    /// Mark `hash` viewed or not, and save it. `path` is recorded for
    /// readability/GC.
    pub fn set(&mut self, hash: u128, path: &str, viewed: bool) -> io::Result<()> {
        self.update(|store| store.apply(hash, path, viewed))
    }

    fn apply(&mut self, hash: u128, path: &str, viewed: bool) {
        if viewed {
            let entry = Entry {
                path: path.to_string(),
                seen: state::now_unix(),
            };
            self.files.insert(hash, entry);
        } else {
            self.files.remove(&hash);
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
        store.toggle(legacy_file_hash(RAW), "f");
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
    fn toggle_round_trips_and_reports_state() {
        let mut store = ReviewStore::disabled();
        let h = file_hash(RAW);
        assert!(!store.is_viewed(h));
        assert!(store.toggle(h, "f")); // now viewed
        assert!(store.is_viewed(h));
        assert!(!store.toggle(h, "f")); // back to unviewed
        assert!(!store.is_viewed(h));
    }

    #[test]
    fn count_viewed_counts_only_marked() {
        let mut store = ReviewStore::disabled();
        let a = file_hash("a");
        let b = file_hash("b");
        store.toggle(a, "a");
        assert_eq!(store.count_viewed(&[a, b]), 1);
    }

    #[test]
    fn disabled_store_never_records_a_path() {
        let mut store = ReviewStore::disabled();
        store.toggle(file_hash(RAW), "f");
        assert!(store.path.is_none());
    }

    #[test]
    fn save_persists_and_empties_clean_up() {
        let dir = TempDir::new("review");
        let path = dir.join("nested").join("scope.json");
        let mut store = ReviewStore::with_path(path.clone());
        let hash = file_hash(RAW);

        store.toggle(hash, "f");
        let text = std::fs::read_to_string(&path).expect("file written");
        let parsed: StoreFile = serde_json::from_str(&text).expect("valid json");
        assert!(parsed.files.contains_key(&format!("{hash:032x}")));

        store.toggle(hash, "f");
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

        theirs.set(a, "a", true).unwrap();
        assert!(ours.toggle(b, "b"));
        assert!(ours.is_viewed(a), "read back with our own write");
        theirs.reload();
        assert!(theirs.is_viewed(a) && theirs.is_viewed(b));

        theirs.set(a, "a", false).unwrap();
        ours.reload();
        assert!(!ours.is_viewed(a) && ours.is_viewed(b));
    }
}
