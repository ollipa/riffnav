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
use crate::parallel::both;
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
    /// The view `args` ask for. For a command about the file `only`, if there's one, it
    /// may hold just that file.
    pub fn load(
        only: Option<&str>,
        args: ViewArgs,
        config: &Config,
        repo: PathBuf,
    ) -> Result<Self, Failure> {
        Self::load_beside(only, args, config, repo, |_| ()).map(|(view, ())| view)
    }

    /// [`Self::load`], with what `beside` asks git in the meantime, given the base.
    /// The diff takes the longest, and little else has to wait for it.
    pub fn load_beside<T: Send>(
        only: Option<&str>,
        args: ViewArgs,
        config: &Config,
        repo: PathBuf,
        beside: impl FnOnce(Option<&str>) -> T + Send,
    ) -> Result<(Self, T), Failure> {
        let load = |git: &GitDiff| match only.and_then(|path| git.load_alone(path)) {
            Some(text) => Ok(text),
            None => git.load(),
        };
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
            // The branch's base is still worth telling, to pick other views with.
            let (text, (base, beside)) = both(
                || load(&git),
                || {
                    let base = base(None, config);
                    let beside = beside(base.as_ref().ok().and_then(|base| base.as_deref()));
                    (base, beside)
                },
            );
            let text = loaded(text)?;
            return Ok((Self::new(repo, base?, shown, git, &text), beside));
        }

        let chosen = args.view.or(config.diff_source);
        let source = chosen.unwrap_or(DiffSource::Unstaged);
        let (mut git, text, base, beside) = if source.needs_base() {
            let Some(base) = base(args.base, config)? else {
                return fail("no_base", "no base branch found to compare with");
            };
            let git = GitDiff::diff(source, Some(base.clone()), vec![]);
            let (text, beside) = both(|| load(&git), || beside(Some(&base)));
            (git, text, Some(base), beside)
        } else {
            let git = GitDiff::diff(source, None, vec![]);
            let (text, found) = both(
                || match chosen {
                    Some(_) => load(&git),
                    // The view may turn out to be another.
                    None => git.load(),
                },
                || {
                    let base = base(args.base, config)?;
                    let beside = beside(base.as_deref());
                    Ok((base, beside))
                },
            );
            let (base, beside) = found?;
            (git, text, base, beside)
        };
        let mut text = loaded(text)?;
        git.base = base.clone();
        if chosen.is_none() {
            (git, text) = autodiff::fall_back(git, text);
        }
        let shown = Shown {
            kind: git.plain_source().map(name).unwrap_or_default(),
            commit: None,
        };
        Ok((Self::new(repo, base, shown, git, &text), beside))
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
