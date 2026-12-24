//! What each stretch of code is, for a program that draws riffnav's diffs in
//! colors of its own.

use std::sync::OnceLock;

use two_face::re_exports::syntect::easy::ScopeRangeIterator;
use two_face::re_exports::syntect::parsing::{Scope, ScopeStack, ScopeStackOp};

/// A stretch of a line's text of one class, as byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassRun {
    pub start: usize,
    pub end: usize,
    pub class: &'static str,
}

/// Which class a scope is, the first match winning, so a narrower scope comes
/// before the one it's part of. An empty class is plain text. The names are part of
/// the JSON format (see `docs/json.md`).
const CLASSES: &[(&str, &str)] = &[
    ("comment", "comment"),
    ("punctuation.definition.comment", "comment"),
    ("punctuation.definition.string", "string"),
    ("punctuation.definition.tag", "tag"),
    ("punctuation.definition.heading", "heading"),
    ("punctuation", "punctuation"),
    ("string", "string"),
    ("constant.numeric", "number"),
    ("constant", "constant"),
    ("keyword.operator", "operator"),
    ("keyword", "keyword"),
    ("storage", "keyword"),
    ("entity.name.function", "function"),
    ("entity.name.macro", "function"),
    ("support.function", "function"),
    ("support.macro", "function"),
    ("variable.function", "function"),
    ("entity.name.tag", "tag"),
    ("entity.other.attribute-name", "attribute"),
    ("variable.annotation", "attribute"),
    ("entity.name.section", "heading"),
    ("markup.heading", "heading"),
    ("markup.underline.link", "link"),
    ("markup.raw", "string"),
    ("entity.name.constant", "constant"),
    ("entity.name.label", "constant"),
    ("entity.name", "type"),
    ("entity.other.inherited-class", "type"),
    ("support.type.property-name", "property"),
    ("support.constant", "constant"),
    ("support.type", "type"),
    ("support.class", "type"),
    ("variable.other.member", "property"),
    ("variable.other.property", "property"),
    ("variable.other.object.property", "property"),
    ("meta.object-literal.key", "property"),
    ("variable", "variable"),
    // Code embedded in a string or a page is code again.
    ("meta.embedded", ""),
    ("meta.interpolation", ""),
    ("source", ""),
];

/// Around a string, what says it's the key of an object and not a value.
const KEYS: [&str; 3] = [
    "meta.object-literal.key",
    "meta.mapping.key",
    "meta.structure.dictionary.key",
];

struct Table {
    classes: Vec<(Scope, &'static str)>,
    keys: [Scope; 3],
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    let scope = |name| Scope::new(name).expect("scope names here are valid");
    TABLE.get_or_init(|| Table {
        classes: CLASSES
            .iter()
            .map(|&(s, class)| (scope(s), class))
            .collect(),
        keys: KEYS.map(scope),
    })
}

/// The class of text with these scopes: the innermost with an opinion decides.
fn class_of(stack: &[Scope]) -> &'static str {
    let table = table();
    let class = stack.iter().rev().find_map(|scope| {
        let known = table.classes.iter();
        let mut matching = known.filter(|(prefix, _)| prefix.is_prefix_of(*scope));
        matching.next().map(|(_, class)| *class)
    });
    let is_key = |scope: &Scope| table.keys.iter().any(|key| key.is_prefix_of(*scope));
    match class {
        Some("string") if stack.iter().any(is_key) => "property",
        Some(class) => class,
        None => "",
    }
}

/// The classed stretches of `text`, in order and not touching one of the same
/// class. `ops` are the scope changes over `line`, which is `text` with a newline,
/// and `stack` is carried on to the end of it.
pub fn runs(
    stack: &mut ScopeStack,
    text: &str,
    line: &str,
    ops: &[(usize, ScopeStackOp)],
) -> Vec<ClassRun> {
    let mut out: Vec<ClassRun> = Vec::new();
    for (range, op) in ScopeRangeIterator::new(ops, line) {
        // The highlighter shrugs off an op it can't apply, too.
        let _ = stack.apply(op);
        let (start, end) = (range.start.min(text.len()), range.end.min(text.len()));
        if start == end {
            continue;
        }
        let class = class_of(stack.as_slice());
        if class.is_empty() || text[start..end].trim().is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.class == class && last.end == start => last.end = end,
            _ => out.push(ClassRun { start, end, class }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::render::line_classes;

    /// The classed pieces of the last line of `text`, a file named `path`.
    fn classes(path: &str, text: &str) -> Vec<(String, &'static str)> {
        let lines: Vec<&str> = text.lines().collect();
        let last = lines.len();
        let runs = line_classes(path, &lines, last - 1..last).remove(0);
        let piece = |r: &super::ClassRun| (lines[last - 1][r.start..r.end].to_string(), r.class);
        runs.iter().map(piece).collect()
    }

    fn has(found: &[(String, &str)], text: &str, class: &str) {
        let is = |(t, c): &&(String, &str)| t == text && *c == class;
        assert!(found.iter().any(|f| is(&f)), "{text} as {class}: {found:?}");
    }

    #[test]
    fn code_is_classed_by_what_it_is() {
        let found = classes("a.rs", "let total = sum(1.5, \"x\"); // note");
        has(&found, "let", "keyword");
        has(&found, "=", "operator");
        has(&found, "sum", "function");
        has(&found, "1.5", "number");
        has(&found, "\"x\"", "string");
        has(&found, "// note", "comment");
    }

    #[test]
    fn a_line_carries_on_from_those_above_it() {
        assert_eq!(
            classes("a.rs", "/* open\nlet x = 1;"),
            [("let x = 1;".to_string(), "comment")]
        );
    }

    #[test]
    fn markup_and_keys_have_classes_of_their_own() {
        let html = classes("a.html", "<a href=\"x\">text</a>");
        has(&html, "href", "attribute");
        assert!(html.iter().any(|(t, c)| t.contains('a') && *c == "tag"));
        assert!(html.iter().all(|(t, _)| t != "text"));
        has(
            &classes("a.json", "{\"key\": \"value\"}"),
            "\"key\"",
            "property",
        );
        has(
            &classes("a.json", "{\"key\": \"value\"}"),
            "\"value\"",
            "string",
        );
    }

    #[test]
    fn code_inside_a_string_is_not_the_string() {
        let found = classes("a.py", "x = f\"a {b} c\"");
        assert!(!found.iter().any(|(t, c)| t.contains('b') && *c == "string"));
    }
}
