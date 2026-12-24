use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::autodiff::DiffSource;
use crate::comment::Side;
use crate::diff::FileDiff;
use crate::diff::path::shown;

#[derive(Parser, Debug)]
#[command(name = "riffnav", version, about = "A git diff pager with a file tree")]
pub struct Cli {
    /// What to review, and the CLI tools alongside it. Absent when a diff is
    /// piped in, which keeps `riffnav` usable as git's pager exactly as before.
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Start in side-by-side view.
    #[arg(short = 's', long, global = true, conflicts_with = "unified")]
    pub side_by_side: bool,

    /// Start in unified view.
    #[arg(short = 'u', long, global = true)]
    pub unified: bool,

    /// Use a specific config file instead of the default XDG location.
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Print the parsed file list and exit (debug; no TUI).
    #[arg(long, global = true, hide = true)]
    pub list: bool,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Review changes from git, like `git diff`
    ///
    /// Takes the same arguments as `git diff`, so `riffnav diff` can stand in
    /// for it. With no flags it shows unstaged work, as `git diff` does, plus
    /// the untracked files git leaves out.
    Diff(DiffArgs),

    /// Review a commit, like `git show`
    ///
    /// Takes the same arguments as `git show` (HEAD by default), so
    /// `riffnav show` can stand in for it.
    Show {
        /// Arguments passed straight through to `git show`
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "GIT_ARGS"
        )]
        args: Vec<String>,
    },
    /// Write a diff as JSON, for a program that draws it itself
    ///
    /// The format is described in docs/json.md in riffnav's repository.
    Json(JsonArgs),
    /// Read and write inline review comments on the current repo and branch.
    #[command(subcommand)]
    Comment(CommentCmd),
    /// Print the agent skill describing these commands, for a coding agent to
    /// load. `--path` prints where it was written instead of its contents.
    Skill {
        /// Write the skill to a file and print its path.
        #[arg(long)]
        path: bool,
    },
}

/// `riffnav diff`: a built-in view, chosen by flag, plus anything else the user
/// wants to hand to `git diff`.
#[derive(Args, Debug)]
pub struct DiffArgs {
    /// Everything since the branch forked: its commits plus all uncommitted work
    ///
    /// Committed, staged, unstaged and untracked, measured against the fork point
    /// — the whole of what the branch has done, whether or not you've committed
    /// it yet.
    #[arg(long, group = "view")]
    pub all: bool,

    /// All uncommitted work: staged and unstaged vs HEAD, plus untracked files
    #[arg(long, group = "view")]
    pub all_uncommitted: bool,

    /// What the branch adds over its base (`<base>...HEAD`) — the PR view
    #[arg(long, group = "view")]
    pub vs_base: bool,

    /// Staged changes only
    #[arg(long, group = "view")]
    pub staged: bool,

    /// Unstaged working-tree changes
    ///
    /// The default, so this is only worth spelling out to override a
    /// `diff_source` set in the config file.
    #[arg(long, group = "view")]
    pub unstaged: bool,

    /// Base branch for --all and --vs-base [default: detected]
    ///
    /// Detection picks origin/HEAD or a local main/master, whichever forks off
    /// the current branch later.
    #[arg(long, value_name = "REF")]
    pub base: Option<String>,

    /// The pre-1.1 name for `--vs-base`. Declared only so it can be turned into
    /// an error that names its replacement: without it the flag would fall
    /// through to git as a pass-through argument, and the user would get
    /// `error: invalid option: --committed` from a program they didn't call.
    #[arg(long, hide = true)]
    pub committed: bool,

    /// Arguments passed straight through to `git diff`
    ///
    /// A revision, a pathspec after `--`, `-w`, and so on. Any of these turn off
    /// the parts of riffnav that assume a plain view: cycling views with `d`,
    /// folding in untracked files, and the `diff_source` config default.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "GIT_ARGS"
    )]
    pub args: Vec<String>,
}

impl DiffArgs {
    /// The view the flags select, or `None` to fall back to the `diff_source`
    /// config key (and then to unstaged, matching `git diff`).
    pub fn view(&self) -> Option<DiffSource> {
        [
            (self.all, DiffSource::All),
            (self.all_uncommitted, DiffSource::AllUncommitted),
            (self.staged, DiffSource::Staged),
            (self.unstaged, DiffSource::Unstaged),
            (self.vs_base, DiffSource::VsBase),
        ]
        .into_iter()
        .find_map(|(given, source)| given.then_some(source))
    }

    /// The renamed flag the user typed, if any, and what to type instead. `--all`
    /// isn't here: it still parses, having been reused for the wider view.
    pub fn renamed_flag(&self) -> Option<(&'static str, &'static str)> {
        self.committed.then_some(("--committed", "--vs-base"))
    }
}

/// Give back a `--` that clap ate, so a pathspec stays a pathspec.
///
/// clap reads a `--` sitting directly after the subcommand as its own value
/// escape and drops it, which would turn `riffnav diff -- main` into
/// `git diff main` — a *revision*, not the file called `main`. A `--` anywhere
/// later survives, so comparing how many the user typed against how many
/// arrived says whether one needs putting back.
pub fn git_args(args: Vec<String>) -> Vec<String> {
    restore_escape(args, std::env::args())
}

fn restore_escape(mut args: Vec<String>, raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let typed = raw.into_iter().filter(|a| a == "--").count();
    let kept = args.iter().filter(|a| *a == "--").count();
    if typed > kept {
        args.insert(0, "--".to_string());
    }
    args
}

#[derive(Args, Debug)]
pub struct JsonArgs {
    /// Run as if started in this directory
    #[arg(short = 'C', global = true, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    #[command(subcommand)]
    pub command: JsonCmd,
}

/// What a `riffnav json` command looks at. With neither a view nor a commit, it's
/// what `riffnav diff` would show.
#[derive(Args, Debug, Default)]
pub struct ViewArgs {
    /// One of riffnav's views of the branch [default: as `riffnav diff` picks]
    #[arg(long, value_name = "VIEW")]
    pub view: Option<DiffSource>,
    /// A commit instead of a view
    #[arg(long, value_name = "REV", conflicts_with_all = ["view", "base"])]
    pub commit: Option<String>,
    /// Base branch for the views that need one [default: detected]
    #[arg(long, value_name = "REF")]
    pub base: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum JsonCmd {
    /// The files that changed, without their content
    Overview {
        #[command(flatten)]
        view: ViewArgs,
        /// Also count the rows of the side-by-side layout
        #[arg(long)]
        split: bool,
        /// Answer just `same` if the reply's `rev` would be this one
        #[arg(long, value_name = "REV")]
        if_changed: Option<String>,
    },
    /// The hunks and lines of files
    Files {
        #[command(flatten)]
        view: ViewArgs,
        /// Only what changed since each file was last marked viewed
        #[arg(long)]
        since_viewed: bool,
        /// Leave out the syntax classes, which take the most time
        #[arg(long)]
        no_syntax: bool,
        /// Also look for code copied from elsewhere, which can take 2 seconds
        #[arg(long)]
        copies: bool,
        /// Only rows A up to but not including B, of a single file
        #[arg(long, value_name = "A..B", value_parser = row_range)]
        rows: Option<std::ops::Range<usize>>,
        /// Stop after this many rows, over all files
        #[arg(long, value_name = "N", value_parser = at_least_one)]
        max_rows: Option<usize>,
        /// Stop before the lines take more than this many bytes of JSON
        #[arg(long, value_name = "N")]
        max_bytes: Option<usize>,
        /// Paths as the overview names them, after `--`
        #[arg(last = true, required = true, value_name = "PATH")]
        paths: Vec<String>,
    },
    /// Lines of the new side of a file, changed or not
    Lines {
        #[command(flatten)]
        view: ViewArgs,
        /// Only what changed since each file was last marked viewed
        #[arg(long)]
        since_viewed: bool,
        /// The first line, counted from 1
        #[arg(long, value_name = "N", value_parser = at_least_one)]
        from: usize,
        /// The last line, which is included
        #[arg(long, value_name = "N", value_parser = at_least_one)]
        to: usize,
        /// Stop before the lines take more than this many bytes of JSON
        #[arg(long, value_name = "N")]
        max_bytes: Option<usize>,
        /// Leave out the syntax classes
        #[arg(long)]
        no_syntax: bool,
        /// The path as the overview names it, after `--`
        #[arg(last = true, required = true, value_name = "PATH")]
        path: String,
    },
    /// Search the lines of the diff, as `/` does
    Search {
        #[command(flatten)]
        view: ViewArgs,
        /// Only what changed since each file was last marked viewed
        #[arg(long)]
        since_viewed: bool,
        /// Matches to give before stopping
        #[arg(long, value_name = "N", default_value_t = 1000)]
        max: usize,
        /// The text to find, after `--`. Case counts only if it has a capital
        #[arg(last = true, required = true, value_name = "TEXT")]
        query: String,
    },
    /// The review comments, where their code is now
    Comments {
        #[command(flatten)]
        view: ViewArgs,
        /// Just count what no agent has been told about, which needs no diff
        #[arg(long, conflicts_with_all = ["view", "commit", "base", "if_changed"])]
        unsent: bool,
        /// Answer just `same` if the reply's `rev` would be this one
        #[arg(long, value_name = "REV")]
        if_changed: Option<String>,
    },
    /// Write, edit or delete a comment as the person
    #[command(subcommand)]
    Comment(JsonCommentCmd),
    /// Tell the agent in a herdr terminal about the unsent comments, as `S` does
    ///
    /// Tries once. If it's a bad time, the reply says why and nothing is typed.
    Notify {
        /// The terminal, as `hc` names it
        #[arg(long, value_name = "ID")]
        terminal: String,
    },
    /// Mark a file viewed or not, if its change is still the one seen
    #[command(group = clap::ArgGroup::new("mark").required(true))]
    Viewed {
        #[command(flatten)]
        view: ViewArgs,
        /// Mark it viewed
        #[arg(long, group = "mark")]
        set: bool,
        /// Take the mark away
        #[arg(long, group = "mark")]
        clear: bool,
        /// The file's `hash` in the overview
        #[arg(long, value_name = "HASH")]
        hash: String,
        /// The path as the overview names it, after `--`
        #[arg(last = true, required = true, value_name = "PATH")]
        path: String,
    },
}

/// `riffnav json comment add`: a comment by the person.
#[derive(Args, Debug)]
pub struct AddCommentArgs {
    #[command(flatten)]
    pub view: ViewArgs,
    /// The side of the diff the lines are numbered on
    #[arg(long)]
    pub side: Side,
    /// The line it's on, or the last of several
    #[arg(long, value_name = "N", value_parser = line_number)]
    pub line: u32,
    /// The first line, if it's on several
    #[arg(long, value_name = "N", value_parser = line_number)]
    pub start_line: Option<u32>,
    /// The file's `rev`; fails if that isn't its diff any more
    #[arg(long, value_name = "REV")]
    pub rev: Option<String>,
    /// The text. Written as `--body=TEXT`, it can start with a dash
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub body: String,
    /// The path as the overview names it, after `--`
    #[arg(last = true, required = true, value_name = "PATH")]
    pub path: String,
}

#[derive(Subcommand, Debug)]
pub enum JsonCommentCmd {
    /// Comment on a line, or on several
    Add(AddCommentArgs),
    /// Answer a comment
    Reply {
        #[arg(long, value_name = "ID")]
        to: String,
        /// The text. Written as `--body=TEXT`, it can start with a dash
        #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
        body: String,
    },
    /// Change the text of one of the person's comments
    Edit {
        #[arg(long, value_name = "ID")]
        id: String,
        /// The text. Written as `--body=TEXT`, it can start with a dash
        #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
        body: String,
    },
    /// Delete a comment and the replies beneath it
    Rm {
        #[arg(long, value_name = "ID")]
        id: String,
        /// How many replies are known of; fails if there are more
        #[arg(long, value_name = "N")]
        replies: Option<usize>,
    },
}

fn line_number(text: &str) -> Result<u32, String> {
    let number = text.parse().ok().filter(|n| *n > 0);
    number.ok_or_else(|| "expected a line number, from 1 up".to_string())
}

fn row_range(text: &str) -> Result<std::ops::Range<usize>, String> {
    let range = text
        .split_once("..")
        .and_then(|(from, to)| Some(from.parse().ok()?..to.parse().ok()?));
    range
        .filter(|range| !range.is_empty())
        .ok_or_else(|| "expected two row numbers such as 0..200".to_string())
}

fn at_least_one(text: &str) -> Result<usize, String> {
    let number = text.parse().ok().filter(|n| *n > 0);
    number.ok_or_else(|| "expected a number from 1 up".to_string())
}

#[derive(Subcommand, Debug)]
pub enum CommentCmd {
    /// Leave one comment on a line of a file's diff.
    Add(AddArgs),
    /// Apply a JSON batch of comments read from stdin. The whole batch is
    /// validated before any of it is written, so a typo can't half-apply.
    Apply {
        /// Read the batch from stdin (required, and the only input source).
        #[arg(long)]
        stdin: bool,
    },
    /// List existing comments.
    List {
        /// Only comments on this file.
        #[arg(long, value_name = "PATH")]
        file: Option<String>,
        /// Only comments by this author.
        #[arg(long, value_name = "NAME")]
        author: Option<String>,
        /// Emit JSON instead of a human-readable listing.
        #[arg(long)]
        json: bool,
    },
    /// Delete one comment and any replies beneath it.
    Rm {
        /// The short id shown by `comment list` (and beside each note in the UI).
        id: String,
    },
    /// Delete many comments at once.
    Clear {
        /// Only this file's comments, replies included: the ones `list --file` shows.
        #[arg(long, value_name = "PATH")]
        file: Option<String>,
        /// Required: deleting comments can't be undone.
        #[arg(long)]
        yes: bool,
    },
    /// Print the files and hunks a comment can be anchored to — start here, it's
    /// far smaller than the diff itself.
    Context {
        /// Emit JSON instead of a human-readable summary.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug)]
pub struct AddArgs {
    /// File to comment on, as it appears in the diff. Omitted for a reply.
    #[arg(long, value_name = "PATH")]
    pub file: Option<String>,
    /// Line number on the post-image (added/context) side.
    #[arg(long, value_name = "N", conflicts_with = "old_line")]
    pub new_line: Option<u32>,
    /// Line number on the pre-image (removed/context) side.
    #[arg(long, value_name = "N")]
    pub old_line: Option<u32>,
    /// The comment text. Pass `-` to read it from stdin.
    #[arg(long, value_name = "TEXT")]
    pub body: String,
    /// Name to record as the author [default: $USER].
    #[arg(long, value_name = "NAME")]
    pub author: Option<String>,
    /// Thread this comment under an existing one, by id.
    ///
    /// A reply takes no anchor of its own: it inherits the file and line of the
    /// comment it answers, so `--file` and the line flags must be left off.
    #[arg(long, value_name = "ID")]
    pub reply_to: Option<String>,
}

/// `--list` debug output: the parsed files with status and ± counts.
pub fn print_list(files: &[FileDiff]) -> anyhow::Result<()> {
    say!("{} file(s):", files.len())?;
    for f in files {
        say!(
            "  {} {:<48} +{} -{}",
            f.status.sigil(),
            shown(f.path()),
            f.additions,
            f.deletions
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn argv(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    fn parsed(line: &str) -> Vec<String> {
        match Cli::parse_from(line.split_whitespace()).command {
            Some(Command::Diff(args)) => restore_escape(args.args, argv(line)),
            Some(Command::Show { args }) => restore_escape(args, argv(line)),
            other => panic!("expected a diff/show command, got {other:?}"),
        }
    }

    #[test]
    fn the_cli_is_internally_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_leading_pathspec_escape_survives_clap() {
        // clap eats the `--` here, so it has to be put back: without it git reads
        // `feat` as a revision, not as the file of that name.
        assert_eq!(parsed("riffnav diff -- feat"), ["--", "feat"]);
        assert_eq!(parsed("riffnav show -- feat"), ["--", "feat"]);
        assert_eq!(parsed("riffnav diff --staged -- a b"), ["--", "a", "b"]);
    }

    #[test]
    fn a_later_pathspec_escape_is_left_alone() {
        // clap only eats the first `--`, and only when nothing precedes it — one
        // after a revision arrives intact and must not be doubled.
        assert_eq!(parsed("riffnav diff HEAD -- a"), ["HEAD", "--", "a"]);
        assert_eq!(parsed("riffnav diff -w -- a"), ["-w", "--", "a"]);
        assert_eq!(parsed("riffnav diff HEAD~3"), ["HEAD~3"]);
        assert_eq!(parsed("riffnav diff"), Vec::<String>::new());
    }

    #[test]
    fn view_flags_map_to_diff_sources() {
        let view = |line: &str| match Cli::parse_from(line.split_whitespace()).command {
            Some(Command::Diff(args)) => args.view(),
            _ => panic!("expected a diff command"),
        };
        assert_eq!(view("riffnav diff --all"), Some(DiffSource::All));
        assert_eq!(
            view("riffnav diff --all-uncommitted"),
            Some(DiffSource::AllUncommitted)
        );
        assert_eq!(view("riffnav diff --vs-base"), Some(DiffSource::VsBase));
        assert_eq!(view("riffnav diff --staged"), Some(DiffSource::Staged));
        assert_eq!(view("riffnav diff --unstaged"), Some(DiffSource::Unstaged));
        // No flag defers to the config file, and then to unstaged.
        assert_eq!(view("riffnav diff"), None);
    }

    #[test]
    fn view_flags_are_mutually_exclusive() {
        assert!(Cli::try_parse_from(["riffnav", "diff", "--all", "--staged"]).is_err());
    }

    #[test]
    fn riffnavs_own_flags_work_on_either_side_of_the_subcommand() {
        assert!(Cli::parse_from(["riffnav", "-s", "diff"]).side_by_side);
        assert!(Cli::parse_from(["riffnav", "diff", "-s"]).side_by_side);
    }
}
