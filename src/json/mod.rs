//! `riffnav json …`: a diff as data, for a program that draws it itself.
//!
//! Every command prints one JSON object and never opens a window. The format is a
//! contract with programs outside this repository, written down in `docs/json.md`:
//! a change that would break a reader raises [`SCHEMA`].

mod comments;
mod content;
mod lines;
mod overview;
mod since;
mod view;

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::cli::{JsonArgs, JsonCmd, JsonCommentCmd, ViewArgs};
use crate::comment::content::BlobReader;
use crate::config::Config;
use crate::diff::FileDiff;
use crate::review::ReviewStore;
use crate::since::Seen;
use crate::state;
use overview::About;
use view::View;

const SCHEMA: u32 = 1;

/// Why a command failed, by a code that programs can go by.
#[derive(Debug, Serialize)]
struct Failure {
    code: &'static str,
    message: String,
    /// The file's hash now, when it isn't the one given.
    #[serde(skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
}

fn fail<T>(code: &'static str, message: impl Into<String>) -> Result<T, Failure> {
    let message = message.into();
    Err(Failure {
        code,
        message,
        hash: None,
    })
}

/// What every reply starts with.
#[derive(Serialize)]
struct Reply<T> {
    schema: u32,
    riffnav: &'static str,
    #[serde(flatten)]
    body: T,
}

#[derive(Serialize)]
struct Failed {
    error: Failure,
}

fn print(body: impl Serialize) -> Result<()> {
    let reply = Reply {
        schema: SCHEMA,
        riffnav: env!("CARGO_PKG_VERSION"),
        body,
    };
    say!("{}", serde_json::to_string(&reply)?)?;
    Ok(())
}

pub fn run(args: JsonArgs, config: Option<&Path>) -> Result<()> {
    leave_index_alone();
    match answer(args, config) {
        Ok(printed) => printed,
        Err(error) => {
            print(Failed { error })?;
            std::process::exit(1);
        }
    }
}

/// Have git leave out the index refresh that reading does on the side, and with it
/// `index.lock`: agents work in the repository at the same time. `git diff` has a
/// setting of its own for that and doesn't heed the variable.
fn leave_index_alone() {
    let count = std::env::var("GIT_CONFIG_COUNT").ok();
    let count: usize = count.and_then(|n| n.parse().ok()).unwrap_or(0);
    let settings = [
        ("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string()),
        ("GIT_CONFIG_COUNT".to_string(), (count + 1).to_string()),
        (
            format!("GIT_CONFIG_KEY_{count}"),
            "diff.autoRefreshIndex".to_string(),
        ),
        (format!("GIT_CONFIG_VALUE_{count}"), "false".to_string()),
    ];
    for (name, value) in settings {
        // SAFETY: nothing has started a thread yet.
        unsafe { std::env::set_var(name, value) };
    }
}

/// Run the command and print its reply. The outer error is the command's own, and
/// the inner one is about writing the reply.
fn answer(args: JsonArgs, config: Option<&Path>) -> Result<Result<()>, Failure> {
    let config = match Config::load(config) {
        Ok(config) => config,
        Err(e) => return fail("bad_config", format!("{e:#}")),
    };
    if let Some(dir) = &args.dir
        && let Err(e) = std::env::set_current_dir(dir)
    {
        return fail("not_a_repo", format!("{}: {e}", dir.display()));
    }
    let Some(repo) = crate::git::toplevel(Path::new(".")) else {
        return fail("not_a_repo", "not inside a git work tree");
    };
    let load = |only: Option<&str>, view: ViewArgs, since_viewed: bool| {
        let scope = |_: Option<&str>| since_viewed.then(state::detect_scope).flatten();
        let (view, scope) = View::load_beside(only, view, &config, repo.clone(), scope)?;
        match since_viewed {
            true => view.since_viewed(&config, scope),
            false => Ok(view),
        }
    };
    Ok(match args.command {
        JsonCmd::Overview {
            view,
            split,
            if_changed,
        } => {
            let (view, about) = View::load_beside(None, view, &config, repo, About::read)?;
            print(overview::overview(
                &view, about, &config, split, if_changed,
            )?)
        }
        JsonCmd::Files {
            view,
            since_viewed,
            no_syntax,
            copies,
            rows,
            max_rows,
            max_bytes,
            paths,
        } => {
            if rows.is_some() && paths.len() != 1 {
                return fail("bad_request", "--rows takes a single path");
            }
            let view = load(None, view, since_viewed)?;
            let wanted = content::Wanted {
                syntax: !no_syntax,
                copies,
                rows: rows.unwrap_or(0..usize::MAX),
                max_rows: max_rows.unwrap_or(usize::MAX),
                max_bytes: max_bytes.unwrap_or(usize::MAX),
            };
            print(content::files(&view, &paths, &wanted))
        }
        JsonCmd::Lines {
            view,
            since_viewed,
            from,
            to,
            max_bytes,
            no_syntax,
            path,
        } => {
            let view = load(Some(&path), view, since_viewed)?;
            print(lines::lines(
                &view,
                &path,
                from..=to,
                max_bytes,
                !no_syntax,
            )?)
        }
        JsonCmd::Search {
            view,
            since_viewed,
            max,
            query,
        } => {
            let view = load(None, view, since_viewed)?;
            print(content::search(&view, &query, max))
        }
        JsonCmd::Comments {
            view,
            unsent,
            if_changed,
        } => match unsent {
            true => print(comments::unsent()?),
            false => {
                let scope = |_: Option<&str>| state::detect_scope();
                let (view, scope) = View::load_beside(None, view, &config, repo, scope)?;
                print(comments::comments(&view, scope, &config, if_changed)?)
            }
        },
        JsonCmd::Comment(command) => match command {
            JsonCommentCmd::Add(mut args) => {
                let view = std::mem::take(&mut args.view);
                let view = View::load(Some(&args.path), view, &config, repo)?;
                print(comments::add(&view, &config, &args)?)
            }
            JsonCommentCmd::Reply { to, body } => print(comments::reply(&config, &to, &body)?),
            JsonCommentCmd::Edit { id, body } => print(comments::edit(&config, &id, &body)?),
            JsonCommentCmd::Rm { id, replies } => print(comments::remove(&config, &id, replies)?),
        },
        JsonCmd::Notify { terminal } => print(comments::notify(&terminal)?),
        JsonCmd::Viewed {
            view,
            set,
            hash,
            path,
            ..
        } => {
            let view = View::load(Some(&path), view, &config, repo)?;
            print(viewed(&view, &config, &path, &hash, set)?)
        }
    })
}

#[derive(Serialize)]
struct Viewed<'a> {
    path: &'a str,
    hash: &'a str,
    viewed: bool,
}

fn viewed<'a>(
    view: &View,
    config: &Config,
    path: &'a str,
    hash: &'a str,
    set: bool,
) -> Result<Viewed<'a>, Failure> {
    let files = view.named(path)?;
    let now: Vec<u128> = files.iter().map(|f| view::viewed_hash(f)).collect();
    let Some(&key) = now.iter().find(|now| view::hex(**now) == hash) else {
        let message = format!("{path} has changed since it was read");
        return Err(Failure {
            code: "changed",
            message,
            hash: now.first().copied().map(view::hex),
        });
    };
    // This may be all that ever marks files here, so it sweeps up as a window does.
    let mut store = ReviewStore::load(config.review_retention_days);
    if store.path().is_none() {
        return fail("store_failed", "no state directory to keep marks in");
    }
    let file = files.iter().find(|f| view::viewed_hash(f) == key);
    let seen = file.filter(|_| set).and_then(|file| {
        let mut reader = BlobReader::new(Some(view.repo.clone()));
        Seen::of(file, &view.files, &mut reader)
    });
    match store.set(key, path, set, seen) {
        Ok(()) => Ok(Viewed {
            path,
            hash,
            viewed: set,
        }),
        Err(e) => fail("store_failed", e.to_string()),
    }
}

/// UTF-16 offsets into `text`, which is what JavaScript counts, from ascending or
/// repeated byte offsets.
struct Utf16<'a> {
    text: &'a str,
    ascii: bool,
    at: usize,
    units: usize,
}

impl<'a> Utf16<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            ascii: text.is_ascii(),
            at: 0,
            units: 0,
        }
    }

    fn at(&mut self, byte: usize) -> usize {
        if self.ascii {
            return byte;
        }
        self.units += self.text[self.at..byte].encode_utf16().count();
        self.at = byte;
        self.units
    }
}

/// `[start, end]` pairs, from ranges in order.
fn spans<'r>(
    text: &str,
    ranges: impl IntoIterator<Item = &'r std::ops::Range<usize>>,
) -> Vec<(usize, usize)> {
    let mut units = Utf16::new(text);
    let ranges = ranges.into_iter();
    ranges
        .map(|range| (units.at(range.start), units.at(range.end)))
        .collect()
}

type ClassSpan = (usize, usize, &'static str);

fn class_spans(text: &str, runs: &[crate::render::ClassRun]) -> Vec<ClassSpan> {
    let mut units = Utf16::new(text);
    let span = |run: &crate::render::ClassRun| {
        let (start, end) = (units.at(run.start), units.at(run.end));
        (start, end, run.class)
    };
    runs.iter().map(span).collect()
}

/// Why a file has no colors, if it's for its size.
fn syntax_skipped(file: &FileDiff) -> Option<&'static str> {
    (file.raw.len() > crate::render::MAX_FILE_BYTES).then_some("file-too-big")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_count_as_javascript_does() {
        // Two bytes and one unit, then four bytes and two units.
        let text = "é😀x한y";
        let ranges = [0..2, 2..6, 6..7, 10..11];
        assert_eq!(spans(text, &ranges), [(0, 1), (1, 3), (3, 4), (5, 6)]);
        assert_eq!(spans("plain", [&(1..3)]), [(1, 3)]);
    }
}
