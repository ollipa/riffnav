//! What changed in a file since it was last marked viewed.
//!
//! A mark keeps the text the file had on the diff's new side, and the blob it had on
//! the old one ([`Seen`]). When the file has changed, the two versions are compared,
//! as a diff like any other.
//!
//! What came in from the base branch in the meantime isn't part of the change under
//! review. So whatever turns the old side as it was into the old side as it is now is
//! first applied to the text that was seen ([`carry`]). A change there that touches
//! what the branch itself changed can't be told apart, and shows up as new.

use std::ops::Range;

use similar::{Algorithm, DiffTag, capture_diff_slices, group_diff_ops};

use crate::comment::content::{BlobReader, blob_ids};
use crate::comment::snapshot::Text;
use crate::diff::{FileDiff, strip_ansi};

/// Lines of context around a change.
const CONTEXT: usize = 3;
/// How much of a function's first line git puts in a hunk's header.
const FUNCTION_BYTES: usize = 80;

/// The blob of a side that doesn't exist: the old one of an added file, or the new
/// one of a deleted file.
pub const NO_BLOB: &str = "";

/// What was on screen when a file was marked viewed.
#[derive(Debug, Clone)]
pub struct Seen {
    /// The old side's blob, or `None` if it can't be told, as in a merge.
    pub old: Option<String>,
    pub new: String,
    /// The new side, empty for a deleted file.
    pub text: String,
}

impl Seen {
    /// What to remember of `file`, one of `files`. `None` if its new side can't be
    /// read as the text the diff was made from: a binary or very big file, a
    /// submodule, or one that has been written to since.
    pub fn of(file: &FileDiff, files: &[FileDiff], reader: &mut BlobReader) -> Option<Self> {
        let (old, new) = sides(file, files)?;
        let text = match new.as_str() {
            NO_BLOB => String::new(),
            id => reader.get(file.new_path.as_deref(), id)?.text.clone(),
        };
        Some(Self { old, new, text })
    }
}

/// The blobs on each side of `file`, one of `files`. `None` if its new side has none
/// to compare by.
pub fn sides(file: &FileDiff, files: &[FileDiff]) -> Option<(Option<String>, String)> {
    // A file that became a symlink has two entries, and neither goes on from the other.
    let entries = files.iter().filter(|other| other.path() == file.path());
    if entries.count() != 1 || is_submodule(file) {
        return None;
    }
    let (old, new) = blob_ids(&file.raw);
    let missing = |path: &Option<String>| path.is_none().then(|| NO_BLOB.to_string());
    Some((
        missing(&file.old_path).or(old),
        missing(&file.new_path).or(new)?,
    ))
}

fn is_submodule(file: &FileDiff) -> bool {
    let mut above = file.raw.lines().take_while(|line| !line.starts_with("@@"));
    above.any(|line| line.ends_with(" 160000"))
}

/// Whether two ids name the same blob, as each can be cut to another length.
pub fn same_blob(a: &str, b: &str) -> bool {
    match a.is_empty() || b.is_empty() {
        true => a == b,
        false => a.starts_with(b) || b.starts_with(a),
    }
}

/// A file's lines, with their line endings.
fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// `seen`, with what changed between `base` and `base_now` applied where `seen` still
/// has the lines of `base`.
pub fn carry(seen: &str, base: &str, base_now: &str) -> String {
    let (seen, base, now) = (lines(seen), lines(base), lines(base_now));
    // The runs of `base` still in `seen`, and where.
    let kept: Vec<(Range<usize>, usize)> = capture_diff_slices(Algorithm::Myers, &base, &seen)
        .into_iter()
        .filter(|op| op.tag() == DiffTag::Equal)
        .map(|op| (op.old_range(), op.new_range().start))
        .collect();
    let place = |from: &Range<usize>| {
        let (run, at) = kept.iter().find(|(run, at)| {
            if !from.is_empty() {
                return run.start <= from.start && from.end <= run.end;
            }
            // New lines right beside a change of the branch could go on either side of it.
            let first = from.start == 0 && run.start == 0 && *at == 0;
            let last = run.end == base.len() && at + run.len() == seen.len();
            (run.start < from.start || first) && (from.end < run.end || last && from.end == run.end)
        })?;
        let start = at + from.start - run.start;
        Some(start..start + from.len())
    };
    let mut out = String::new();
    let mut done = 0;
    for op in capture_diff_slices(Algorithm::Myers, &base, &now) {
        if op.tag() == DiffTag::Equal {
            continue;
        }
        if let Some(at) = place(&op.old_range()) {
            out.extend(seen[done..at.start].iter().copied());
            out.extend(now[op.new_range()].iter().copied());
            done = at.end;
        }
    }
    out.extend(seen[done..].iter().copied());
    out
}

/// The diff from one version of `file` to another, as git would write it. It has the
/// paths of `file`, whatever they were before.
pub fn compare(file: &FileDiff, old: &str, new: &str) -> FileDiff {
    let (old_lines, new_lines) = (lines(old), lines(new));
    // The blobs aren't in the repository, but name what's compared.
    let mut raw = format!(
        "diff --git a/file b/file\nindex {}..{}\n--- a/file\n+++ b/file\n",
        Text::new(old).key,
        Text::new(new).key
    );
    let (mut additions, mut deletions) = (0, 0);
    let ops = capture_diff_slices(Algorithm::Myers, &old_lines, &new_lines);
    for ops in group_diff_ops(ops, CONTEXT) {
        let (Some(first), Some(last)) = (ops.first(), ops.last()) else {
            continue;
        };
        let old = first.old_range().start..last.old_range().end;
        let new = first.new_range().start..last.new_range().end;
        raw += &format!("@@ -{} +{} @@", range(&old), range(&new));
        if let Some(function) = function_above(&old_lines[..old.start]) {
            raw.push(' ');
            raw += function;
        }
        raw.push('\n');
        for op in &ops {
            let changed = op.tag() != DiffTag::Equal;
            for line in &old_lines[op.old_range()] {
                push(&mut raw, if changed { '-' } else { ' ' }, line);
            }
            if changed {
                deletions += op.old_range().len() as u32;
                additions += op.new_range().len() as u32;
                for line in &new_lines[op.new_range()] {
                    push(&mut raw, '+', line);
                }
            }
        }
    }
    FileDiff {
        additions,
        deletions,
        raw,
        ..file.clone()
    }
}

fn push(raw: &mut String, mark: char, line: &str) {
    raw.push(mark);
    raw.push_str(line);
    if !line.ends_with('\n') {
        raw.push_str("\n\\ No newline at end of file\n");
    }
}

/// A side's range in a hunk header. One with no lines names the line before it.
fn range(lines: &Range<usize>) -> String {
    match lines.len() {
        0 => format!("{},0", lines.start),
        1 => format!("{}", lines.start + 1),
        len => format!("{},{len}", lines.start + 1),
    }
}

/// The line git takes for the start of the function a hunk is in: the nearest one
/// `above` it that isn't indented.
fn function_above<'a>(above: &[&'a str]) -> Option<&'a str> {
    let starts =
        |line: &&&str| line.starts_with(|c: char| c.is_ascii_alphabetic() || "_$".contains(c));
    let line = above.iter().rev().find(starts)?.trim_end();
    Some(line[..line.floor_char_boundary(FUNCTION_BYTES)].trim_end())
}

/// `text` as a diff shows it.
pub fn as_shown(text: &str) -> String {
    strip_ansi(text).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{hunks, rows};
    use crate::testing::Repo;

    const BASE: &str = "a\nb\nc\nd\ne\nf\ng\nh\n";

    #[test]
    fn what_the_base_changed_is_carried_over() {
        let seen = BASE.replace("c\n", "C\n");
        // Above, below, and lines added at either end of the file.
        let base = format!(
            "0\n{}9\n",
            BASE.replace("g\n", "g1\ng2\n").replace("a\n", "")
        );
        let expected = format!(
            "0\n{}9\n",
            seen.replace("g\n", "g1\ng2\n").replace("a\n", "")
        );
        assert_eq!(carry(&seen, BASE, &base), expected);
        assert_eq!(carry(&seen, BASE, BASE), seen);
    }

    /// Showing a line of the base's as new does less harm than hiding one that is.
    #[test]
    fn what_the_base_changed_in_the_same_place_is_left_out() {
        let seen = BASE.replace("c\n", "C\n");
        assert_eq!(carry(&seen, BASE, &BASE.replace("c\n", "X\n")), seen);
        assert_eq!(carry(&seen, BASE, &BASE.replace("c\n", "x\nc\n")), seen);
        // The same change in both, as when the branch's own commit is in the base.
        assert_eq!(carry(&seen, BASE, &seen), seen);
        assert_eq!(carry("", BASE, &BASE.replace("c\n", "X\n")), "");
    }

    /// The same hunks as git's, headers and all.
    #[test]
    fn a_comparison_reads_as_git_writes_it() {
        let body: String = (1..40).map(|n| format!("    line {n};\n")).collect();
        let old = format!("fn one() {{\n{body}}}\n\nfn two() {{\n{body}}}");
        let new = old
            .replace("line 20;", "line twenty;\n    more;")
            .replace("fn one", "fn first");
        let versions = [
            (old.as_str(), new.as_str()),
            (&old, &format!("{old}\n")),
            ("", "a\nb\n"),
            ("a\nb\n", ""),
            ("a\n", "a\nb"),
        ];
        let repo = Repo::new();
        for (old, new) in versions {
            repo.commit("f.rs", old);
            repo.write("f.rs", new);
            let out = repo.run(&["diff"]);
            let git = crate::diff::parse(&String::from_utf8_lossy(&out.stdout)).remove(0);
            let ours = compare(&git, old, new);
            assert_eq!(rows(&ours), rows(&git));
            assert_eq!(hunks(&ours.raw), hunks(&git.raw));
            assert_eq!(
                (ours.additions, ours.deletions),
                (git.additions, git.deletions)
            );
            repo.git(&["checkout", "-q", "f.rs"]);
            repo.write("f.rs", "between");
            repo.git(&["commit", "-qam", "x"]);
        }
    }

    #[test]
    fn ids_of_any_length_name_the_same_blob() {
        assert!(same_blob("1a2b", "1a2b3c"));
        assert!(!same_blob("1a2b", "1a2c3c"));
        assert!(same_blob(NO_BLOB, NO_BLOB));
        assert!(!same_blob(NO_BLOB, "1a2b"));
    }
}
