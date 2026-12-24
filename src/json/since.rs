//! What's new in each file since it was marked viewed, for `overview` and
//! `--since-viewed`.

use std::collections::HashSet;

use serde::Serialize;

use super::view::{self, View};
use super::{Failure, fail, overview};
use crate::comment::content::BlobReader;
use crate::config::Config;
use crate::diff::FileDiff;
use crate::parallel;
use crate::review::{Earlier, ReviewStore};
use crate::since::{NO_BLOB, as_shown, carry, compare, same_blob, sides};
use crate::state::Scope;

/// A file as it was when marked viewed, compared with what it is now.
pub struct Compared {
    pub file: FileDiff,
    /// What the old side of `file` is: the text that was seen, brought up to date
    /// with the base branch.
    pub old: String,
    pub at: u64,
}

/// What a reply says of a comparison.
#[derive(Clone, Serialize)]
pub struct Summary {
    /// Unix seconds when the file was marked viewed.
    at: u64,
    additions: u32,
    deletions: u32,
    rev: String,
    rows: usize,
    width: usize,
}

impl Compared {
    pub fn summary(&self, tab: u8) -> Summary {
        let (rows, width) = overview::size(&self.file, tab);
        Summary {
            at: self.at,
            additions: self.file.additions,
            deletions: self.file.deletions,
            rev: view::rev(&self.file),
            rows,
            width,
        }
    }
}

/// Compare each file of the view that was marked viewed before with what it was then.
/// Those still viewed are left out.
pub fn compared(view: &View, review: &ReviewStore) -> Vec<Option<Compared>> {
    struct Work<'a> {
        file: &'a FileDiff,
        old: Option<String>,
        new: String,
        earlier: Earlier,
    }
    // A commit stays as it is, so nothing in one is new.
    let commit = view.shown.commit.is_some();
    let work = view.files.iter().map(|file| {
        if commit || !review.knows(file.path()) || review.is_viewed(view::viewed_hash(file)) {
            return None;
        }
        let (old, new) = sides(file, &view.files)?;
        let earlier = review.earlier(file.path(), old.as_deref())?;
        Some(Work {
            file,
            old,
            new,
            earlier,
        })
    });
    let work: Vec<Option<Work>> = work.collect();

    let bases = |work: &Work| {
        let (then, now) = (work.earlier.old.clone()?, work.old.clone()?);
        (!same_blob(&then, &now)).then_some((then, now))
    };
    let mut wants: Vec<(Option<&str>, String)> = Vec::new();
    for work in work.iter().flatten() {
        wants.push((work.file.new_path.as_deref(), work.new.clone()));
        if let Some((then, now)) = bases(work) {
            wants.extend([(None, then), (None, now)]);
        }
    }
    wants.retain(|(_, id)| id != NO_BLOB);
    let mut reader = BlobReader::new(Some(view.repo.clone()));
    let wants: Vec<(Option<&str>, &str)> = wants.iter().map(|(p, id)| (*p, id.as_str())).collect();
    reader.read(&wants);
    let mut read = |id: &str| match id {
        NO_BLOB => Some(String::new()),
        id => Some(as_shown(&reader.get(None, id)?.text)),
    };
    let ready = work.into_iter().map(|work| {
        let work = work?;
        let new = read(&work.new)?;
        let bases = bases(&work).and_then(|(then, now)| Some((read(&then)?, read(&now)?)));
        Some((work, new, bases))
    });
    let ready: Vec<_> = ready.collect();
    parallel::map(&ready, |ready| {
        let (work, new, bases) = ready.as_ref()?;
        let mut old = as_shown(&work.earlier.text);
        if let Some((then, now)) = bases {
            old = carry(&old, then, now);
        }
        Some(Compared {
            file: compare(work.file, &old, new),
            old,
            at: work.earlier.at,
        })
    })
}

/// A view turned into what's new in it, by `--since-viewed`.
pub struct Since {
    /// One for each of the view's files.
    pub files: Vec<Original>,
    /// The files that have nothing to compare with.
    pub without: HashSet<String>,
}

/// What a file is in the view itself.
pub struct Original {
    pub hash: u128,
    pub rev: String,
    /// The old side of the comparison.
    pub old: String,
    pub summary: Summary,
}

impl View {
    /// Have the view hold the comparisons in place of its files. Those with none are
    /// left out.
    pub fn since_viewed(mut self, config: &Config, scope: Option<Scope>) -> Result<Self, Failure> {
        if self.shown.commit.is_some() {
            return fail("bad_request", "--since-viewed doesn't go with --commit");
        }
        let review = ReviewStore::open_in(scope, config.review_retention_days);
        let compared = compared(&self, &review);
        let mut since = Since {
            files: Vec::new(),
            without: HashSet::new(),
        };
        let mut files = Vec::new();
        for (file, compared) in self.files.iter().zip(compared) {
            let Some(compared) = compared else {
                since.without.insert(file.path().to_string());
                continue;
            };
            since.files.push(Original {
                hash: view::viewed_hash(file),
                rev: view::rev(file),
                summary: compared.summary(config.tab_width),
                old: compared.old,
            });
            files.push(compared.file);
        }
        self.files = files;
        self.since = Some(since);
        Ok(self)
    }
}
