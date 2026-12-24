//! Moving comments with their code when the file is edited after they were
//! written.
//!
//! A comment records a snapshot of its side of the file (see [`super::snapshot`]).
//! When that side now reads differently, the snapshot is diffed against it: a line
//! that survived maps exactly, and the comment moves there. A line that was
//! rewritten moves to its replacement, one that was deleted to the nearest line
//! left, and either way the comment is marked outdated rather than passed off as
//! being about code it never saw. The new line and snapshot are stored, so
//! successive edits chain.
//!
//! A comment without a snapshot (written before snapshots, or swept) looks for its
//! line's text near where it was, and stays put if it isn't found.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};

use super::content::{BlobReader, FileBlobs};
use super::snapshot::Text;
use super::{Comment, CommentStore, Side};

/// A diff of two versions of a file that takes longer than this is cut short;
/// the lines it didn't get to read as changed.
const DIFF_DEADLINE: Duration = Duration::from_millis(500);

/// How far from its old line a comment without a snapshot looks for its text.
const SEARCH_LINES: u32 = 100;

/// Where a line went.
#[derive(Debug, PartialEq, Eq)]
pub struct Moved {
    pub line: u32,
    /// The line itself didn't survive: this is its replacement, or the nearest
    /// line that did.
    pub outdated: bool,
}

/// Where line `line` (1-based) of `old` is in `new`. `None` if `old` has no such
/// line or `new` has no lines at all.
#[cfg(test)]
pub fn map_line(old: &str, new: &str, line: u32) -> Option<Moved> {
    map_with(&LineDiff::new(old, new), line)
}

/// A diff of two versions of a file, line by line.
pub struct LineDiff {
    ops: Vec<DiffOp>,
    old_len: usize,
    new_len: usize,
}

impl LineDiff {
    pub fn new(old: &str, new: &str) -> Self {
        let old: Vec<&str> = old.lines().collect();
        let new: Vec<&str> = new.lines().collect();
        let deadline = Some(Instant::now() + DIFF_DEADLINE);
        Self {
            ops: capture_diff_slices_deadline(Algorithm::Patience, &old, &new, deadline),
            old_len: old.len(),
            new_len: new.len(),
        }
    }
}

/// [`map_line`] over a diff already made.
fn map_with(diff: &LineDiff, line: u32) -> Option<Moved> {
    let at = (line as usize)
        .checked_sub(1)
        .filter(|&i| i < diff.old_len)?;
    if diff.new_len == 0 {
        return None;
    }
    let op = diff.ops.iter().find(|op| op.old_range().contains(&at))?;
    let (index, outdated) = match *op {
        DiffOp::Equal {
            old_index,
            new_index,
            ..
        } => (new_index + at - old_index, false),
        // Rewritten: to the same place in what replaced it, or its last line.
        DiffOp::Replace {
            old_index,
            new_index,
            new_len,
            ..
        } => (new_index + (at - old_index).min(new_len - 1), true),
        // Deleted: to the line that now follows, or precedes at the end.
        DiffOp::Delete { new_index, .. } => (new_index.min(diff.new_len - 1), true),
        DiffOp::Insert { .. } => unreachable!("an insert covers no old line"),
    };
    Some(Moved {
        line: index as u32 + 1,
        outdated,
    })
}

/// Where a comment's lines are now: `start` is `None` for a single one.
#[derive(Debug, PartialEq, Eq)]
struct Place {
    start: Option<u32>,
    line: u32,
    outdated: bool,
}

/// Where lines `start` to `line` of the old text are in the new one: the ones that
/// survived and what replaced the others, with anything written in between. Lines
/// deleted at either end just shorten it. If all of them were, it's the one line
/// [`map_with`] gives the last.
fn map_range(diff: &LineDiff, start: Option<u32>, line: u32) -> Option<Place> {
    let last = map_with(diff, line)?;
    let single = Place {
        start: None,
        line: last.line,
        outdated: last.outdated,
    };
    let Some(first) = start.and_then(|n| (n as usize).checked_sub(1)) else {
        return Some(single);
    };
    let end = line as usize; // Counted from 0, the line after the last.
    let mut kept: Option<(usize, usize)> = None;
    let mut outdated = false;
    for op in &diff.ops {
        let old = op.old_range();
        let (from, to) = (old.start.max(first), old.end.min(end));
        if from >= to {
            continue;
        }
        let new = op.new_range();
        let part = match op {
            DiffOp::Equal { .. } => (new.start + from - old.start, new.start + to - old.start),
            DiffOp::Replace { .. } => {
                outdated = true;
                let at = |i: usize| new.start + (i - old.start).min(new.len() - 1);
                // All of the replacement, if the last line replaced is in here.
                let stop = if to == old.end {
                    new.end
                } else {
                    at(to - 1) + 1
                };
                (at(from), stop)
            }
            _ => {
                outdated = true;
                continue;
            }
        };
        kept = Some((kept.map_or(part.0, |(from, _)| from), part.1));
    }
    let Some((from, to)) = kept else {
        return Some(single);
    };
    Some(Place {
        start: (to - from > 1).then_some(from as u32 + 1),
        line: to as u32,
        outdated,
    })
}

/// The line of `text` nearest `line` that reads as `code` does, within
/// [`SEARCH_LINES`]. A line too short to tell apart from others (a lone brace)
/// isn't looked for.
pub fn find_near(text: &str, code: &str, line: u32) -> Option<u32> {
    let code = code.trim();
    if code.chars().filter(|c| c.is_alphanumeric()).count() < 3 {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let at = line as i64;
    (1..=lines.len() as i64)
        .filter(|n| (n - at).unsigned_abs() <= u64::from(SEARCH_LINES))
        .filter(|&n| lines[n as usize - 1].trim() == code)
        .min_by_key(|n| (n - at).abs())
        .map(|n| n as u32)
}

/// How a comment changes to follow its code.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    start: Option<u32>,
    line: u32,
    text: Arc<Text>,
    code: Option<String>,
    outdated: bool,
    diff_hash: String,
}

/// The files of the diff on screen, and what each side of them holds now.
pub struct Current<'r> {
    files: HashMap<String, FileBlobs>,
    reader: RefCell<&'r mut BlobReader>,
    /// Diffs made so far, by the keys of the texts diffed: planning outside the
    /// store's lock makes them, so applying under it doesn't have to.
    diffs: RefCell<HashMap<(String, String), Rc<LineDiff>>>,
}

impl<'r> Current<'r> {
    pub fn new(files: impl IntoIterator<Item = FileBlobs>, reader: &'r mut BlobReader) -> Self {
        Self {
            files: files.into_iter().map(|f| (f.path.clone(), f)).collect(),
            reader: RefCell::new(reader),
            diffs: RefCell::default(),
        }
    }

    /// Read what every thread in `store` needs, in one go.
    pub fn prefetch(&self, store: &CommentStore) {
        let mut wants = Vec::new();
        for c in roots(store) {
            if let Some(f) = self.files.get(&c.file)
                && let Some((path, id)) = side_of(f, c.side)
            {
                wants.push((path, id));
            }
        }
        self.reader.borrow_mut().read(&wants);
    }

    /// What `side` of `file` holds now, if that can be told.
    pub fn text(&self, file: &str, side: Side) -> Option<Arc<Text>> {
        let (path, id) = side_of(self.files.get(file)?, side)?;
        self.reader.borrow_mut().get(path, id)
    }

    /// The hash of `file`'s diff, as comments record it.
    pub fn diff_hash(&self, file: &str) -> Option<&str> {
        self.files.get(file).map(|f| f.diff_hash.as_str())
    }

    /// Whether any thread in `store` would move.
    pub fn needs(&self, store: &CommentStore) -> bool {
        roots(store).any(|c| self.plan(store, c).is_some())
    }

    /// Move every thread in `store` whose code moved, replies and all. Returns
    /// how many did. Run it inside [`CommentStore::update`], so it applies to the
    /// store as it is, after [`Self::needs`] outside it, so the diffs are made.
    pub fn apply(&self, store: &mut CommentStore) -> usize {
        let plans: Vec<(String, Change)> = roots(store)
            .filter_map(|c| Some((c.id.clone(), self.plan(store, c)?)))
            .collect();
        for (root, change) in &plans {
            store.snapshots().save(&change.text);
            let (file, side) = store
                .get(root)
                .map(|c| (c.file.clone(), c.side))
                .expect("planned from the store");
            for id in store.thread_ids(root) {
                store.edit(&id, |c| {
                    c.file.clone_from(&file);
                    c.side = side;
                    c.start_line = change.start;
                    c.line = change.line;
                    c.snapshot = Some(change.text.key.clone());
                    c.code.clone_from(&change.code);
                    c.outdated = change.outdated;
                    c.diff_hash = Some(change.diff_hash.clone());
                });
            }
        }
        plans.len()
    }

    /// The diff from the text stored under `then` to `now`, made once.
    fn diff(&self, store: &CommentStore, then: &str, now: &Text) -> Option<Rc<LineDiff>> {
        let key = (then.to_string(), now.key.clone());
        if let Some(diff) = self.diffs.borrow().get(&key) {
            return Some(diff.clone());
        }
        let old = store.snapshots().load(then)?;
        let diff = Rc::new(LineDiff::new(&old, &now.text));
        self.diffs.borrow_mut().insert(key, diff.clone());
        Some(diff)
    }

    /// How `c` changes to follow its code, or `None` if it stays as it is.
    fn plan(&self, store: &CommentStore, c: &Comment) -> Option<Change> {
        let now = self.text(&c.file, c.side)?;
        let diff_hash = self.diff_hash(&c.file)?.to_string();
        let change = |start: Option<u32>, line: u32, code: Option<String>, outdated| Change {
            start,
            line,
            text: now.clone(),
            code,
            outdated,
            diff_hash: diff_hash.clone(),
        };
        if c.snapshot.as_deref() == Some(now.key.as_str()) {
            // This side reads as it did, though the diff changed (the other side
            // did): the note is still on the code it was about, so it's no
            // longer flagged as on changed code.
            let stale = c.diff_hash.as_ref().is_some_and(|h| *h != diff_hash);
            return stale.then(|| change(c.start_line, c.line, c.code.clone(), c.outdated));
        }
        if let Some(diff) = c
            .snapshot
            .as_deref()
            .and_then(|then| self.diff(store, then, &now))
        {
            let moved = map_range(&diff, c.start_line, c.line)?;
            let code = match moved.outdated {
                // What was commented on, not what replaced it.
                true => c.code.clone(),
                false => now.line(moved.line).map(str::to_string),
            };
            return Some(change(
                moved.start,
                moved.line,
                code,
                c.outdated || moved.outdated,
            ));
        }
        if let Some(code) = &c.code
            && let Some(line) = find_near(&now.text, code, c.line)
        {
            // Only the last line's text is known, so the others go along with it.
            let start = c
                .start_line
                .map(|start| line.saturating_sub(c.line - start));
            let start = start.filter(|start| (1..line).contains(start));
            return Some(change(start, line, Some(code.clone()), c.outdated));
        }
        // Written before snapshots, against this very diff: the file is as the
        // comment saw it, so it can start following from here.
        if c.diff_hash.as_deref() == Some(diff_hash.as_str()) {
            let code = now.line(c.line)?.to_string();
            return Some(change(c.start_line, c.line, Some(code), c.outdated));
        }
        None
    }

    /// Fill in what a new comment on `side`/`line` of `file` follows its code by:
    /// the snapshot (saved to `store`'s) and the line's text.
    pub fn stamp(&self, store: &CommentStore, c: &mut Comment) {
        let Some(now) = self.text(&c.file, c.side) else {
            return;
        };
        store.snapshots().save(&now);
        c.snapshot = Some(now.key.clone());
        c.code = now.line(c.line).map(str::to_string);
    }
}

/// The comments that place a thread: every other one renders at its root's.
fn roots(store: &CommentStore) -> impl Iterator<Item = &Comment> {
    store
        .all()
        .iter()
        .filter(move |c| std::ptr::eq(store.root_of(c), *c))
}

/// Where to read `side` of `f`: the work-tree path, and the blob.
fn side_of(f: &FileBlobs, side: Side) -> Option<(Option<&str>, &str)> {
    match side {
        Side::Old => Some((None, f.old_blob.as_deref()?)),
        Side::New => Some((f.new_path.as_deref(), f.new_blob.as_deref()?)),
    }
}

/// Copy `parent`'s thread anchor onto a reply to it, so the reply moves with it.
pub fn inherit(store: &CommentStore, parent: &Comment, reply: &mut Comment) {
    let root = store.root_of(parent);
    reply.file.clone_from(&root.file);
    reply.side = root.side;
    reply.start_line = root.start_line;
    reply.line = root.line;
    reply.diff_hash.clone_from(&root.diff_hash);
    reply.snapshot.clone_from(&root.snapshot);
    reply.code.clone_from(&root.code);
    reply.outdated = root.outdated;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comment::testing::note;
    use crate::testing::Repo;

    const BEFORE: &str = "fn a() {\n    one();\n    two();\n    three();\n}\n";

    #[test]
    fn a_line_moves_down_when_lines_are_inserted_above_it() {
        let after = "// header\n// more\nfn a() {\n    one();\n    two();\n    three();\n}\n";
        assert_eq!(
            map_line(BEFORE, after, 3),
            Some(Moved {
                line: 5,
                outdated: false
            })
        );
    }

    #[test]
    fn a_line_moves_up_when_lines_above_it_are_deleted() {
        let after = "fn a() {\n    three();\n}\n";
        assert_eq!(
            map_line(BEFORE, after, 4),
            Some(Moved {
                line: 2,
                outdated: false
            })
        );
    }

    #[test]
    fn an_edited_line_moves_to_its_replacement_and_is_outdated() {
        let after = "fn a() {\n    one();\n    TWO(2);\n    three();\n}\n";
        assert_eq!(
            map_line(BEFORE, after, 3),
            Some(Moved {
                line: 3,
                outdated: true
            })
        );
        // Rewritten into more lines, further down.
        let after = "// x\nfn a() {\n    one();\n    t(\n      2);\n    three();\n}\n";
        assert_eq!(map_line(BEFORE, after, 3).unwrap().line, 4);
    }

    #[test]
    fn a_deleted_line_moves_to_the_nearest_survivor_and_is_outdated() {
        let after = "fn a() {\n    one();\n    three();\n}\n";
        assert_eq!(
            map_line(BEFORE, after, 3),
            Some(Moved {
                line: 3,
                outdated: true
            })
        );
        // The last line deleted: there's nothing after it, so the one before.
        let after = "fn a() {\n    one();\n    two();\n    three();\n";
        assert_eq!(map_line(BEFORE, after, 5).unwrap().line, 4);
        assert_eq!(map_line(BEFORE, "", 3), None, "nothing left to land on");
    }

    #[test]
    fn find_near_takes_the_closest_match_and_skips_bare_punctuation() {
        let text = "x();\nkeep();\ny();\nz();\nkeep();\n";
        assert_eq!(find_near(text, "  keep();", 4), Some(5));
        assert_eq!(find_near(text, "keep();", 1), Some(2));
        assert_eq!(find_near(text, "gone();", 1), None);
        assert_eq!(find_near("}\n}\n", "}", 1), None);
    }

    /// A store and a reader over files whose texts are given directly: the
    /// reader is primed so no git runs.
    struct Fixture {
        store: CommentStore,
        reader: BlobReader,
        files: Vec<FileBlobs>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                store: CommentStore::disabled(),
                reader: BlobReader::new(None),
                files: Vec::new(),
            }
        }

        /// Make `f.rs` read `old` and `new` on its two sides now.
        fn sides(&mut self, old: &str, new: &str) {
            let (o, n) = (Text::new(old), Text::new(new));
            self.reader.prime(&o.key, o.text.clone());
            self.reader.prime(&n.key, n.text.clone());
            self.files = vec![FileBlobs {
                path: "f.rs".to_string(),
                new_path: Some("f.rs".to_string()),
                old_blob: Some(o.key),
                new_blob: Some(n.key),
                diff_hash: format!("{:032x}", crate::review::file_hash(&format!("{old}{new}"))),
            }];
        }

        fn add(&mut self, side: Side, line: u32) -> String {
            let current = Current::new(self.files.clone(), &mut self.reader);
            let mut c = Comment {
                side,
                created: 1,
                ..note("f.rs", line, "x")
            };
            current.stamp(&self.store, &mut c);
            self.store.add(c)
        }

        fn follow(&mut self) -> usize {
            let current = Current::new(self.files.clone(), &mut self.reader);
            current.prefetch(&self.store);
            current.apply(&mut self.store)
        }

        fn at(&self, id: &str) -> (u32, bool) {
            let c = self.store.get(id).unwrap();
            (c.line, c.outdated)
        }
    }

    /// Where lines 2 to 4 of `one()`, `two()`, `three()` inside a function went.
    fn range(after: &str) -> (Option<u32>, u32, bool) {
        let place = map_range(&LineDiff::new(BEFORE, after), Some(2), 4).unwrap();
        (place.start, place.line, place.outdated)
    }

    #[test]
    fn a_range_moves_whole_and_takes_in_what_is_written_inside_it() {
        let after = "// x\nfn a() {\n    one();\n    two();\n    three();\n}\n";
        assert_eq!(range(after), (Some(3), 5, false));
        let after = "fn a() {\n    one();\n    more();\n    two();\n    three();\n}\n";
        assert_eq!(range(after), (Some(2), 5, false));
        // Written just outside it, on either side, it isn't.
        let after = "fn a() {\n    x();\n    one();\n    two();\n    three();\n    y();\n}\n";
        assert_eq!(range(after), (Some(3), 5, false));
    }

    #[test]
    fn a_range_keeps_what_survives_an_edit_and_is_outdated() {
        assert_eq!(
            range("fn a() {\n    two();\n    three();\n}\n"),
            (Some(2), 3, true)
        );
        assert_eq!(
            range("fn a() {\n    one();\n    two();\n}\n"),
            (Some(2), 3, true)
        );
        assert_eq!(range("fn a() {\n    two();\n}\n"), (None, 2, true));
        // Rewritten at the end, into more lines.
        let after = "fn a() {\n    one();\n    two();\n    t(\n      3);\n}\n";
        assert_eq!(range(after), (Some(2), 5, true));
        // All gone: the line after it, as for a single line.
        assert_eq!(range("fn a() {\n}\n"), (None, 2, true));
    }

    #[test]
    fn a_thread_on_a_range_moves_with_its_replies() {
        let mut fx = Fixture::new();
        fx.sides("", BEFORE);
        let id = fx.add(Side::New, 4);
        fx.store.edit(&id, |c| c.start_line = Some(2));
        let mut reply = note("", 0, "reply");
        reply.reply_to = Some(id.clone());
        let root = fx.store.get(&id).unwrap().clone();
        inherit(&fx.store, &root, &mut reply);
        let reply = fx.store.add(reply);
        fx.sides("", &format!("// 1\n{BEFORE}"));
        assert_eq!(fx.follow(), 1);
        for id in [&id, &reply] {
            assert_eq!(fx.store.get(id).unwrap().lines(), "3-5");
        }
    }

    #[test]
    fn successive_edits_chain() {
        let mut fx = Fixture::new();
        fx.sides("", BEFORE);
        let id = fx.add(Side::New, 3);
        assert_eq!(fx.follow(), 0, "nothing moved yet");

        fx.sides("", &format!("// 1\n{BEFORE}"));
        assert_eq!(fx.follow(), 1);
        assert_eq!(fx.at(&id), (4, false));

        // The next edit maps from the last one, not from the first.
        fx.sides("", &format!("// 0\n// 1\n// 1b\n{BEFORE}"));
        fx.follow();
        assert_eq!(fx.at(&id), (6, false));
        assert_eq!(
            fx.store.get(&id).unwrap().code.as_deref(),
            Some("    two();")
        );

        // Now the line itself goes; the note stays, outdated, and stays so.
        fx.sides(
            "",
            "// 0\n// 1\n// 1b\nfn a() {\n    one();\n    three();\n}\n",
        );
        fx.follow();
        assert_eq!(fx.at(&id), (6, true));
        fx.sides("", "// 0\n// 1b\nfn a() {\n    one();\n    three();\n}\n");
        fx.follow();
        assert_eq!(fx.at(&id), (5, true));
    }

    /// Only the other side changed: the note stays put and stops being flagged
    /// as on changed code.
    #[test]
    fn an_unchanged_side_only_takes_the_new_diff_hash() {
        let mut fx = Fixture::new();
        fx.sides(BEFORE, "new\n");
        let id = fx.add(Side::Old, 4);
        fx.store
            .edit(&id, |c| c.diff_hash = Some("then".to_string()));
        fx.sides(BEFORE, "newer\n");
        assert_eq!(fx.follow(), 1);
        let c = fx.store.get(&id).unwrap();
        assert_eq!((c.line, c.outdated), (4, false));
        assert_eq!(c.diff_hash.as_deref(), Some(fx.files[0].diff_hash.as_str()));
        assert_eq!(fx.follow(), 0, "settled");
    }

    #[test]
    fn the_old_side_maps_against_the_pre_image() {
        let mut fx = Fixture::new();
        fx.sides(BEFORE, "new\n");
        let id = fx.add(Side::Old, 4);
        fx.sides(&format!("// moved\n{BEFORE}"), "new\n");
        assert_eq!(fx.follow(), 1);
        assert_eq!(fx.at(&id), (5, false));
    }

    #[test]
    fn a_reply_moves_with_its_thread() {
        let mut fx = Fixture::new();
        fx.sides("", BEFORE);
        let root = fx.add(Side::New, 3);
        let mut reply = note("f.rs", 1, "reply");
        inherit(&fx.store, fx.store.get(&root).unwrap(), &mut reply);
        reply.reply_to = Some(root.clone());
        fx.store.add(reply);
        fx.sides("", &format!("// 1\n{BEFORE}"));
        assert_eq!(fx.follow(), 1, "one thread moved");
        assert_eq!(fx.store.threads("f.rs")[0].0.line, 4);
        assert_eq!(fx.store.threads("f.rs")[0].1.len(), 2);
        let lines: Vec<u32> = fx.store.all().iter().map(|c| c.line).collect();
        assert_eq!(lines, [4, 4], "the reply is stored where it renders");
    }

    /// No snapshot: the stored line text is looked for near the old line, and a
    /// comment with neither stays put.
    #[test]
    fn a_comment_without_a_snapshot_finds_its_line_by_text() {
        let mut fx = Fixture::new();
        fx.sides("", &format!("// 1\n// 2\n{BEFORE}"));
        let found = fx.store.add(Comment {
            code: Some("    two();".to_string()),
            created: 1,
            ..note("f.rs", 3, "a")
        });
        let lost = fx.store.add(Comment {
            created: 2,
            diff_hash: Some("stale".to_string()),
            ..note("f.rs", 3, "b")
        });
        assert_eq!(fx.follow(), 1);
        assert_eq!(fx.at(&found), (5, false));
        assert!(
            fx.store.get(&found).unwrap().snapshot.is_some(),
            "and now follows"
        );
        assert_eq!(fx.at(&lost), (3, false));
        assert_eq!(fx.store.get(&lost).unwrap().snapshot, None);
    }

    /// One written before snapshots, against the diff still on screen, starts
    /// following from where it is.
    #[test]
    fn a_comment_on_an_unchanged_diff_is_adopted() {
        let mut fx = Fixture::new();
        fx.sides("", BEFORE);
        let hash = fx.files[0].diff_hash.clone();
        let id = fx.store.add(Comment {
            diff_hash: Some(hash),
            ..note("f.rs", 3, "a")
        });
        assert_eq!(fx.follow(), 1);
        assert_eq!(
            fx.store.get(&id).unwrap().code.as_deref(),
            Some("    two();")
        );
        fx.sides("", &format!("// 1\n{BEFORE}"));
        fx.follow();
        assert_eq!(fx.at(&id), (4, false));
    }

    /// Through a real repo: the comment written against the work tree follows an
    /// edit of it, and the store on disk says so.
    #[test]
    fn a_comment_follows_an_edit_of_the_work_tree_through_the_store() {
        let repo = Repo::new();
        repo.commit("f.rs", BEFORE);
        repo.write("f.rs", &BEFORE.replace("one", "uno"));
        let diff = |repo: &Repo| {
            let raw = String::from_utf8(repo.run(&["diff"]).stdout).unwrap();
            crate::diff::parse(&raw)
                .iter()
                .map(FileBlobs::of)
                .collect::<Vec<_>>()
        };
        let path = repo.0.join("state").join("scope.json");
        let mut store = CommentStore::with_path(path.clone());
        let mut reader = BlobReader::new(Some(repo.0.to_path_buf()));
        let current = Current::new(diff(&repo), &mut reader);
        let mut c = note("f.rs", 3, "why two?");
        current.stamp(&store, &mut c);
        let id = store.update(|s| s.add(c)).unwrap();

        repo.write(
            "f.rs",
            &format!("use x;\n\n{}", BEFORE.replace("one", "uno")),
        );
        let mut fresh = CommentStore::with_path(path.clone());
        fresh.reload();
        let mut reader = BlobReader::new(Some(repo.0.to_path_buf()));
        let current = Current::new(diff(&repo), &mut reader);
        assert!(current.needs(&fresh));
        assert_eq!(fresh.update(|s| current.apply(s)).unwrap(), 1);
        assert!(!current.needs(&fresh), "and it's settled");

        let mut disk = CommentStore::with_path(path);
        disk.reload();
        let c = disk.get(&id).unwrap();
        assert_eq!((c.line, c.outdated), (5, false));
        assert_eq!(c.code.as_deref(), Some("    two();"));
    }
}
