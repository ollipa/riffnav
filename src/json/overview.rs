//! `riffnav json overview`: the files of a view, without their content.

use std::path::Path;

use serde::Serialize;
use twox_hash::XxHash3_128;
use unicode_width::UnicodeWidthChar;

use super::comments::digest;
use super::since::{self, Summary};
use super::view::{Shown, View, hex, name, rev, viewed_hash};
use super::{Failure, fail, syntax_skipped};
use crate::autodiff::DiffSource;
use crate::comment::CommentStore;
use crate::config::Config;
use crate::diff::{self, FileDiff, FileStatus, RowKind, RowWalk};
use crate::git;
use crate::parallel::{self, both};
use crate::render::{MoveIndex, splits};
use crate::review::ReviewStore;
use crate::state::{self, Scope};

/// Commits of the branch to list.
const MAX_COMMITS: usize = 200;
/// Commits to list where the branch has none of its own.
const RECENT_COMMITS: usize = 20;

#[derive(Serialize)]
#[serde(untagged)]
pub enum Overview {
    Same {
        same: bool,
        rev: String,
    },
    Whole {
        rev: String,
        #[serde(flatten)]
        body: Body,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Body {
    repo: String,
    branch: Option<String>,
    base: Option<String>,
    view: Shown,
    views: Vec<Available>,
    commits: Vec<Commit>,
    /// Columns between tab stops that `width` was measured with.
    tab_width: u8,
    files: Vec<File>,
}

#[derive(Serialize)]
struct Available {
    kind: String,
    available: bool,
}

#[derive(Serialize)]
struct Commit {
    id: String,
    subject: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct File {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_path: Option<String>,
    status: &'static str,
    additions: u32,
    deletions: u32,
    #[serde(flatten)]
    header: Header,
    #[serde(skip_serializing_if = "Option::is_none")]
    syntax_skipped: Option<&'static str>,
    viewed: bool,
    /// What changed since it was last marked viewed, if it was and that's known.
    #[serde(skip_serializing_if = "Option::is_none")]
    since_viewed: Option<Summary>,
    comments: usize,
    hash: String,
    rev: String,
    rows: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    split_rows: Option<usize>,
    width: usize,
    hunks: Vec<Hunk>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hunk {
    old_start: u32,
    old_lines: u32,
    new_start: u32,
    new_lines: u32,
    /// The number of its first row.
    row: usize,
    rows: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    split_rows: Option<usize>,
}

/// What the overview has that isn't in the diff.
pub struct About {
    scope: Option<Scope>,
    branch: Option<String>,
    commits: Vec<Commit>,
}

impl About {
    pub fn read(base: Option<&str>) -> Self {
        let name = || git::text(&["symbolic-ref", "--short", "--quiet", "HEAD"]);
        let ((scope, branch), commits) = both(|| both(state::detect_scope, name), || commits(base));
        Self {
            scope,
            branch,
            commits,
        }
    }
}

pub fn overview(
    view: &View,
    about: About,
    config: &Config,
    split: bool,
    known: Option<String>,
) -> Result<Overview, Failure> {
    let review = ReviewStore::open_in(about.scope.clone(), config.review_retention_days);
    let comments = CommentStore::open_in(about.scope);
    let moves = split.then(|| MoveIndex::build(&view.files));
    let moves = moves.unwrap_or_default();
    let numbered: Vec<(usize, &FileDiff)> = view.files.iter().enumerate().collect();
    let files = parallel::map(&numbered, |&(at, file)| {
        let split = split.then(|| splits(&diff::rows(file), moves.file(at)));
        describe(file, split, config.tab_width)
    });
    let compared = since::compared(view, &review);
    let files = files.into_iter().zip(&view.files).zip(compared);
    let files = files.map(|((mut out, file), compared)| {
        out.since_viewed = compared.map(|compared| compared.summary(config.tab_width));
        out.viewed = review.is_viewed(viewed_hash(file));
        out.comments = comments.count_for_file(file.path());
        out
    });
    let body = Body {
        repo: view.repo.to_string_lossy().into_owned(),
        branch: about.branch,
        base: view.base.clone(),
        view: view.shown.clone(),
        views: DiffSource::CYCLE
            .map(|source| Available {
                kind: name(source),
                available: source.available(view.base.is_some()),
            })
            .into(),
        commits: about.commits,
        tab_width: config.tab_width,
        files: files.collect(),
    };
    let Ok(text) = serde_json::to_vec(&body) else {
        return fail("git_failed", "the overview can't be written as JSON");
    };
    // Their count alone wouldn't tell of an edit, or of one gone and one new.
    let text = [&text, digest(&comments).as_bytes()].concat();
    let rev = hex(XxHash3_128::oneshot(&text));
    if known.as_ref() == Some(&rev) {
        return Ok(Overview::Same { same: true, rev });
    }
    Ok(Overview::Whole { rev, body })
}

fn describe(file: &FileDiff, split: Option<Vec<usize>>, tab: u8) -> File {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut ranges = diff::hunks(&file.raw).into_iter();
    let (mut rows, mut width) = (0, 0);
    let mut walk = RowWalk::default();
    while let Some(row) = walk.next(&file.raw) {
        match row.kind {
            RowKind::HunkHeader { .. } => {
                let Some(range) = ranges.next() else { break };
                hunks.push(Hunk {
                    old_start: range.old_start,
                    old_lines: range.old_len,
                    new_start: range.new_start,
                    new_lines: range.new_len,
                    row: rows,
                    rows: 0,
                    split_rows: split.as_ref().and_then(|s| s.get(hunks.len()).copied()),
                });
            }
            RowKind::NoNewline => {}
            RowKind::Context | RowKind::Added | RowKind::Removed => {
                rows += 1;
                width = width.max(columns(row.text, usize::from(tab.max(1))));
                if let Some(hunk) = hunks.last_mut() {
                    hunk.rows += 1;
                }
            }
        }
    }
    let path = file.path().to_string();
    File {
        old_path: file.old_path.clone().filter(|old| *old != path),
        path,
        status: status(file.status),
        additions: file.additions,
        deletions: file.deletions,
        header: Header::of(file),
        syntax_skipped: syntax_skipped(file),
        viewed: false,
        since_viewed: None,
        comments: 0,
        hash: hex(viewed_hash(file)),
        rev: rev(file),
        rows,
        split_rows: split.map(|split| split.iter().sum()),
        width,
        hunks,
    }
}

/// How many rows `file` has, and how wide the widest is.
pub fn size(file: &FileDiff, tab: u8) -> (usize, usize) {
    let (mut rows, mut width) = (0, 0);
    let mut walk = RowWalk::default();
    while let Some(row) = walk.next(&file.raw) {
        if matches!(
            row.kind,
            RowKind::Context | RowKind::Added | RowKind::Removed
        ) {
            rows += 1;
            width = width.max(columns(row.text, usize::from(tab.max(1))));
        }
    }
    (rows, width)
}

/// How wide `text` is in a fixed-width font, where some characters take two columns.
fn columns(text: &str, tab: usize) -> usize {
    if text.is_ascii() && !text.contains('\t') {
        return text.len();
    }
    text.chars().fold(0, |at, c| match c {
        '\t' => at + tab - at % tab,
        c => at + c.width().unwrap_or(0),
    })
}

fn status(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => "added",
        FileStatus::Modified => "modified",
        FileStatus::Deleted => "deleted",
        FileStatus::Renamed => "renamed",
        FileStatus::Copied => "copied",
        FileStatus::Unmerged => "unmerged",
    }
}

/// What a file's diff says above its hunks.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    binary: bool,
    submodule: bool,
    /// The modes on each side, for a file whose mode changed or that has one side.
    #[serde(skip_serializing_if = "Option::is_none")]
    old_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_mode: Option<String>,
    /// How a merge left the file, in `git status`'s words.
    #[serde(skip_serializing_if = "Option::is_none")]
    conflict: Option<String>,
}

impl Header {
    fn of(file: &FileDiff) -> Self {
        const SUBMODULE: &str = "160000";
        let mut out = Self::default();
        let combined = file.raw.starts_with("diff --c");
        let above = file.raw.lines().take_while(|line| !line.starts_with("@@"));
        for line in above {
            if line.starts_with("Binary files ") || line == "GIT binary patch" {
                out.binary = true;
                break;
            }
            for prefix in ["old mode ", "deleted file mode "] {
                if let Some(mode) = line.strip_prefix(prefix) {
                    // A merge gives each parent's.
                    out.old_mode = mode.split(',').next().map(str::to_string);
                }
            }
            for prefix in ["new mode ", "new file mode "] {
                if let Some(mode) = line.strip_prefix(prefix) {
                    out.new_mode = Some(mode.to_string());
                }
            }
            if let Some(modes) = line.strip_prefix("mode ").filter(|_| combined)
                && let (Some(old), Some(new)) = diff::combined_modes(modes)
            {
                out.old_mode = Some(old.to_string());
                out.new_mode = Some(new.to_string());
            }
            if let Some(how) = line.strip_prefix("* Conflict: ") {
                out.conflict = Some(how.to_string());
            }
            out.submodule |= line.starts_with("index ") && line.ends_with(" 160000");
        }
        let modes = [&out.old_mode, &out.new_mode];
        out.submodule |= modes.into_iter().flatten().any(|mode| mode == SUBMODULE);
        if combined && !out.submodule {
            // A merge's `index` line has no mode, so only the content tells.
            let rows = diff::rows(file);
            let mut code = rows
                .iter()
                .filter(|row| !matches!(row.kind, RowKind::HunkHeader { .. }))
                .peekable();
            out.submodule =
                code.peek().is_some() && code.all(|row| row.text.starts_with("Subproject commit "));
        }
        out
    }
}

/// The branch's own commits, newest first, or the latest ones if it has none.
fn commits(base: Option<&str>) -> Vec<Commit> {
    let own = || base.map(|base| log(&format!("{base}..HEAD"), MAX_COMMITS));
    let (own, recent) = both(own, || log("HEAD", RECENT_COMMITS));
    own.filter(|own| !own.is_empty()).unwrap_or(recent)
}

fn log(range: &str, max: usize) -> Vec<Commit> {
    let max = format!("--max-count={max}");
    let flags = ["log", "-z", "--format=%H %s", "--no-show-signature"];
    let args = flags.into_iter().chain([max.as_str(), range, "--"]);
    let out = git::raw(Path::new("."), args).unwrap_or_default();
    let out = String::from_utf8_lossy(&out);
    let commits = out.split('\0').filter_map(|entry| entry.split_once(' '));
    commits
        .map(|(id, subject)| Commit {
            id: id.to_string(),
            subject: subject.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::testing::one;

    #[test]
    fn a_width_counts_columns() {
        assert_eq!(columns("plain", 4), 5);
        assert_eq!(columns("a\tb", 4), 5);
        assert_eq!(columns("한글", 4), 4);
    }

    #[test]
    fn a_header_says_what_the_hunks_cannot() {
        let of = |raw: &str| Header::of(&one(raw));
        let binary = of("diff --git a/x b/x\nindex 1..2 100644\nBinary files a/x and b/x differ\n");
        assert!(binary.binary && !binary.submodule);
        let mode = of("diff --git a/x b/x\nold mode 100644\nnew mode 100755\n");
        assert_eq!(mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(mode.new_mode.as_deref(), Some("100755"));
        let module = "diff --git a/m b/m\nindex 1a..2b 160000\n--- a/m\n+++ b/m\n@@ -1 +1 @@\n\
                      -Subproject commit 1a\n+Subproject commit 2b\n";
        assert!(of(module).submodule);
        let gone = of("diff --cc x\nindex 1,2..0\ndeleted file mode 100644,100755\n");
        assert_eq!(gone.old_mode.as_deref(), Some("100644"));
        let mode = of("diff --cc x\nindex 1,2..3\nmode 100644,100755..100755\n");
        assert_eq!(mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(mode.new_mode.as_deref(), Some("100755"));
        let merged = "diff --cc m\nindex 1a,2b..3c\n--- a/m\n+++ b/m\n@@@ -1,1 -1,1 +1,1 @@@\n\
                      - Subproject commit 1a\n -Subproject commit 2b\n++Subproject commit 3c\n";
        assert!(of(merged).submodule);
        let conflict = of("* Unmerged path f\n* Conflict: deleted by us\n");
        assert_eq!(conflict.conflict.as_deref(), Some("deleted by us"));
    }
}
