//! Syntax highlighting of a file's diff rows.
//!
//! The two sides of a diff are different programs, so each gets its own parser
//! state: feeding removed and added lines through one parser would let a string
//! opened on a removed line swallow the added lines after it.
//!
//! The lines between hunks aren't in the diff, so a hunk starts afresh unless it
//! is handed a [`HunkStart`], which [`super::starts`] works out from the file
//! itself when it can get at it.

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use crate::syntect::highlighting::{
    self, FontStyle, HighlightIterator, HighlightState, Highlighter, Theme,
};
use crate::syntect::parsing::{ParseState, ScopeStack, ScopeStackOp, SyntaxReference, SyntaxSet};
use ratatui::style::{Color, Modifier, Style};

use super::classes::{self, ClassRun};
use super::tokens::{self, Tokens};
use crate::diff::{FileDiff, Row, RowKind};
use crate::syntect::Themes;
use crate::theme::DiffTheme;

/// Lines longer than this skip highlighting. A minified bundle is one enormous
/// line that would hold the render up for no useful color.
pub const MAX_LINE_BYTES: usize = 2_000;
/// Diffs bigger than this skip highlighting altogether, for the same reason: a
/// generated file or lockfile would otherwise take minutes to color. Word emphasis
/// still applies, and it's what matters most on a file that big.
pub const MAX_FILE_BYTES: usize = 500_000;

/// A stretch of a row's text in one style, up to byte offset `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub end: usize,
    pub style: Style,
}

struct Assets {
    syntaxes: SyntaxSet,
    themes: Themes,
}

/// Start decoding the bundled syntaxes, so it's done by the time they're wanted.
pub fn warm_up() {
    thread::spawn(assets);
}

/// The bundled syntaxes, decoded once: that takes real time.
fn assets() -> &'static Assets {
    static ASSETS: OnceLock<Assets> = OnceLock::new();
    ASSETS.get_or_init(|| Assets {
        syntaxes: crate::syntect::syntaxes(),
        themes: crate::syntect::themes(),
    })
}

/// What parsing a file's rows found, index-aligned with them.
#[derive(Debug)]
pub struct Syntax<R = Run> {
    /// Colored runs. Empty for a row with no syntax color: not code, too long,
    /// or a file too big or of no known language.
    pub runs: Vec<Vec<R>>,
    /// What the parser found in each changed row.
    pub tokens: Vec<Tokens>,
}

/// The parser as it stands partway through a file. It holds scopes rather than
/// styles, so a theme change can start from the same place.
#[derive(Debug, Clone)]
pub struct Seed {
    parser: ParseState,
    stack: ScopeStack,
}

/// How a file is parsed: its language, and where each hunk starts. `starts`
/// lines up with the file's hunks, and a hunk past the end of it starts afresh.
#[derive(Debug, Clone, Default)]
pub struct Parsing {
    /// `None` for a file that gets no color.
    pub language: Option<&'static SyntaxReference>,
    pub starts: Vec<HunkStart>,
}

impl Parsing {
    /// What the file's name and rows say, with every hunk starting afresh.
    pub fn of(file: &FileDiff, rows: &[Row]) -> Self {
        Self {
            language: language(file, rows),
            starts: Vec::new(),
        }
    }
}

/// Where one hunk's two sides start. `None` starts a side afresh.
#[derive(Debug, Clone, Default)]
pub struct HunkStart {
    pub old: Option<Seed>,
    pub new: Option<Seed>,
}

/// What to make of a parsed line: colors for the terminal, or classes for a
/// program that has its own.
trait Paint {
    /// Where one side has got to.
    type State: Clone + PartialEq;
    type Run;
    fn start(&self, stack: ScopeStack) -> Self::State;
    fn stack(state: &Self::State) -> &ScopeStack;
    /// The runs of `text`, given `line`, which is `text` with a newline, and the
    /// scope changes over it.
    fn line(&self, state: &mut Self::State, text: &str, line: &str, ops: &Ops) -> Vec<Self::Run>;
}

type Ops = [(usize, ScopeStackOp)];

struct Colors<'a>(Highlighter<'a>);

impl Paint for Colors<'_> {
    type State = HighlightState;
    type Run = Run;

    fn start(&self, stack: ScopeStack) -> HighlightState {
        HighlightState::new(&self.0, stack)
    }

    fn stack(state: &HighlightState) -> &ScopeStack {
        &state.path
    }

    fn line(&self, state: &mut HighlightState, text: &str, line: &str, ops: &Ops) -> Vec<Run> {
        let mut end = 0;
        HighlightIterator::new(state, ops, line, &self.0)
            .map(|(style, piece)| {
                end = (end + piece.len()).min(text.len());
                Run {
                    end,
                    style: to_style(style),
                }
            })
            .collect()
    }
}

struct Classes;

impl Paint for Classes {
    type State = ScopeStack;
    type Run = ClassRun;

    fn start(&self, stack: ScopeStack) -> ScopeStack {
        stack
    }

    fn stack(state: &ScopeStack) -> &ScopeStack {
        state
    }

    fn line(&self, state: &mut ScopeStack, text: &str, line: &str, ops: &Ops) -> Vec<ClassRun> {
        classes::runs(state, text, line, ops)
    }
}

/// One side of the diff's parser state.
#[derive(Clone)]
struct Side<S> {
    parser: ParseState,
    markdown: bool,
    state: S,
}

impl<S: Clone + PartialEq> Side<S> {
    fn new<P: Paint<State = S>>(paint: &P, syntax: &SyntaxReference, seed: Option<&Seed>) -> Self {
        let (parser, stack) = match seed {
            Some(seed) => (seed.parser.clone(), seed.stack.clone()),
            None => (ParseState::new(syntax), ScopeStack::new()),
        };
        Self {
            parser,
            markdown: is_markdown(syntax),
            state: paint.start(stack),
        }
    }

    /// Whether every line to come would be parsed alike on both sides.
    fn continues_as(&self, other: &Self) -> bool {
        self.state == other.state && self.parser.continues_as(&other.parser)
    }

    /// The runs of the next line, and its tokens if it's one that `changed`, as
    /// nothing asks for those of any other.
    fn line<P: Paint<State = S>>(
        &mut self,
        paint: &P,
        set: &SyntaxSet,
        text: &str,
        changed: bool,
    ) -> Option<(Vec<P::Run>, Tokens)> {
        // The newline-aware syntaxes need each line terminated to match correctly.
        let line = format!("{text}\n");
        let ops = parse_line(&mut self.parser, self.markdown, &line, set)?;
        let tokens = match changed {
            true => tokens::parsed(text, &line, P::stack(&self.state).clone(), &ops),
            false => Tokens::default(),
        };
        Some((paint.line(&mut self.state, text, &line, &ops), tokens))
    }
}

fn is_markdown(syntax: &SyntaxReference) -> bool {
    syntax.name == "Markdown"
}

/// The scope changes over `line`, which moves `parser` on past it.
fn parse_line(
    parser: &mut ParseState,
    markdown: bool,
    line: &str,
    set: &SyntaxSet,
) -> Option<Vec<(usize, ScopeStackOp)>> {
    let Some(cut) = prose_cut(line).filter(|_| markdown) else {
        return Some(parser.parse_line(line, set).ok()?.ops);
    };
    let mut ops = parser.parse_line(&line[..cut], set).ok()?.ops;
    let rest = parser.parse_line(&line[cut..], set).ok()?.ops;
    ops.extend(rest.into_iter().map(|(at, op)| (cut + at, op)));
    Some(ops)
}

/// Where to cut a line of Markdown with much `code` in it, to be parsed as two. At
/// the start of a line the syntax looks for a row of a table, and without a `|` to
/// find, it tries the code spans in every combination, which can take it 100 ms.
/// The cut is after the first span, where the rest can't be taken for a table.
/// `None` for any other line, and for one with a link or emphasis open there.
fn prose_cut(line: &str) -> Option<usize> {
    const MANY: usize = 8;
    if line.matches('`').count() < MANY {
        return None;
    }
    let mut parts = line.split('`');
    let (before, code) = (parts.next()?, parts.next()?);
    let plain = !before.contains(['#', '[', '<', '_', '~'])
        && !before.replace("**", "").contains('*')
        && before.matches("**").count() % 2 == 0;
    let cut = before.len() + code.len() + 2;
    // Every other part is outside the code.
    let table = line.split('`').step_by(2).any(|text| text.contains('|'));
    // Nor may the rest look like the start of a list, a quote or the like.
    let rest = line[cut..].trim_start().chars().next()?;
    let goes_on = rest.is_alphabetic() || ",.:;()'\"".contains(rest);
    (plain && !table && !code.is_empty() && goes_on).then_some(cut)
}

/// Parse `rows` as `parsing` says, each side of the diff on its own. Stops short
/// once `cancelled` is set.
pub fn highlight(
    rows: &[Row],
    theme: DiffTheme,
    parsing: &Parsing,
    cancelled: &AtomicBool,
) -> Syntax {
    let theme = Highlighter::new(syntax_theme(theme));
    parse(rows, &Colors(theme), parsing, cancelled)
}

/// [`highlight`], saying what each stretch of code is rather than how it looks.
pub fn classify(rows: &[Row], parsing: &Parsing) -> Syntax<ClassRun> {
    parse(rows, &Classes, parsing, &AtomicBool::new(false))
}

fn parse<P: Paint>(
    rows: &[Row],
    paint: &P,
    parsing: &Parsing,
    cancelled: &AtomicBool,
) -> Syntax<P::Run> {
    let mut out = Syntax {
        runs: rows.iter().map(|_| Vec::new()).collect(),
        tokens: vec![Tokens::default(); rows.len()],
    };
    let Some(syntax) = parsing.language else {
        return out;
    };
    let set = &assets().syntaxes;

    // The old side is only kept while it differs from the new one, which is mostly
    // no longer than a change lasts. `None` is for no difference.
    let mut old = None;
    let mut new = Side::new(paint, syntax, None);
    let mut hunks = parsing.starts.iter();
    for (at, row) in rows.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        if let RowKind::HunkHeader { .. } = row.kind {
            let start = hunks.next();
            let side = |seed: Option<&Seed>| Side::new(paint, syntax, seed);
            old = Some(side(start.and_then(|s| s.old.as_ref())));
            new = side(start.and_then(|s| s.new.as_ref()));
            continue;
        }
        if row.text.len() > MAX_LINE_BYTES {
            continue;
        }
        let parsed = match row.kind {
            RowKind::Removed => {
                let old = old.get_or_insert_with(|| new.clone());
                old.line(paint, set, &row.text, true)
            }
            RowKind::Added => {
                old.get_or_insert_with(|| new.clone());
                new.line(paint, set, &row.text, true)
            }
            // Context is on both sides, so both parsers have to see it, unless they
            // stand in the same place. The two agree unless the change above altered
            // how it parses, and then the post-image is the one that's true of the
            // code now.
            RowKind::Context => {
                old = old.filter(|old| !old.continues_as(&new));
                if let Some(old) = &mut old {
                    old.line(paint, set, &row.text, false);
                }
                new.line(paint, set, &row.text, false)
            }
            RowKind::HunkHeader { .. } | RowKind::NoNewline => None,
        };
        if let Some((runs, tokens)) = parsed {
            out.runs[at] = runs;
            out.tokens[at] = tokens;
        }
    }
    out
}

/// The syntax `file` is parsed with, as far as its name and rows say, or `None`
/// for a file that gets no color: too big, or of no known language.
pub fn language(file: &FileDiff, rows: &[Row]) -> Option<&'static SyntaxReference> {
    if file.raw.len() > MAX_FILE_BYTES {
        return None;
    }
    find_syntax(&assets().syntaxes, file.path(), rows)
}

/// The language of a file in full, for one the diff's rows don't place.
pub fn language_of(path: &str, first: Option<&str>) -> Option<&'static SyntaxReference> {
    let set = &assets().syntaxes;
    named(set, path)
        .or_else(|| set.find_syntax_by_first_line(first?))
        .filter(|syntax| syntax.name != "Plain Text")
}

/// Whether the old side's first line could name `file`'s language where its
/// name and rows don't: it isn't too big, its name means nothing, and the diff
/// doesn't show that line already.
pub fn wants_first_line(file: &FileDiff, rows: &[Row]) -> bool {
    file.raw.len() <= MAX_FILE_BYTES
        && named(&assets().syntaxes, file.path()).is_none()
        && !rows.iter().any(|row| row.old == Some(1))
        && language(file, rows).is_none()
}

/// [`language`], falling back on `first`, the old side's first line, where
/// [`wants_first_line`] says it could help.
pub fn language_with(
    file: &FileDiff,
    rows: &[Row],
    first: Option<&str>,
) -> Option<&'static SyntaxReference> {
    language(file, rows).or_else(|| {
        let first = first.filter(|_| wants_first_line(file, rows))?;
        assets()
            .syntaxes
            .find_syntax_by_first_line(first)
            .filter(|syntax| syntax.name != "Plain Text")
    })
}

/// Where a parser that colors nothing has got to in a file.
#[derive(Clone)]
struct Walk {
    seed: Seed,
    markdown: bool,
}

impl Walk {
    fn new(syntax: &SyntaxReference) -> Self {
        Self {
            seed: Seed {
                parser: ParseState::new(syntax),
                stack: ScopeStack::new(),
            },
            markdown: is_markdown(syntax),
        }
    }

    /// Whether every line to come would be parsed alike by both.
    fn continues_as(&self, other: &Self) -> bool {
        self.seed.stack == other.seed.stack && self.seed.parser.continues_as(&other.seed.parser)
    }

    /// Parse on through `lines`, stopping short once `cancelled` is set. Lines are
    /// treated as in [`highlight`], so a hunk continues from exactly where parsing
    /// the whole file would have got to.
    fn on(&mut self, lines: &[&str], cancelled: &AtomicBool) {
        let set = &assets().syntaxes;
        let Seed { parser, stack } = &mut self.seed;
        for text in lines {
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            if text.len() > MAX_LINE_BYTES {
                continue;
            }
            let Some(ops) = parse_line(parser, self.markdown, &format!("{text}\n"), set) else {
                continue;
            };
            for (_, op) in &ops {
                // The highlighter shrugs off an op it can't apply, too.
                let _ = stack.apply(op);
            }
        }
    }
}

/// The parser's state after `lines`, for handing to [`highlight`], or `None` if
/// there are none, which needs no state.
pub fn seed(syntax: &SyntaxReference, lines: &[&str]) -> Option<Seed> {
    let mut walk = Walk::new(syntax);
    walk.on(lines, &AtomicBool::new(false));
    (!lines.is_empty()).then_some(walk.seed)
}

/// The lines of a file down to the start of a hunk, from the end of the one above.
#[derive(Debug, Default)]
pub struct Stretch<'a> {
    /// The lines of the hunk above, on each side.
    pub old: Vec<&'a str>,
    pub new: Vec<&'a str>,
    /// The lines between the two hunks, which both sides have.
    pub both: Vec<&'a str>,
}

/// Where the hunk after each of `stretches` starts, for handing to [`highlight`].
/// Comes back short once `cancelled` is set.
///
/// The sides are only parsed apart for as long as a hunk leaves them different,
/// which is mostly no further than its end.
pub fn seeds(
    syntax: &SyntaxReference,
    stretches: &[Stretch],
    cancelled: &AtomicBool,
) -> Vec<HunkStart> {
    /// Lines to look for the sides to meet again in, before giving up on it.
    const MEETING: usize = 64;
    let mut new = Walk::new(syntax);
    // The old side, while it's any different.
    let mut old: Option<Walk> = None;
    let (mut old_lines, mut new_lines) = (0, 0);
    let mut out = Vec::with_capacity(stretches.len());
    for stretch in stretches {
        let alike = stretch.old.iter().zip(&stretch.new);
        let alike = match old {
            None => alike.take_while(|(old, new)| old == new).count(),
            Some(_) => 0,
        };
        new.on(&stretch.new[..alike], cancelled);
        if stretch.old.len().max(stretch.new.len()) > alike {
            let old = old.get_or_insert_with(|| new.clone());
            old.on(&stretch.old[alike..], cancelled);
            new.on(&stretch.new[alike..], cancelled);
        }

        let mut both = &stretch.both[..];
        for _ in 0..MEETING {
            old = old.filter(|old| !old.continues_as(&new));
            let (Some(old), Some((line, rest))) = (&mut old, both.split_first()) else {
                break;
            };
            old.on(&[line], cancelled);
            new.on(&[line], cancelled);
            both = rest;
        }
        match &mut old {
            // The sides don't depend on each other, so neither waits for the other.
            Some(old) if !both.is_empty() => thread::scope(|scope| {
                scope.spawn(|| old.on(both, cancelled));
                new.on(both, cancelled);
            }),
            _ => new.on(both, cancelled),
        }
        if cancelled.load(Ordering::Relaxed) {
            return out;
        }

        old_lines += stretch.old.len() + stretch.both.len();
        new_lines += stretch.new.len() + stretch.both.len();
        out.push(HunkStart {
            old: (old_lines > 0).then(|| old.as_ref().unwrap_or(&new).seed.clone()),
            new: (new_lines > 0).then(|| new.seed.clone()),
        });
    }
    out
}

fn syntax_theme(theme: DiffTheme) -> &'static Theme {
    let themes = &assets().themes;
    match theme {
        DiffTheme::GitHubLight => &themes.github,
        DiffTheme::GitHubDark => &themes.one_half_dark,
    }
}

/// The file's language from its name, then its extension, then a `#!` first
/// line: the new side's, as the file is now, then the old side's, which still
/// names it when a line went in above. `None` for anything else, including plain
/// text, which has nothing to color and isn't worth parsing.
fn find_syntax<'a>(set: &'a SyntaxSet, path: &str, rows: &[Row]) -> Option<&'a SyntaxReference> {
    let first_line = |side: fn(&Row) -> Option<u32>| {
        let row = rows.iter().find(|row| side(row) == Some(1))?;
        set.find_syntax_by_first_line(&row.text)
    };
    named(set, path)
        .or_else(|| first_line(|row| row.new))
        .or_else(|| first_line(|row| row.old))
        .filter(|syntax| syntax.name != "Plain Text")
}

/// The file's language from its name, then its extension, plain text included.
fn named<'a>(set: &'a SyntaxSet, path: &str) -> Option<&'a SyntaxReference> {
    let path = Path::new(path);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    set.find_syntax_by_extension(name)
        .or_else(|| set.find_syntax_by_extension(extension))
}

fn to_style(style: highlighting::Style) -> Style {
    let color = style.foreground;
    let mut out = Style::new().fg(Color::Rgb(color.r, color.g, color.b));
    for (flag, modifier) in [
        (FontStyle::BOLD, Modifier::BOLD),
        (FontStyle::ITALIC, Modifier::ITALIC),
        (FontStyle::UNDERLINE, Modifier::UNDERLINED),
    ] {
        if style.font_style.contains(flag) {
            out = out.add_modifier(modifier);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::rows;
    use crate::diff::testing::{header, one};

    fn file(path: &str, hunk: &str) -> FileDiff {
        one(&(header(path) + hunk))
    }

    /// The file's rows and their highlighting.
    fn highlighted(path: &str, hunk: &str) -> (Vec<Row>, Vec<Vec<Run>>) {
        let file = file(path, hunk);
        let rows = rows(&file);
        let parsing = Parsing::of(&file, &rows);
        let runs = highlight(
            &rows,
            DiffTheme::GitHubDark,
            &parsing,
            &AtomicBool::new(false),
        )
        .runs;
        (rows, runs)
    }

    fn colors(runs: &[Run]) -> usize {
        let mut seen: Vec<_> = runs.iter().map(|r| r.style.fg).collect();
        seen.dedup();
        seen.len()
    }

    #[test]
    fn runs_cover_the_text_without_the_newline() {
        let (rows, runs) = highlighted("a.rs", "@@ -1 +1 @@\n-fn a() {}\n+fn b() { 1 }\n");
        assert_eq!(runs[2].last().unwrap().end, rows[2].text.len());
        assert!(colors(&runs[2]) > 1, "code should be more than one color");
    }

    #[test]
    fn an_open_string_on_a_removed_line_leaves_the_added_side_alone() {
        let (_, runs) = highlighted("a.py", "@@ -1 +1 @@\n-x = \"\"\"open\n+def f(): pass\n");
        assert!(
            colors(&runs[2]) > 1,
            "the added line must not parse as a string"
        );
    }

    #[test]
    fn a_new_hunk_forgets_the_last_ones_state() {
        let (_, runs) = highlighted(
            "a.py",
            "@@ -0,0 +1 @@\n+x = \"\"\"open\n@@ -8,0 +9 @@\n+def f(): pass\n",
        );
        assert!(colors(&runs[3]) > 1);
    }

    #[test]
    fn a_shebang_names_the_language_of_a_file_with_no_extension() {
        let (_, runs) = highlighted("run", "@@ -0,0 +1,2 @@\n+#!/bin/sh\n+echo hi\n");
        assert!(!runs[2].is_empty());
    }

    fn language_of(path: &str, hunk: &str) -> Option<&'static str> {
        let file = file(path, hunk);
        language(&file, &rows(&file)).map(|syntax| syntax.name.as_str())
    }

    #[test]
    fn a_changed_shebang_names_the_file_as_it_is_now() {
        let hunk = "@@ -1,2 +1,2 @@\n-#!/bin/sh\n+#!/usr/bin/env ruby\n puts 1\n";
        assert_eq!(language_of("run", hunk), Some("Ruby"));
        // A new first line that names nothing leaves it to the old one.
        let hunk = "@@ -1,2 +1,2 @@\n-#!/usr/bin/env ruby\n+hello\n puts 1\n";
        assert_eq!(language_of("run", hunk), Some("Ruby"));
    }

    #[test]
    fn a_line_put_above_the_shebang_leaves_the_old_one_to_name_it() {
        let hunk = "@@ -1,2 +1,3 @@\n+# added\n #!/usr/bin/env python3\n x = 1\n";
        assert_eq!(language_of("run", hunk), Some("Python"));
    }

    #[test]
    fn plain_text_and_overlong_lines_get_no_runs() {
        let (_, runs) = highlighted("notes.txt", "@@ -1 +1 @@\n-a\n+b\n");
        assert!(runs.iter().all(Vec::is_empty));

        let long = "x".repeat(MAX_LINE_BYTES + 1);
        let (_, runs) = highlighted("a.rs", &format!("@@ -1 +1 @@\n-a\n+{long}\n"));
        assert!(runs[2].is_empty());
    }

    #[test]
    fn a_diff_past_the_size_limit_gets_no_runs() {
        let line = "+let x = 1;\n";
        let lines = MAX_FILE_BYTES / line.len() + 1;
        let hunk = format!("@@ -0,0 +1,{lines} @@\n{}", line.repeat(lines));
        let (_, runs) = highlighted("a.rs", &hunk);
        assert!(runs.iter().all(Vec::is_empty));
    }

    #[test]
    fn prose_with_much_code_is_parsed_in_two_and_colored_as_in_one() {
        let tail = "`b` and `c`, `d` or `e`.\n";
        for (line, cut) in [
            (format!("- The `a` is {tail}"), Some(9)),
            (format!("**Bold** `a`: {tail}"), Some(12)),
            (format!("# The `a` is {tail}"), None),
            (format!("*The `a` is* {tail}"), None),
            (format!("[The `a` is](x) {tail}"), None),
            (format!("The `a` + {tail}"), None),
            (format!("`a` | {tail}"), None),
            ("The `a` is `b`.\n".to_string(), None),
        ] {
            assert_eq!(prose_cut(&line), cut, "{line}");
            let set = &assets().syntaxes;
            let syntax = set.find_syntax_by_extension("md").unwrap();
            let state = || ParseState::new(syntax);
            let whole = parse_line(&mut state(), false, &line, set);
            let scopes = |ops: Option<Vec<(usize, ScopeStackOp)>>| {
                let mut stack = ScopeStack::new();
                classes::runs(&mut stack, line.trim_end(), &line, &ops.unwrap())
            };
            let parts = parse_line(&mut state(), true, &line, set);
            assert_eq!(scopes(parts), scopes(whole), "{line}");
        }
    }

    #[test]
    fn both_syntax_themes_are_bundled() {
        // `get` panics on a missing theme, so reaching the assert is the test.
        for theme in [DiffTheme::GitHubDark, DiffTheme::GitHubLight] {
            assert!(!syntax_theme(theme).scopes.is_empty());
        }
    }
}
