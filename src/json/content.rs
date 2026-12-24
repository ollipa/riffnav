//! `riffnav json files` and `search`: what's in the files of a view.
//!
//! Rows are counted here as programs see them: lines of code from 0, without the
//! hunk headers and `\ No newline` markers that [`diff::rows`] also has.

use std::ops::Range;

use serde::Serialize;

use super::since::Summary;
use super::view::{Shown, View};
use super::{ClassSpan, class_spans, spans, syntax_skipped};
use crate::comment::{Anchor, Side};
use crate::diff::{self, FileDiff, Row, RowKind};
use crate::render::{self, CopyIndex, Detail, Git, MAX_LINE_BYTES, MoveIndex, OldSide};
use crate::{parallel, search as text_search};

/// What to give of the files asked for.
pub struct Wanted {
    pub syntax: bool,
    pub copies: bool,
    pub rows: Range<usize>,
    pub max_rows: usize,
    pub max_bytes: usize,
}

#[derive(Serialize)]
pub struct Files {
    view: Shown,
    files: Vec<File>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum File {
    Gone {
        path: String,
        gone: bool,
    },
    #[serde(rename_all = "camelCase")]
    NoComparison {
        path: String,
        no_comparison: bool,
    },
    Here(Box<Content>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    path: String,
    hash: String,
    rev: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    since_viewed: Option<Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    syntax_skipped: Option<&'static str>,
    /// All the file has, whatever part of it is here.
    rows: usize,
    /// The row to ask for next, if the file goes on.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<usize>,
    hunks: Vec<Hunk>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hunk {
    old_start: u32,
    old_lines: u32,
    new_start: u32,
    new_lines: u32,
    context: String,
    /// The number of the first line here, which isn't the hunk's first if the rows
    /// asked for start inside it.
    row: usize,
    lines: Vec<Line>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<u32>,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub syntax: Vec<ClassSpan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub syntax_skipped: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<(usize, usize)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved: Option<Place>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copied: Option<Place>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_newline: bool,
}

impl Line {
    /// The bytes it takes in a reply, with the comma after it.
    pub fn size(&self) -> usize {
        serde_json::to_vec(self).map_or(0, |json| json.len() + 1)
    }
}

/// The other end of a moved or copied line.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    path: String,
    side: Side,
    line: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    whitespace_only: bool,
}

/// Why line `text` has no classes, if it's for its length.
pub fn line_skipped(text: &str) -> Option<&'static str> {
    (text.len() > MAX_LINE_BYTES).then_some("line-too-long")
}

pub fn kind(kind: RowKind) -> &'static str {
    match kind {
        RowKind::Added => "added",
        RowKind::Removed => "removed",
        _ => "context",
    }
}

fn is_line(row: &Row) -> bool {
    matches!(
        row.kind,
        RowKind::Context | RowKind::Added | RowKind::Removed
    )
}

/// Where in `rows` each line of code is.
pub fn numbered(rows: &[Row]) -> Vec<usize> {
    let lines = rows.iter().enumerate().filter(|(_, row)| is_line(row));
    lines.map(|(at, _)| at).collect()
}

pub fn files(view: &View, paths: &[String], wanted: &Wanted) -> Files {
    // A block can move between any two files, so this looks at them all.
    let moves = MoveIndex::build(&view.files);
    let copies = wanted.copies.then(|| {
        let git = Git {
            repo: view.repo.clone(),
            tree: view.git.tree(),
        };
        render::copies(&view.files, &moves, &git)
    });
    let copies = copies.unwrap_or_default();

    /// A path, and its place in the view if it's there.
    type Ask<'a> = (&'a String, Option<usize>);
    let asked: Vec<Ask> = paths
        .iter()
        .flat_map(|path| {
            let mut found: Vec<Ask> = (0..view.files.len())
                .filter(|&at| view.files[at].path() == path)
                .map(|at| (path, Some(at)))
                .collect();
            if found.is_empty() {
                found.push((path, None));
            }
            found
        })
        .collect();
    let end = wanted
        .rows
        .end
        .min(wanted.rows.start.saturating_add(wanted.max_rows));
    let worked = parallel::map(&asked, |&(_, at)| {
        let file = &view.files[at?];
        let rows = diff::rows(file);
        let lines = numbered(&rows);
        let until = lines.get(end).copied().unwrap_or(rows.len());
        let old = match &view.since {
            Some(since) => OldSide::Text(&since.files[at?].old),
            None => OldSide::Repo(&view.repo),
        };
        let syntax = wanted.syntax.then_some(old);
        let detail = render::detail(file, &rows, moves.file(at?), syntax, until);
        Some((at?, rows, lines, detail))
    });

    let mut left = (wanted.max_rows, wanted.max_bytes);
    let mut first = true;
    let files = asked.iter().zip(worked).map(|((path, _), worked)| {
        let Some((at, rows, lines, detail)) = worked else {
            if view.lacks_comparison(path) {
                return File::NoComparison {
                    path: path.to_string(),
                    no_comparison: true,
                };
            }
            return File::Gone {
                path: path.to_string(),
                gone: true,
            };
        };
        let source = Source {
            view,
            at,
            rows: &rows,
            lines: &lines,
            detail: &detail,
            moves: &moves,
            copies: &copies,
        };
        let content = source.content(&wanted.rows, &mut left, &mut first);
        File::Here(Box::new(content))
    });
    Files {
        view: view.shown.clone(),
        files: files.collect(),
    }
}

/// One file and all that was worked out about it.
struct Source<'a> {
    view: &'a View,
    at: usize,
    rows: &'a [Row],
    lines: &'a [usize],
    detail: &'a Detail,
    moves: &'a MoveIndex,
    copies: &'a CopyIndex,
}

impl Source<'_> {
    fn file(&self) -> &FileDiff {
        &self.view.files[self.at]
    }

    /// The part of the file in `wanted` that fits in what's `left`, in rows and
    /// bytes. The `first` row of a reply always fits, or a reader could ask for it
    /// for ever.
    fn content(
        &self,
        wanted: &Range<usize>,
        left: &mut (usize, usize),
        first: &mut bool,
    ) -> Content {
        let file = self.file();
        let ranges = diff::hunks(&file.raw);
        let headers = (0..self.rows.len())
            .filter(|&at| matches!(self.rows[at].kind, RowKind::HunkHeader { .. }));
        let headers: Vec<usize> = headers.collect();
        let end = wanted.end.min(self.lines.len());
        let mut hunks: Vec<Hunk> = Vec::new();
        let mut last = None;
        let mut next = wanted.start;
        while next < end && left.0 > 0 {
            let at = self.lines[next];
            let line = self.line(at);
            let size = match left.1 {
                usize::MAX => 0,
                _ => line.size(),
            };
            if size > left.1 && !*first {
                left.1 = 0;
                left.0 = 0;
                break;
            }
            *first = false;
            left.0 -= 1;
            left.1 = left.1.saturating_sub(size);
            let hunk = headers
                .partition_point(|&header| header < at)
                .saturating_sub(1);
            if last != Some(hunk) {
                last = Some(hunk);
                let range = &ranges[hunk];
                hunks.push(Hunk {
                    old_start: range.old_start,
                    old_lines: range.old_len,
                    new_start: range.new_start,
                    new_lines: range.new_len,
                    context: self.rows[headers[hunk]].text.clone(),
                    row: next,
                    lines: Vec::new(),
                });
            }
            hunks.last_mut().expect("just made").lines.push(line);
            next += 1;
        }
        let (hash, rev) = self.view.identity(self.at);
        let since = self.view.since.as_ref();
        Content {
            path: file.path().to_string(),
            hash,
            rev,
            since_viewed: since.map(|since| since.files[self.at].summary.clone()),
            language: self.detail.language,
            syntax_skipped: syntax_skipped(file),
            rows: self.lines.len(),
            next: (next < self.lines.len()).then_some(next),
            hunks,
        }
    }

    fn line(&self, at: usize) -> Line {
        let row = &self.rows[at];
        let pair = self.detail.opposite[at];
        let pair = pair.and_then(|other| self.lines.binary_search(&other).ok());
        let after = self.rows.get(at + 1);
        Line {
            kind: kind(row.kind),
            old: row.old,
            new: row.new,
            text: row.text.clone(),
            syntax: class_spans(&row.text, &self.detail.classes[at]),
            syntax_skipped: line_skipped(&row.text),
            changed: spans(&row.text, &self.detail.changed[at]),
            pair,
            moved: self.moved(at),
            copied: self.copied(row),
            no_newline: after.is_some_and(|row| row.kind == RowKind::NoNewline),
        }
    }

    fn moved(&self, at: usize) -> Option<Place> {
        let row = &self.rows[at];
        let moves = self.moves.file(self.at);
        let mark = moves.at(at)?;
        let anchor = match row.kind {
            RowKind::Removed => (Side::Old, row.old?),
            _ => (Side::New, row.new?),
        };
        let (side, line) = anchor;
        let target = moves.target(Anchor { side, line })?;
        Some(Place {
            path: self.view.files[target.file].path().to_string(),
            side: target.anchor.side,
            line: target.anchor.line,
            whitespace_only: mark.stayed,
        })
    }

    fn copied(&self, row: &Row) -> Option<Place> {
        let line = row.new.filter(|_| row.kind == RowKind::Added)?;
        let (path, line) = self.copies.file(self.at).source(line)?;
        Some(Place {
            path: path.to_string(),
            side: Side::New,
            line,
            whitespace_only: false,
        })
    }
}

#[derive(Serialize)]
pub struct Found {
    view: Shown,
    /// All there are, whatever the limit.
    total: usize,
    files: Vec<FileHits>,
}

#[derive(Serialize)]
struct FileHits {
    path: String,
    rev: String,
    matches: Vec<Hit>,
}

#[derive(Serialize)]
struct Hit {
    row: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    old: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new: Option<u32>,
    start: usize,
    end: usize,
}

pub fn search(view: &View, query: &str, max: usize) -> Found {
    let found = parallel::map(&view.files, |file| {
        let matches = match query {
            "" => Vec::new(),
            query => text_search::matches(file, query),
        };
        if matches.is_empty() {
            return Vec::new();
        }
        let rows = diff::rows(file);
        let lines = numbered(&rows);
        let hit = |(at, range): (usize, Range<usize>)| {
            let row = &rows[at];
            let (start, end) = spans(&row.text, [&range])[0];
            Hit {
                row: lines.partition_point(|&line| line < at),
                old: row.old,
                new: row.new,
                start,
                end,
            }
        };
        matches.into_iter().map(hit).collect()
    });
    let total = found.iter().map(Vec::len).sum();
    let mut left = max;
    let mut files = Vec::new();
    for (at, mut matches) in found.into_iter().enumerate() {
        matches.truncate(left);
        left -= matches.len();
        if !matches.is_empty() {
            files.push(FileHits {
                path: view.files[at].path().to_string(),
                rev: view.identity(at).1,
                matches,
            });
        }
    }
    Found {
        view: view.shown.clone(),
        total,
        files,
    }
}
