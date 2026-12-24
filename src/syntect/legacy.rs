//! Makes the files in `assets/` from those of the two-face crate, which are in the
//! format of syntect 5.3.0. `README.md` here says when and how.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;

use super::assets::Themes;
use super::dumps::{dump_binary, dump_uncompressed, from_binary, from_uncompressed_data};
use super::highlighting::Theme;
use super::parsing::regex::Regex;
use super::parsing::syntax_definition as def;
use super::parsing::{ClearAmount, LazyContexts, Scope, SyntaxReference, SyntaxSet};

#[derive(Deserialize)]
struct Set {
    syntaxes: Vec<Reference>,
    path_syntaxes: Vec<(String, usize)>,
}

#[derive(Deserialize)]
struct Reference {
    name: String,
    file_extensions: Vec<String>,
    scope: Scope,
    first_line_match: Option<String>,
    hidden: bool,
    variables: HashMap<String, String>,
    serialized_lazy_contexts: Vec<u8>,
}

#[derive(Deserialize)]
struct Lazy {
    context_ids: HashMap<String, def::ContextId>,
    contexts: Vec<Context>,
}

#[derive(Deserialize)]
struct Context {
    meta_scope: Vec<Scope>,
    meta_content_scope: Vec<Scope>,
    meta_include_prototype: bool,
    clear_scopes: Option<ClearAmount>,
    prototype: Option<def::ContextId>,
    uses_backrefs: bool,
    patterns: Vec<Pattern>,
}

#[derive(Deserialize)]
enum Pattern {
    Match(MatchPattern),
    Include(def::ContextReference),
}

#[derive(Deserialize)]
struct MatchPattern {
    has_captures: bool,
    regex: Regex,
    scope: Vec<Scope>,
    captures: Option<def::CaptureMapping>,
    operation: Operation,
    with_prototype: Option<def::ContextReference>,
}

#[derive(Deserialize)]
enum Operation {
    Push(Vec<def::ContextReference>),
    Set(Vec<def::ContextReference>),
    Pop,
    None,
}

fn syntax(old: Reference) -> SyntaxReference {
    let lazy: Lazy = from_binary(&old.serialized_lazy_contexts);
    let lazy = LazyContexts {
        context_ids: lazy.context_ids,
        contexts: lazy.contexts.into_iter().map(context).collect(),
    };
    SyntaxReference {
        name: old.name,
        file_extensions: old.file_extensions,
        scope: old.scope,
        first_line_match: old.first_line_match,
        hidden: old.hidden,
        variables: old.variables,
        version: 1,
        lazy_contexts: OnceLock::new(),
        serialized_lazy_contexts: dump_binary(&lazy),
    }
}

fn context(old: Context) -> def::Context {
    def::Context {
        meta_scope: old.meta_scope,
        meta_content_scope: old.meta_content_scope,
        meta_include_prototype: Some(old.meta_include_prototype),
        clear_scopes: old.clear_scopes,
        prototype: old.prototype,
        uses_backrefs: old.uses_backrefs,
        patterns: old.patterns.into_iter().map(pattern).collect(),
        merge_mode: def::ContextMergeMode::default(),
        embed_scope_replaces: false,
        runs: def::PatternRuns::default(),
    }
}

fn pattern(old: Pattern) -> def::Pattern {
    let old = match old {
        Pattern::Include(context) => return def::Pattern::Include(context),
        Pattern::Match(old) => old,
    };
    let operation = match old.operation {
        Operation::Push(ctx_refs) => def::MatchOperation::Push {
            ctx_refs,
            pop_count: 0,
        },
        Operation::Set(ctx_refs) => def::MatchOperation::Set {
            ctx_refs,
            pop_count: 1,
        },
        Operation::Pop => def::MatchOperation::Pop(1),
        Operation::None => def::MatchOperation::None,
    };
    def::Pattern::Match(def::MatchPattern::new(
        old.has_captures,
        old.regex.regex_str().to_string(),
        old.scope,
        old.captures,
        operation,
        old.with_prototype,
    ))
}

/// two-face's themes, each packed on its own.
#[derive(Deserialize)]
struct LazyThemes {
    themes: BTreeMap<String, LazyTheme>,
}

#[derive(Deserialize)]
struct LazyTheme {
    serialized: Vec<u8>,
}

#[derive(Deserialize)]
struct Acknowledgements {
    for_syntaxes: Vec<License>,
    for_themes: Vec<License>,
}

#[derive(Deserialize)]
struct License {
    #[allow(dead_code)]
    kind: LicenseKind,
    text: String,
    path: PathBuf,
}

/// The variants are only told apart by their order.
#[derive(Deserialize)]
#[allow(dead_code)]
enum LicenseKind {
    Sublime,
    Mit,
    Bsd2Clause,
    Bsd2ClauseFreeBsd,
    Unlicense,
    Bsd3Clause,
    Apache2,
    Wtfpl,
}

#[test]
#[ignore = "writes the files in assets/, from a two-face in TWO_FACE"]
fn convert() {
    let from = PathBuf::from(std::env::var_os("TWO_FACE").expect("TWO_FACE is set"));
    let read = |name: &str| std::fs::read(from.join("generated").join(name)).unwrap();
    let to = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/syntect/assets");

    let set: Set = from_uncompressed_data(&read("syntaxes-fancy-newlines.bin")).unwrap();
    let syntaxes = set.syntaxes.into_iter().map(syntax).collect();
    let set = SyntaxSet::from_parts(syntaxes, set.path_syntaxes);
    std::fs::write(to.join("syntaxes.bin"), dump_uncompressed(&set)).unwrap();

    let themes: LazyThemes = from_uncompressed_data(&read("themes.bin")).unwrap();
    let theme = |name: &str| from_binary::<Theme>(&themes.themes[name].serialized);
    let themes = Themes {
        github: theme("GitHub"),
        one_half_dark: theme("OneHalfDark"),
    };
    std::fs::write(to.join("themes.bin"), dump_binary(&themes)).unwrap();

    let licenses: Acknowledgements = from_binary(&read("acknowledgements_full.bin"));
    let mut text = "# Licenses of the syntaxes and themes\n\nAs the \
        [two-face](https://codeberg.org/CosmicHarper/two-face) crate lists them. It gets the \
        syntaxes and themes from [bat](https://github.com/sharkdp/bat).\n"
        .to_string();
    for license in licenses.for_syntaxes.iter().chain(&licenses.for_themes) {
        let (path, terms) = (license.path.display(), license.text.trim_end());
        write!(text, "\n## {path}\n\n````text\n{terms}\n````\n").unwrap();
    }
    std::fs::write(to.join("licenses.md"), text).unwrap();
}
