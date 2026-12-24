//! Which of the person's comments no agent has been told about yet.
//!
//! The list is on disk, beside the comments, so it outlives the window they were
//! written in and is shared with other windows and `riffnav json`. It's a file of
//! its own because a riffnav from before it would drop what it doesn't know from
//! the comments file. [`CommentStore`] reads and writes both under one lock.
//!
//! Only comments the person writes go on it. They come off when a notice has told an
//! agent about them, or when an agent answers them.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use twox_hash::XxHash3_128;

use super::CommentStore;
use crate::state;

/// Ids a notice spells out before it just counts the rest.
const MAX_NAMED: usize = 10;

/// A comment to tell an agent about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsent {
    pub id: String,
    /// The agent was told about it once, and it has been edited since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// A hash of its text, which tells an edit made while a notice was on its way.
    text: String,
}

impl Unsent {
    pub(super) fn new(id: &str, body: &str, edited: bool) -> Self {
        Self {
            id: id.to_string(),
            edited,
            text: format!("{:032x}", XxHash3_128::oneshot(body.as_bytes())),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UnsentFile {
    unsent: Vec<Unsent>,
}

/// The list beside the comments file at `comments`.
fn path_beside(comments: &Path) -> PathBuf {
    comments.with_extension("unsent")
}

/// The list as it is on disk. One that's missing or doesn't parse is empty.
pub(super) fn read(comments: &Path) -> io::Result<Vec<Unsent>> {
    match std::fs::read_to_string(path_beside(comments)) {
        Ok(text) => Ok(serde_json::from_str::<UnsentFile>(&text)
            .unwrap_or_default()
            .unsent),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub(super) fn write(comments: &Path, unsent: &[Unsent]) -> io::Result<()> {
    let path = path_beside(comments);
    if unsent.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let unsent = unsent.to_vec();
    let json = serde_json::to_vec_pretty(&UnsentFile { unsent })?;
    match state::write_atomic(&path, &json) {
        true => Ok(()),
        false => Err(io::Error::other(format!(
            "couldn't write {}",
            path.display()
        ))),
    }
}

/// Where a branch's comments are, for sending them from another thread.
#[derive(Debug, Clone)]
pub struct Mailbox {
    pub(super) path: PathBuf,
    pub(super) root: PathBuf,
    pub(super) repo: String,
    pub(super) branch: String,
}

/// What there is to send right now.
pub enum Claim {
    Ready(Letter),
    /// Everything has been sent, answered or deleted since.
    Nothing,
    /// Another window, or `riffnav json notify`, is sending.
    Busy,
}

/// A notice about to be typed. No one else sends this branch's comments while it's
/// held, so they can't go twice.
pub struct Letter {
    mailbox: Mailbox,
    unsent: Vec<Unsent>,
    _sending: std::fs::File,
}

impl Mailbox {
    /// Take what's unsent now, of `only` those ids if given.
    pub fn claim(&self, only: Option<&[String]>) -> io::Result<Claim> {
        // Not the comments' own lock: typing can take half a minute, and comments
        // are still written meanwhile.
        let dir = state::scope_path(
            &self.root.with_file_name("sending"),
            &self.repo,
            &self.branch,
        )
        .with_extension("");
        let sending = match state::try_lock(&dir) {
            Ok(Some(lock)) => lock,
            Ok(None) => return Ok(Claim::Busy),
            Err(e) => return Err(e),
        };
        let store = self.open()?;
        let mut unsent = store.unsent().to_vec();
        if let Some(only) = only {
            unsent.retain(|u| only.contains(&u.id));
        }
        if unsent.is_empty() {
            return Ok(Claim::Nothing);
        }
        Ok(Claim::Ready(Letter {
            mailbox: self.clone(),
            unsent,
            _sending: sending,
        }))
    }

    fn open(&self) -> io::Result<CommentStore> {
        CommentStore::open_mailbox(self)
    }
}

#[cfg(test)]
impl Mailbox {
    /// [`Self::claim`], once the lock is free. Tests start programs in parallel, and
    /// each holds a copy of every open lock for the moment before it runs.
    pub fn claim_when_free(&self, only: Option<&[String]>) -> Claim {
        loop {
            match self.claim(only).unwrap() {
                Claim::Busy => std::thread::sleep(std::time::Duration::from_millis(1)),
                claim => return claim,
            }
        }
    }
}

impl Letter {
    pub fn ids(&self) -> Vec<String> {
        self.unsent.iter().map(|u| u.id.clone()).collect()
    }

    /// The one line typed into the agent's terminal. It reads as if the person
    /// typed it, so it says who it's from and what it's about, and where: the agent
    /// may be in another worktree or on another branch.
    pub fn text(&self) -> String {
        notice_text(&self.unsent, &self.mailbox.repo, &self.mailbox.branch)
    }

    /// Note that the agent has been told.
    pub fn sent(self) -> io::Result<()> {
        let mut store = self.mailbox.open()?;
        store.update(|store| store.mark_sent(&self.unsent))
    }
}

pub fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

fn notice_text(unsent: &[Unsent], repo: &str, branch: &str) -> String {
    let edited = unsent.iter().filter(|u| u.edited).count();
    let new = unsent.len() - edited;
    let what = match (new, edited) {
        (new, 0) => format!(
            "left {new} new review {} for you",
            plural(new, "comment", "comments")
        ),
        (0, edited) => format!(
            "edited {edited} review {} you were told about",
            plural(edited, "comment", "comments")
        ),
        (new, edited) => format!(
            "left {new} new review {} for you and edited {edited} you were told about",
            plural(new, "comment", "comments")
        ),
    };
    let name = |u: &Unsent| format!("#{}{}", u.id, if u.edited { " (edited)" } else { "" });
    let mut names: Vec<String> = unsent.iter().take(MAX_NAMED).map(name).collect();
    if unsent.len() > MAX_NAMED {
        names.push(format!("{} more", unsent.len() - MAX_NAMED));
    }
    let names = names.join(", ");
    let them = plural(unsent.len(), "it", "them");
    let branch = match branch {
        "(detached)" => "detached HEAD".to_string(),
        branch => format!("branch {branch}"),
    };
    format!(
        "[riffnav] The user {what} in {repo} ({branch}): {names}. \
         Read {them} with `riffnav comment list` from that folder. \
         If riffnav's comment commands aren't in your context, `riffnav skill` explains them."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comment::testing::note;
    use crate::testing::TempDir;

    #[test]
    fn a_notice_says_who_what_and_where() {
        let new = |id: &str| Unsent::new(id, "x", false);
        let edited = |id: &str| Unsent::new(id, "x", true);
        assert_eq!(
            notice_text(&[new("a1"), new("b2")], "/src/app", "main"),
            "[riffnav] The user left 2 new review comments for you in /src/app (branch main): \
             #a1, #b2. Read them with `riffnav comment list` from that folder. \
             If riffnav's comment commands aren't in your context, `riffnav skill` explains them."
        );
        let one = notice_text(&[new("a1")], "/r", "(detached)");
        assert!(one.contains("1 new review comment for you in /r (detached HEAD): #a1. Read it "));
        assert!(!one.contains('\n'), "one line, so it goes as one message");
        let both = notice_text(&[new("a1"), edited("b2")], "/r", "m");
        assert!(both.contains("left 1 new review comment for you and edited 1 you were"));
        assert!(both.contains("#a1, #b2 (edited)."), "{both}");
        let only = notice_text(&[edited("b2")], "/r", "m");
        assert!(only.contains("The user edited 1 review comment you were told about in /r"));
        let many: Vec<Unsent> = (0..12).map(|n| new(&n.to_string())).collect();
        assert!(notice_text(&many, "/r", "m").contains("#9, 2 more. Read"));
    }

    fn mailbox(dir: &TempDir) -> (CommentStore, Mailbox) {
        let store = CommentStore::with_path(dir.join("comments").join("scope.json"));
        let mailbox = store.mailbox().unwrap();
        (store, mailbox)
    }

    fn ready(mailbox: &Mailbox) -> Letter {
        match mailbox.claim_when_free(None) {
            Claim::Ready(letter) => letter,
            Claim::Nothing => panic!("nothing to send"),
            Claim::Busy => unreachable!("waited out"),
        }
    }

    #[test]
    fn only_one_sender_has_the_comments_at_a_time() {
        let dir = TempDir::new("claim");
        let (mut store, mailbox) = mailbox(&dir);
        let id = store.update(|s| s.add_own(note("f", 1, "mine"))).unwrap();
        let letter = ready(&mailbox);
        assert_eq!(letter.ids(), [id]);
        assert!(matches!(mailbox.claim(None).unwrap(), Claim::Busy));
        letter.sent().unwrap();
        assert!(matches!(mailbox.claim_when_free(None), Claim::Nothing));
        store.reload();
        assert!(store.unsent().is_empty());
    }

    /// A notice that never went leaves its comments for the next one.
    #[test]
    fn a_letter_not_sent_changes_nothing() {
        let dir = TempDir::new("unsent-dropped");
        let (mut store, mailbox) = mailbox(&dir);
        store.update(|s| s.add_own(note("f", 1, "mine"))).unwrap();
        drop(ready(&mailbox));
        assert_eq!(ready(&mailbox).ids().len(), 1);
    }

    #[test]
    fn an_edit_while_a_notice_is_on_its_way_is_news_again() {
        let dir = TempDir::new("unsent-edit");
        let (mut store, mailbox) = mailbox(&dir);
        let (a, b) = store
            .update(|s| {
                let a = s.add_own(note("f", 1, "first"));
                (a, s.add_own(note("f", 2, "second")))
            })
            .unwrap();
        let letter = ready(&mailbox);
        store.update(|s| s.rewrite(&a, "first, better")).unwrap();
        letter.sent().unwrap();
        store.reload();
        let left = store.unsent();
        assert_eq!(left.len(), 1, "{b} is done");
        assert!(left[0].id == a && left[0].edited);
        assert!(store.get(&a).unwrap().edited.is_some());
    }
}
