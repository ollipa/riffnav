//! TOML configuration. Effective settings are resolved as
//! defaults < config file < CLI flags — this module owns the first two layers;
//! `main` applies the CLI overrides on top.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::app::Focus;
use crate::autodiff::DiffSource;
use crate::icons::IconStyle;
use crate::theme::DiffTheme;

/// User configuration, loaded from `config.toml`. Anything omitted falls back to
/// [`Config::default`].
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Start in side-by-side view rather than unified (CLI `-s`/`-u` win).
    pub side_by_side: bool,
    /// File-tree glyphs: `nerd` | `unicode` | `ascii`.
    pub icon_style: IconStyle,
    /// Diff color theme: `github-dark` | `github-light`. Switch at runtime with
    /// the `T` key.
    pub diff_theme: DiffTheme,
    /// Columns between tab stops in the diff.
    pub tab_width: u8,
    /// Show code that moved, within a file or between files, in its own muted
    /// color with a note saying where it went, rather than as a removal and an
    /// unrelated addition.
    pub detect_moves: bool,
    /// Add a note to an added block that duplicates code that still exists, saying
    /// where that is.
    pub detect_copies: bool,
    /// Columns reserved for the file-tree pane, including its right border. On a
    /// narrow terminal the tree starts at no more than a third of the width.
    pub tree_width: u16,
    /// Show the file tree on launch.
    pub show_tree: bool,
    /// Where keyboard focus starts: `diff` reads the first file right away (a
    /// single-file view — move between files with n/p), `tree` starts in the
    /// file list. Ignored when the tree is hidden.
    pub start_focus: Focus,
    /// Show the top summary bar.
    pub show_header: bool,
    /// Show the bottom hint/status bar.
    pub show_footer: bool,
    /// Expand folders shallower than this depth on launch; deeper folders start
    /// collapsed. The large default means everything starts expanded.
    pub open_depth: usize,
    /// Days to keep "viewed" review marks before they're garbage-collected:
    /// whole branch files untouched for longer are swept on launch, and older
    /// entries within an active file are pruned on save.
    pub review_retention_days: u64,
    /// After marking a file viewed with `v`, jump to the next unviewed file so
    /// review flows file-to-file. Unmarking never moves.
    pub review_auto_advance: bool,
    /// Push "viewed" marks to the matching GitHub PR (one-way) while reviewing
    /// the branch-vs-base view, so they tick GitHub's per-file "Viewed" checkbox
    /// too. Off by default; needs the `gh` CLI authenticated and a GitHub remote.
    pub review_sync_github: bool,
    /// Base branch for the branch-vs-base view. `None` auto-detects: origin/HEAD
    /// or a local main/master, whichever forks off the current branch later.
    /// `riffnav diff --base` overrides this.
    pub base_branch: Option<String>,
    /// Which view `riffnav diff` shows when no view flag is given. `None` means
    /// unstaged, matching plain `git diff`. The view flags override this.
    pub diff_source: Option<DiffSource>,
    /// Show inline review comments beside the code, and bind the keys that write
    /// them (`c` comment or reply, `x` delete, `]`/`[` jump). Turning this off
    /// also turns off the diff pane's line cursor, so `j`/`k` just scroll.
    pub show_comments: bool,
    /// Days to keep inline comments before they're garbage-collected, matching
    /// how `review_retention_days` ages out viewed marks.
    pub comment_retention_days: u64,
    /// Name recorded as the author of comments written here. `None` uses `$USER`.
    /// Also what tells "my" notes from an agent's when coloring author names.
    pub comment_author: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            side_by_side: false,
            icon_style: IconStyle::Nerd,
            diff_theme: DiffTheme::GitHubDark,
            tab_width: 4,
            detect_moves: true,
            detect_copies: true,
            tree_width: 32,
            show_tree: true,
            start_focus: Focus::Diff,
            show_header: true,
            show_footer: true,
            open_depth: 64,
            review_retention_days: 90,
            review_auto_advance: true,
            review_sync_github: false,
            base_branch: None,
            diff_source: None,
            show_comments: true,
            comment_retention_days: 90,
            comment_author: None,
        }
    }
}

impl Config {
    /// The name comments written by the person get.
    pub fn author(&self) -> String {
        self.comment_author
            .clone()
            .or_else(|| std::env::var("USER").ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "me".to_string())
    }

    /// Load config from `explicit` if given, otherwise the default XDG location.
    /// A missing *default* file is fine (use built-in defaults); a missing
    /// *explicit* file the user asked for is an error.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        if let Some(path) = explicit {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading config file {}", path.display()))?;
            return parse(&text, path);
        }
        let Some(path) = default_path() else {
            return Ok(Self::default());
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => parse(&text, &path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading config file {}", path.display())),
        }
    }
}

fn parse(text: &str, path: &Path) -> Result<Config> {
    toml::from_str(text).with_context(|| format!("parsing config file {}", path.display()))
}

/// `$XDG_CONFIG_HOME/riffnav/config.toml`, falling back to
/// `$HOME/.config/riffnav/config.toml`.
fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("riffnav").join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_toml(s: &str) -> Result<Config> {
        toml::from_str(s).map_err(Into::into)
    }

    #[test]
    fn empty_file_yields_defaults() {
        let c = from_toml("").unwrap();
        assert_eq!(c.tree_width, 32);
        assert!(c.show_tree);
        assert!(c.show_header);
        assert_eq!(c.icon_style, IconStyle::Nerd);
        assert!(!c.side_by_side);
        assert_eq!(c.start_focus, Focus::Diff);
    }

    #[test]
    fn start_focus_parses_from_string() {
        assert_eq!(
            from_toml("start_focus = \"tree\"").unwrap().start_focus,
            Focus::Tree
        );
        assert_eq!(
            from_toml("start_focus = \"diff\"").unwrap().start_focus,
            Focus::Diff
        );
        assert!(from_toml("start_focus = \"sideways\"").is_err());
    }

    #[test]
    fn partial_file_overrides_only_named_keys() {
        let c = from_toml("icon_style = \"ascii\"\ntree_width = 20\n").unwrap();
        assert_eq!(c.icon_style, IconStyle::Ascii);
        assert_eq!(c.tree_width, 20);
        // Untouched keys keep their defaults.
        assert!(c.show_tree);
        assert_eq!(c.open_depth, 64);
    }

    #[test]
    fn side_by_side_can_be_set() {
        assert!(from_toml("side_by_side = true").unwrap().side_by_side);
        assert!(!from_toml("side_by_side = false").unwrap().side_by_side);
    }

    #[test]
    fn detect_copies_defaults_on_and_can_be_turned_off() {
        assert!(from_toml("").unwrap().detect_copies);
        assert!(!from_toml("detect_copies = false").unwrap().detect_copies);
        assert!(from_toml("detect_moves = false").unwrap().detect_copies);
    }

    #[test]
    fn detect_moves_defaults_on_and_can_be_turned_off() {
        assert!(from_toml("").unwrap().detect_moves);
        assert!(!from_toml("detect_moves = false").unwrap().detect_moves);
    }

    #[test]
    fn comment_keys_parse_and_default_to_on() {
        let d = from_toml("").unwrap();
        assert!(d.show_comments);
        assert_eq!(d.comment_retention_days, 90);
        assert_eq!(d.comment_author, None); // falls back to $USER

        let c = from_toml(
            "show_comments = false\ncomment_retention_days = 7\ncomment_author = \"olli\"\n",
        )
        .unwrap();
        assert!(!c.show_comments);
        assert_eq!(c.comment_retention_days, 7);
        assert_eq!(c.comment_author.as_deref(), Some("olli"));
    }

    #[test]
    fn unknown_key_is_rejected() {
        assert!(from_toml("treewidth = 10").is_err());
    }

    #[test]
    fn auto_diff_keys_parse_and_default_to_unset() {
        // Unset means auto-detect the base and use the adaptive starting view.
        let d = from_toml("").unwrap();
        assert_eq!(d.base_branch, None);
        assert_eq!(d.diff_source, None);

        let c = from_toml("base_branch = \"develop\"\ndiff_source = \"vs-base\"").unwrap();
        assert_eq!(c.base_branch.as_deref(), Some("develop"));
        assert_eq!(c.diff_source, Some(DiffSource::VsBase));

        // The multi-word views are spelled in kebab-case, matching their flags.
        assert_eq!(
            from_toml("diff_source = \"all\"").unwrap().diff_source,
            Some(DiffSource::All)
        );
        assert_eq!(
            from_toml("diff_source = \"all-uncommitted\"")
                .unwrap()
                .diff_source,
            Some(DiffSource::AllUncommitted)
        );
        assert!(from_toml("diff_source = \"nonsense\"").is_err());
        // The pre-1.1 spellings are gone rather than quietly remapped: "all" now
        // means a wider view than it used to, so a stale config that still parsed
        // would show a diff its author never chose.
        assert!(from_toml("diff_source = \"committed\"").is_err());
        assert!(from_toml("diff_source = \"uncommitted\"").is_err());
    }

    #[test]
    fn review_sync_github_defaults_off_and_parses() {
        assert!(!from_toml("").unwrap().review_sync_github);
        assert!(
            from_toml("review_sync_github = true")
                .unwrap()
                .review_sync_github
        );
    }

    #[test]
    fn diff_theme_parses_and_defaults_to_github_dark() {
        assert_eq!(from_toml("").unwrap().diff_theme, DiffTheme::GitHubDark);
        assert_eq!(
            from_toml("diff_theme = \"delta\"").unwrap().diff_theme,
            DiffTheme::GitHubDark
        );
        assert_eq!(
            from_toml("diff_theme = \"github-light\"")
                .unwrap()
                .diff_theme,
            DiffTheme::GitHubLight
        );
        assert!(from_toml("diff_theme = \"solarized\"").is_err());
    }
}
