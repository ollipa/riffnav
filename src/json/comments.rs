//! `riffnav json comments`, `comment …` and `notify`: the review comments, written
//! as the person and not as an agent.
//!
//! What a comment can be on is judged by the view asked for, never by what a window
//! shows, and a window's session file is neither read nor written.

use std::ffi::OsStr;

use anyhow::Context;
use serde::Serialize;
use twox_hash::XxHash3_128;

use super::content::numbered;
use super::view::{Shown, View, hex, rev, viewed_hash};
use super::{Failure, fail, lines};
use crate::autodiff::View as GitView;
use crate::cli::AddCommentArgs;
use crate::comment::content::{BlobReader, FileBlobs};
use crate::comment::reanchor::{Current, inherit};
use crate::comment::{Comment, CommentStore, Side};
use crate::config::Config;
use crate::diff::{self, FileDiff};
use crate::herdr::{Attempt, DRAFT, SENDING, attempt, has_agent};
use crate::state::{self, Scope};

#[derive(Serialize)]
#[serde(untagged)]
pub enum Comments {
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
pub struct Body {
    view: Shown,
    #[serde(flatten)]
    unsent: Unsent,
    threads: Vec<Thread>,
}

/// What there is to tell an agent, which takes no diff to know.
#[derive(Serialize)]
pub struct Unsent {
    unsent: usize,
    /// The folder that changes when a comment does.
    watch: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    path: String,
    side: Side,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<u32>,
    line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_row: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row: Option<usize>,
    outdated: bool,
    /// The file's change isn't the one it was written on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stale: bool,
    comments: Vec<Note>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    id: String,
    author: String,
    mine: bool,
    created: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    edited: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unsent: bool,
    body: String,
}

impl Note {
    fn of(store: &CommentStore, c: &Comment, me: &str) -> Self {
        Self {
            id: c.id.clone(),
            author: c.author.clone(),
            mine: c.author == me,
            created: c.created,
            edited: c.edited,
            reply_to: c.reply_to.clone(),
            unsent: store.is_unsent(&c.id),
            body: c.body.clone(),
        }
    }
}

/// The branch's comments, if there's somewhere to keep them.
fn open() -> Result<CommentStore, Failure> {
    open_in(state::detect_scope())
}

fn open_in(scope: Option<Scope>) -> Result<CommentStore, Failure> {
    let store = CommentStore::open_in(scope);
    match store.path() {
        Some(_) => Ok(store),
        None => fail("store_failed", "no state directory to keep comments in"),
    }
}

/// [`CommentStore::update`] for a change that can be refused.
fn update<R>(
    store: &mut CommentStore,
    f: impl FnOnce(&mut CommentStore) -> Result<R, Failure>,
) -> Result<R, Failure> {
    match store.update(f) {
        Ok(result) => result,
        Err(e) => fail("store_failed", e.to_string()),
    }
}

/// What changes with anything about the comments, wherever their code is.
pub fn digest(store: &CommentStore) -> String {
    let all = (store.all(), store.unsent());
    let text = serde_json::to_vec(&all).unwrap_or_default();
    hex(XxHash3_128::oneshot(&text))
}

pub fn unsent() -> Result<Unsent, Failure> {
    Ok(summary(&open()?))
}

fn summary(store: &CommentStore) -> Unsent {
    // There has to be a folder to watch before the first comment is in it.
    let _ = std::fs::create_dir_all(store.root());
    Unsent {
        unsent: store.unsent().len(),
        watch: store.root().to_string_lossy().into_owned(),
    }
}

pub fn comments(
    view: &View,
    scope: Option<Scope>,
    config: &Config,
    known: Option<String>,
) -> Result<Comments, Failure> {
    let mut store = open_in(scope)?;
    let unsent = summary(&store);
    let me = config.author();
    if follows(view) {
        // Where they are now, worked out for this reply alone. Whoever saves
        // comments next moves them for good.
        store.only_look();
        let mut reader = BlobReader::new(Some(view.repo.clone()));
        let current = Current::new(view.files.iter().map(FileBlobs::of), &mut reader);
        current.prefetch(&store);
        if current.needs(&store) {
            current.apply(&mut store);
        }
    }

    let mut paths: Vec<&str> = view.files.iter().map(FileDiff::path).collect();
    let mut elsewhere: Vec<&str> = store.all().iter().map(|c| store.file_of(c)).collect();
    elsewhere.sort_unstable();
    paths.extend(elsewhere);
    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| seen.insert(*path));
    let mut threads = Vec::new();
    for path in paths {
        if store.count_for_file(path) > 0 {
            threads.extend(threads_of(view, &store, path, &me));
        }
    }

    let body = Body {
        view: view.shown.clone(),
        unsent,
        threads,
    };
    let text = serde_json::to_vec(&body).unwrap_or_default();
    let rev = hex(XxHash3_128::oneshot(&text));
    if known.as_ref() == Some(&rev) {
        return Ok(Comments::Same { same: true, rev });
    }
    Ok(Comments::Whole { rev, body })
}

/// Whether comments follow their code in `view`, as they do in a window: not in a
/// commit, which stays what it was.
fn follows(view: &View) -> bool {
    matches!(view.git.view, GitView::Diff(_))
}

fn threads_of(view: &View, store: &CommentStore, path: &str, me: &str) -> Vec<Thread> {
    let files: Vec<&FileDiff> = view.files.iter().filter(|f| f.path() == path).collect();
    let rows: Vec<Vec<diff::Row>> = files.iter().map(|file| diff::rows(file)).collect();
    let row = |side: Side, line: u32| {
        rows.iter().find_map(|rows| {
            let lines = numbered(rows);
            lines.iter().position(|&at| match side {
                Side::Old => rows[at].old == Some(line),
                Side::New => rows[at].new == Some(line),
            })
        })
    };
    let mut out: Vec<Thread> = Vec::new();
    for (_, comments) in store.threads(path) {
        for c in comments {
            if std::ptr::eq(store.root_of(c), c) {
                out.push(Thread {
                    path: path.to_string(),
                    side: c.side,
                    start_line: c.start_line,
                    line: c.line,
                    start_row: c.start_line.and_then(|line| row(c.side, line)),
                    row: row(c.side, c.line),
                    outdated: c.outdated,
                    stale: !files.is_empty() && files.iter().all(|f| c.is_stale(viewed_hash(f))),
                    comments: Vec::new(),
                });
            }
            // Each root comes with its replies straight after it.
            if let Some(thread) = out.last_mut() {
                thread.comments.push(Note::of(store, c, me));
            }
        }
    }
    out
}

#[derive(Serialize)]
pub struct Saved {
    comment: Note,
}

/// A comment's text as it's kept.
fn text(body: &str) -> Result<String, Failure> {
    match body.trim() {
        "" => fail("bad_request", "the comment is empty"),
        body => Ok(body.to_string()),
    }
}

pub fn add(view: &View, config: &Config, args: &AddCommentArgs) -> Result<Saved, Failure> {
    let body = text(&args.body)?;
    let files = view.named(&args.path)?;
    if let Some(known) = &args.rev
        && !files.iter().any(|file| rev(file) == *known)
    {
        let message = format!("{} has changed since it was read", args.path);
        return fail("changed", message);
    }
    let (side, line) = (args.side, args.line);
    let start = args.start_line.filter(|start| *start != line);
    if start.is_some_and(|start| start > line) {
        return fail("bad_line", "the first line comes after the last");
    }
    let Some(file) = place(view, &files, side, [start.unwrap_or(line), line]) else {
        let lines = start.map_or(line.to_string(), |start| format!("{start}-{line}"));
        let message = format!("{} has no {} line {lines} here", args.path, side.as_str());
        return fail("bad_line", message);
    };

    let mut store = open()?;
    let mut reader = BlobReader::new(Some(view.repo.clone()));
    let current = Current::new([FileBlobs::of(file)], &mut reader);
    // Read before the store's lock is taken, rather than under it.
    current.text(file.path(), side);
    let me = config.author();
    let mut comment = Comment {
        id: String::new(),
        file: file.path().to_string(),
        side,
        start_line: start,
        line,
        body,
        author: me.clone(),
        created: state::now_unix(),
        reply_to: None,
        diff_hash: Some(hex(viewed_hash(file))),
        snapshot: None,
        code: None,
        outdated: false,
        edited: None,
    };
    update(&mut store, |store| {
        current.stamp(store, &mut comment);
        let id = store.add_own(comment);
        saved(store, &id, &me)
    })
}

/// The one of `files` that has these lines: in its diff, or anywhere on its new
/// side, as the lines between two hunks can be opened and commented on too.
fn place<'a>(
    view: &View,
    files: &[&'a FileDiff],
    side: Side,
    wanted: [u32; 2],
) -> Option<&'a FileDiff> {
    let shows = |file: &&&FileDiff| {
        let hunks = diff::hunks(&file.raw);
        wanted.iter().all(|&line| {
            hunks.iter().any(|hunk| match side {
                Side::Old => hunk.contains_old(line),
                Side::New => hunk.contains_new(line),
            })
        })
    };
    if let Some(file) = files.iter().find(shows) {
        return Some(file);
    }
    let file = files
        .iter()
        .find(|f| side == Side::New && f.new_path.is_some())?;
    let text = lines::new_side(view, file).ok()?;
    let total = text.lines().count();
    wanted
        .iter()
        .all(|&line| (1..=total).contains(&(line as usize)))
        .then_some(*file)
}

fn saved(store: &CommentStore, id: &str, me: &str) -> Result<Saved, Failure> {
    let c = found(store, id)?;
    Ok(Saved {
        comment: Note::of(store, c, me),
    })
}

fn found<'a>(store: &'a CommentStore, id: &str) -> Result<&'a Comment, Failure> {
    match store.get(id) {
        Some(c) => Ok(c),
        None => fail("no_such_comment", format!("no comment with id {id}")),
    }
}

pub fn reply(config: &Config, to: &str, body: &str) -> Result<Saved, Failure> {
    let body = text(body)?;
    let me = config.author();
    update(&mut open()?, |store| {
        let parent = found(store, to)?.clone();
        let mut comment = Comment {
            id: String::new(),
            body,
            author: me.clone(),
            created: state::now_unix(),
            reply_to: Some(parent.id.clone()),
            edited: None,
            ..parent.clone()
        };
        inherit(store, &parent, &mut comment);
        let id = store.add_own(comment);
        saved(store, &id, &me)
    })
}

pub fn edit(config: &Config, id: &str, body: &str) -> Result<Saved, Failure> {
    let body = text(body)?;
    let me = config.author();
    update(&mut open()?, |store| {
        if found(store, id)?.author != me {
            return fail("not_yours", format!("comment {id} isn't by {me}"));
        }
        store.rewrite(id, &body);
        saved(store, id, &me)
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    removed: Vec<String>,
    /// An agent may know about it, and isn't told that it's gone.
    was_sent: bool,
}

pub fn remove(config: &Config, id: &str, replies: Option<usize>) -> Result<Removed, Failure> {
    let me = config.author();
    update(&mut open()?, |store| {
        let c = found(store, id)?;
        let unsent = store.unsent().iter().find(|u| u.id == id);
        let was_sent = c.author == me && unsent.is_none_or(|u| u.edited);
        let removed = store.thread_ids(id);
        if replies.is_some_and(|known| removed.len() - 1 > known) {
            let message = format!("comment {id} has a new reply");
            return fail("changed", message);
        }
        store.remove(id);
        Ok(Removed { removed, was_sent })
    })
}

#[derive(Serialize)]
pub struct Notified {
    result: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
    /// Why it couldn't be saved that the agent was told. Not a failure: the caller
    /// would try again, and the agent be told twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    unsaved: Option<String>,
}

/// Try once to tell the agent in `terminal` about the unsent comments.
pub fn notify(terminal: &str) -> Result<Notified, Failure> {
    let store = open()?;
    let mailbox = store.mailbox().expect("checked when it was opened");
    let done = |result, ids, why| Notified {
        result,
        ids,
        why,
        unsaved: None,
    };
    if store.unsent().is_empty() {
        return Ok(done("nothing", vec![], None));
    }
    let hc = OsStr::new("hc");
    let went = has_agent(hc, terminal)
        .context("asking hc about the terminal")
        .and_then(|has| match has {
            true => attempt(hc, terminal, &mailbox, None),
            false => Ok(Attempt::Gone),
        });
    Ok(match went {
        Ok(Attempt::Sent(ids)) => done("sent", ids, None),
        Ok(Attempt::Unsaved(ids, e)) => Notified {
            unsaved: Some(e),
            ..done("sent", ids, None)
        },
        Ok(Attempt::Nothing) => done("nothing", vec![], None),
        Ok(Attempt::Gone) => done("gone", vec![], None),
        Ok(Attempt::Waiting(why)) => {
            let why = match why.as_str() {
                DRAFT => "draft",
                SENDING => "sending",
                _ => "blocked",
            };
            done("waiting", vec![], Some(why))
        }
        Ok(Attempt::Failed(e)) => return fail("not_sent", e),
        Err(e) => return fail("not_checked", format!("{e:#}")),
    })
}
