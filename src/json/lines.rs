//! `riffnav json lines`: lines of a file as the view's new side has it, for opening
//! the gap between two hunks.

use std::collections::HashMap;
use std::ops::RangeInclusive;

use serde::Serialize;

use super::content::{Line, kind, line_skipped};
use super::view::{Shown, View};
use super::{Failure, class_spans, fail};
use crate::autodiff::{DiffSource, View as GitView};
use crate::diff::{self, FileDiff, Row, path};
use crate::git;
use crate::render::{MAX_FILE_BYTES, line_classes};

#[derive(Serialize)]
pub struct Lines {
    view: Shown,
    path: String,
    rev: String,
    /// How many lines the file has.
    total: usize,
    /// The line to go on from, if there wasn't room for all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<usize>,
    lines: Vec<Line>,
}

pub fn lines(
    view: &View,
    path: &str,
    wanted: RangeInclusive<usize>,
    max_bytes: Option<usize>,
    syntax: bool,
) -> Result<Lines, Failure> {
    view.named(path)?;
    let here = |file: &FileDiff| file.path() == path && file.new_path.is_some();
    let Some(at) = view.files.iter().position(here) else {
        return fail("no_text", format!("{path} is deleted in this view"));
    };
    let file = &view.files[at];
    let text = new_side(view, file)?;
    let all: Vec<&str> = text.lines().collect();

    let rows = diff::rows(file);
    let agrees = |row: &Row| {
        let line = row.new.map(|number| all.get(number as usize - 1));
        line.is_none_or(|line| line == Some(&row.text.as_str()))
    };
    if !rows.iter().all(agrees) {
        let message = format!("{path} isn't what the diff shows any more");
        return fail("changed", message);
    }

    let to = *wanted.end().min(&all.len());
    let wanted = (wanted.start() - 1).min(to)..to;
    let colored = syntax && file.raw.len() <= MAX_FILE_BYTES && text.len() <= MAX_FILE_BYTES;
    let classes = match colored && !wanted.is_empty() {
        true => line_classes(path, &all, wanted.clone()),
        false => vec![Vec::new(); wanted.len()],
    };
    let old = OldNumbers::of(file, &rows);
    let lines = wanted.clone().zip(classes).map(|(at, classes)| {
        let number = at as u32 + 1;
        let row = old.shown.get(&number);
        Line {
            kind: row.map_or("context", |row| kind(row.kind)),
            old: old.at(number),
            new: Some(number),
            text: all[at].to_string(),
            syntax: class_spans(all[at], &classes),
            syntax_skipped: line_skipped(all[at]),
            changed: Vec::new(),
            pair: None,
            moved: None,
            copied: None,
            no_newline: number as usize == all.len() && !text.ends_with('\n'),
        }
    });
    // At least one goes, however low the limit, or a reader could ask for it for ever.
    let mut left = max_bytes.unwrap_or(usize::MAX);
    let mut fit: Vec<Line> = Vec::new();
    for line in lines {
        if max_bytes.is_some() {
            let size = line.size();
            if size > left && !fit.is_empty() {
                break;
            }
            left = left.saturating_sub(size);
        }
        fit.push(line);
    }
    let next = wanted.start + fit.len();
    Ok(Lines {
        view: view.shown.clone(),
        path: path.to_string(),
        rev: view.identity(at).1,
        total: all.len(),
        next: (next < wanted.end).then_some(next + 1),
        lines: fit,
    })
}

/// The text of `file` as the new side of the view has it.
pub fn new_side(view: &View, file: &FileDiff) -> Result<String, Failure> {
    let path = file.path();
    let Some(bytes) = read(view, path) else {
        return fail("no_text", format!("{path} can't be read as a file"));
    };
    if bytes.iter().take(8000).any(|&byte| byte == 0) {
        return fail("no_text", format!("{path} is binary"));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(diff::strip_ansi(&text).into_owned())
}

/// The file at `path` as the new side of the view has it.
fn read(view: &View, path: &str) -> Option<Vec<u8>> {
    let tree = match view.git.view {
        GitView::Diff(DiffSource::VsBase) => "HEAD",
        GitView::Diff(DiffSource::Staged) => ":0",
        GitView::Show => view.shown.commit.as_deref()?,
        GitView::Diff(_) => {
            let file = view.repo.join(path::to_os(path));
            // git's text of a symlink is where it points, and following it could
            // lead out of the repository.
            if std::fs::symlink_metadata(&file).ok()?.is_symlink() {
                let target = std::fs::read_link(&file).ok()?;
                return Some(target.into_os_string().into_encoded_bytes());
            }
            return std::fs::read(&file).ok();
        }
    };
    let spec = path::to_os(&format!("{tree}:{path}"));
    let args = ["cat-file".as_ref(), "blob".as_ref(), spec.as_os_str()];
    git::raw(&view.repo, args)
}

/// What the old side numbers the lines of the new one.
struct OldNumbers<'a> {
    /// The lines the diff shows, by their new number.
    shown: HashMap<u32, &'a Row>,
    /// The new line each hunk ends before, and the old one. `None` for a merge,
    /// whose diff leaves out changes that would shift the numbers.
    ends: Option<Vec<(u32, u32)>>,
}

impl<'a> OldNumbers<'a> {
    fn of(file: &FileDiff, rows: &'a [Row]) -> Self {
        // A side with no lines is named by the line before it.
        let end = |start: u32, len: u32| if len == 0 { start + 1 } else { start + len };
        let hunks = diff::hunks(&file.raw);
        let merge = file.raw.starts_with("diff --c");
        let shown = rows.iter().filter_map(|row| Some((row.new?, row)));
        Self {
            shown: shown.collect(),
            ends: (!merge).then(|| {
                let ends = hunks.iter();
                ends.map(|h| (end(h.new_start, h.new_len), end(h.old_start, h.old_len)))
                    .collect()
            }),
        }
    }

    fn at(&self, number: u32) -> Option<u32> {
        if let Some(row) = self.shown.get(&number) {
            return row.old;
        }
        let hunk = self
            .ends
            .as_ref()?
            .iter()
            .rev()
            .find(|(new, _)| *new <= number);
        let (new, old) = hunk.copied().unwrap_or((1, 1));
        Some(number - new + old)
    }
}
