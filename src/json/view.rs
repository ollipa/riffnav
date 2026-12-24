//! The diff a `riffnav json` command is about.

use std::path::PathBuf;

use serde::Serialize;
use twox_hash::XxHash3_128;

use super::since::Since;
use super::{Failure, fail};
use crate::autodiff::{self, DiffSource, GitDiff};
use crate::cli::ViewArgs;
use crate::config::Config;
use crate::diff::{self, FileDiff};
use crate::git;
use crate::tree;

/// How a reply names what it shows, in the words the command line takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shown {
    /// A view's name, or `commit`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

pub struct View {
    pub repo: PathBuf,
    pub base: Option<String>,
    pub shown: Shown,
    pub git: GitDiff,
    /// In the order the tree lists them.
    pub files: Vec<FileDiff>,
    /// Set when `files` are only what's new since they were marked viewed.
    pub since: Option<Since>,
}

impl View {
    pub fn load(args: ViewArgs, config: &Config, repo: PathBuf) -> Result<Self, Failure> {
        if let Some(rev) = &args.commit {
            let Some(id) = resolve(rev) else {
                return fail("bad_revision", format!("no commit {rev}"));
            };
            // Without the message, whose text is nobody's diff.
            let git = GitDiff::show(vec!["--format=".to_string(), id.clone()]);
            let shown = Shown {
                kind: "commit".to_string(),
                commit: Some(id),
            };
            let text = loaded(git.load())?;
            // The branch's base is still worth telling, to pick other views with.
            return Ok(Self::new(repo, base(None, config)?, shown, git, &text));
        }

        let base = base(args.base, config)?;
        let chosen = args.view.or(config.diff_source);
        let source = chosen.unwrap_or(DiffSource::Unstaged);
        if !source.available(base.is_some()) {
            return fail("no_base", "no base branch found to compare with");
        }
        let git = GitDiff::diff(source, base.clone(), vec![]);
        let (git, text) = match chosen {
            Some(_) => {
                let text = loaded(git.load())?;
                (git, text)
            }
            None => loaded(autodiff::load_or_fall_back(git))?,
        };
        let shown = Shown {
            kind: git.plain_source().map(name).unwrap_or_default(),
            commit: None,
        };
        Ok(Self::new(repo, base, shown, git, &text))
    }

    fn new(repo: PathBuf, base: Option<String>, shown: Shown, git: GitDiff, text: &str) -> Self {
        let mut files = diff::parse(text);
        // With the index left alone, git can list a file that was only touched,
        // with a header and nothing under it.
        files.retain(|file| file.raw.trim_end().contains('\n') || !file.raw.starts_with("diff "));
        let order = tree::file_order(&tree::build(&files));
        let mut files: Vec<Option<FileDiff>> = files.into_iter().map(Some).collect();
        let files = order.into_iter().filter_map(|at| files[at].take());
        Self {
            repo,
            base,
            shown,
            git,
            files: files.collect(),
            since: None,
        }
    }

    /// The hash and `rev` of the file at `at`, as the overview has them.
    pub fn identity(&self, at: usize) -> (String, String) {
        match &self.since {
            Some(since) => (hex(since.files[at].hash), since.files[at].rev.clone()),
            None => (hex(viewed_hash(&self.files[at])), rev(&self.files[at])),
        }
    }

    /// The entries for `path`: two when a file became a symlink or the other way
    /// round, which git shows as one deleted and one added.
    pub fn named(&self, path: &str) -> Result<Vec<&FileDiff>, Failure> {
        let files: Vec<&FileDiff> = self.files.iter().filter(|f| f.path() == path).collect();
        if files.is_empty() && self.lacks_comparison(path) {
            let message = format!("there's no earlier version of {path} to compare with");
            return fail("no_comparison", message);
        }
        if files.is_empty() {
            return fail("no_such_file", format!("{path} is not in this view"));
        }
        Ok(files)
    }

    /// Whether `path` is only missing for having nothing to compare with.
    pub fn lacks_comparison(&self, path: &str) -> bool {
        let since = self.since.as_ref();
        since.is_some_and(|since| since.without.contains(path))
    }
}

fn loaded<T>(result: anyhow::Result<T>) -> Result<T, Failure> {
    result.or_else(|e| fail("git_failed", format!("{e:#}")))
}

/// The commit `rev` names. Never read as an option, whatever it starts with.
fn resolve(rev: &str) -> Option<String> {
    let commit = format!("{rev}^{{commit}}");
    let flags = ["rev-parse", "--verify", "--quiet", "--end-of-options"];
    git::text(&[&flags[..], &[&commit]].concat())
}

/// The base branch: the one asked for, which has to exist, then the configured one
/// if this repository has it, then the detected one.
fn base(asked: Option<String>, config: &Config) -> Result<Option<String>, Failure> {
    let exists = |name: &String| !name.starts_with('-') && resolve(name).is_some();
    if let Some(name) = asked {
        if !exists(&name) {
            return fail("bad_revision", format!("no branch or commit {name}"));
        }
        return Ok(Some(name));
    }
    let configured = config.base_branch.clone().filter(exists);
    Ok(configured.or_else(autodiff::detect_base))
}

/// A view as `--view` spells it.
pub fn name(source: DiffSource) -> String {
    use clap::ValueEnum;
    let value = source.to_possible_value().expect("no view is hidden");
    value.get_name().to_string()
}

pub fn hex(hash: u128) -> String {
    format!("{hash:032x}")
}

/// What viewed marks go by: the change itself, whatever its context.
pub fn viewed_hash(file: &FileDiff) -> u128 {
    crate::review::file_hash(&file.raw)
}

/// What changes with anything in the file's diff.
pub fn rev(file: &FileDiff) -> String {
    hex(XxHash3_128::oneshot(file.raw.as_bytes()))
}
