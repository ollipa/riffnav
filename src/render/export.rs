//! What the render passes work out about a file, as data rather than styled text,
//! for `riffnav json`.

use std::ops::Range;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::classes::ClassRun;
use super::copies::{self, CopyIndex, Git};
use super::highlight::{self, HunkStart, MAX_FILE_BYTES, Parsing};
use super::layout::aligned;
use super::moves::{FileMoves, MoveIndex};
use super::starts::{self, StartReader};
use super::tokens::Tokens;
use super::words;
use crate::diff::{FileDiff, Row, RowKind, change_runs};

/// A file's rows, worked out as the window would show them. Index-aligned with them.
pub struct Detail {
    /// The language's name, for a file that has colors.
    pub language: Option<&'static str>,
    pub classes: Vec<Vec<ClassRun>>,
    /// Byte ranges that changed within an edited line.
    pub changed: Vec<Vec<Range<usize>>>,
    /// The row set opposite, side by side, for a changed row that has one.
    pub opposite: Vec<Option<usize>>,
}

/// Where to read the old side of a file, for what's above its hunks.
#[derive(Clone, Copy)]
pub enum OldSide<'a> {
    /// From the repository here, by the blob the diff names.
    Repo(&'a Path),
    Text(&'a str),
}

/// Work out `file`, whose rows are `rows`. With `syntax`, that's the colors too, but
/// only for the rows before `until`, which spares parsing the rest of a big file.
pub fn detail(
    file: &FileDiff,
    rows: &[Row],
    moves: &FileMoves,
    syntax: Option<OldSide>,
    until: usize,
) -> Detail {
    let named = highlight::language(file, rows).map(|syntax| syntax.name.as_str());
    let parse = |old: OldSide| {
        let parse = AssertUnwindSafe(|| parse_until(file, rows, old, until));
        // A panic costs the file its colors, as it does in the window.
        panic::catch_unwind(parse).ok()
    };
    let (language, classes, tokens) = syntax
        .filter(|_| file.raw.len() <= MAX_FILE_BYTES)
        .and_then(parse)
        .unwrap_or_else(|| {
            let tokens = vec![Tokens::default(); rows.len()];
            (named, vec![Vec::new(); rows.len()], tokens)
        });
    let changes = words::changes(rows, &tokens, moves, &AtomicBool::new(false));
    let mut opposite = vec![None; rows.len()];
    for (removed, added) in change_runs(rows) {
        for pair in aligned(&removed, &added, &changes.partner) {
            if let (Some(old), Some(new)) = pair {
                (opposite[old], opposite[new]) = (Some(new), Some(old));
            }
        }
    }
    Detail {
        language,
        classes,
        changed: changes.emphasis,
        opposite,
    }
}

type Parsed = (Option<&'static str>, Vec<Vec<ClassRun>>, Vec<Tokens>);

fn parse_until(file: &FileDiff, rows: &[Row], old: OldSide, until: usize) -> Parsed {
    // Whole hunks, so a change isn't cut in two: its marks need both halves.
    let is_header = |row: &Row| matches!(row.kind, RowKind::HunkHeader { .. });
    let later = rows.iter().skip(until).position(is_header);
    let end = later.map_or(rows.len(), |at| until + at);
    let hunks = rows[..end].iter().filter(|row| is_header(row)).count();
    let shorter = later.map(|_| FileDiff {
        raw: first_hunks(&file.raw, hunks).to_string(),
        ..file.clone()
    });
    let shown = shorter.as_ref().unwrap_or(file);
    let parsing = match old {
        OldSide::Repo(repo) => StartReader::new(repo)
            .read(shown, &AtomicBool::new(false))
            .expect("nothing cancels it"),
        OldSide::Text(text) => Arc::new(starts::read_from(shown, text)),
    };

    // Within the last hunk, a change that only adds or only removes needs no other
    // half, so a new file is parsed no further than asked.
    let cut = change_runs(&rows[..end])
        .into_iter()
        .filter(|(removed, added)| !removed.is_empty() && !added.is_empty())
        .find(|(removed, added)| removed[0] < until && added[added.len() - 1] >= until)
        .map_or(until, |(_, added)| added[added.len() - 1] + 1)
        .min(end);
    let mut syntax = highlight::classify(&rows[..cut], &parsing);
    syntax.runs.resize(rows.len(), Vec::new());
    syntax.tokens.resize(rows.len(), Tokens::default());
    let language = parsing.language.map(|syntax| syntax.name.as_str());
    (language, syntax.runs, syntax.tokens)
}

/// `raw` down to the end of its first `count` hunks. A line of a hunk always has a
/// marker in front, so only a header starts with `@@`.
fn first_hunks(raw: &str, count: usize) -> &str {
    let mut at = 0;
    let mut seen = 0;
    for line in raw.split_inclusive('\n') {
        seen += usize::from(line.starts_with("@@"));
        if seen > count {
            return &raw[..at];
        }
        at += line.len();
    }
    raw
}

/// How many rows `rows` take side by side, counting each row of code once however
/// long it is, and no hunk headers. Per hunk.
pub fn splits(rows: &[Row], moves: &FileMoves) -> Vec<usize> {
    let tokens = vec![Tokens::default(); rows.len()];
    let changes = words::changes(rows, &tokens, moves, &AtomicBool::new(false));
    let mut runs = change_runs(rows).into_iter().peekable();
    let mut out = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        match row.kind {
            RowKind::HunkHeader { .. } => out.push(0),
            RowKind::Context => *out.last_mut().expect("a hunk has a header") += 1,
            _ => {}
        }
        if let Some((removed, added)) =
            runs.next_if(|(removed, added)| removed.first().or(added.first()) == Some(&at))
        {
            let height = aligned(&removed, &added, &changes.partner).len();
            *out.last_mut().expect("a hunk has a header") += height;
        }
    }
    out
}

/// The code the diff copied, looking through the rest of the repository too.
pub fn copies(files: &[FileDiff], moves: &MoveIndex, git: &Git) -> CopyIndex {
    if !copies::worth_trying(files) {
        return CopyIndex::default();
    }
    copies::build(files, moves, Some(git), &AtomicBool::new(false)).unwrap_or_default()
}

/// The classes of `wanted`, counted from 0, among the `lines` of a whole file at
/// `path`. Empty for a file that gets no colors.
pub fn line_classes(path: &str, lines: &[&str], wanted: Range<usize>) -> Vec<Vec<ClassRun>> {
    let none = || vec![Vec::new(); wanted.len()];
    let Some(language) = highlight::language_of(path, lines.first().copied()) else {
        return none();
    };
    let parse = AssertUnwindSafe(|| {
        let cancelled = AtomicBool::new(false);
        let new = highlight::seeds(language, lines, &[wanted.start], &cancelled).remove(0);
        let header = Row {
            kind: RowKind::HunkHeader { new_start: 1 },
            old: None,
            new: None,
            text: String::new(),
        };
        // As added lines, so only the one side is parsed.
        let added = lines[wanted.clone()].iter().map(|text| Row {
            kind: RowKind::Added,
            text: text.to_string(),
            ..header.clone()
        });
        let rows: Vec<Row> = std::iter::once(header.clone()).chain(added).collect();
        let parsing = Parsing {
            language: Some(language),
            starts: vec![HunkStart { old: None, new }],
        };
        highlight::classify(&rows, &parsing).runs.split_off(1)
    });
    panic::catch_unwind(parse).unwrap_or_else(|_| none())
}
