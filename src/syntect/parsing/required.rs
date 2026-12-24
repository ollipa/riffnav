//! What a line has to contain for a pattern to match anywhere in it.
//!
//! Most patterns of a TypeScript line are a name with something after it: `name =>`,
//! `name.prototype`, `name = function`. A line without `=>` can't match the first, but
//! the engine only finds that out after trying every name on it, and has to be compiled
//! first, which takes longer still.

use aho_corasick::AhoCorasick;
use fancy_regex::internal::{FLAG_ONIGURUMA_MODE, FLAG_UNICODE};
use fancy_regex::{Expr, LookAround};
use memchr::memmem::Finder;
use regex_syntax::hir::{Class, HirKind};

/// More ways than this to meet a need aren't worth looking for.
const MAX_WAYS: usize = 64;

/// One of these has to be in the text.
type Need = Vec<String>;

/// The needs of a pattern, all of which a text has to meet.
#[derive(Debug, Default)]
pub struct Required {
    findings: Vec<Finding>,
    /// The characters in all ways of meeting every need.
    chars: Chars,
    /// Whether every match has something in it.
    pub never_empty: bool,
    /// Whether it's a plain regular expression, which fancy-regex leaves to
    /// regex-automata.
    pub regular: bool,
}

/// The ASCII characters of a text, a bit for each.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Chars(u128);

impl Chars {
    pub fn of(text: &str) -> Self {
        let ascii = text.bytes().filter(u8::is_ascii);
        Self(ascii.fold(0, |chars, c| chars | 1 << c))
    }
}

#[derive(Debug)]
enum Finding {
    One(Finder<'static>),
    Any(AhoCorasick),
}

impl Required {
    pub fn of(pattern: &str) -> Self {
        // As `RegexBuilder` parses it with `oniguruma_mode`.
        let flags = FLAG_UNICODE | FLAG_ONIGURUMA_MODE;
        let Ok(tree) = Expr::parse_tree_with_flags(pattern, flags) else {
            return Self::default();
        };
        let mut needs = needs(&tree.expr);
        needs.sort_by_key(|need| std::cmp::Reverse(worth(need)));
        needs.dedup();
        let chars = needs.iter().fold(0, |chars, need| {
            let every = need.iter().map(|way| Chars::of(way).0);
            chars | every.reduce(|a, b| a & b).unwrap_or(0)
        });
        let findings = needs
            .iter()
            .filter_map(|need| match need.as_slice() {
                [only] => Some(Finding::One(Finder::new(only).into_owned())),
                ways => AhoCorasick::new(ways).ok().map(Finding::Any),
            })
            .collect();
        // `\K` moves the start of a match, so it can leave one empty.
        let moved = |expr: &Expr| matches!(expr, Expr::KeepOut);
        Self {
            findings,
            chars: Chars(chars),
            regular: !tree.expr.has_descendant_or_self(irregular),
            never_empty: takes_text(&tree.expr) && !tree.expr.has_descendant_or_self(moved),
        }
    }

    /// Whether anything is known to be needed.
    pub fn anything(&self) -> bool {
        !self.findings.is_empty()
    }

    /// Whether the pattern could match in a text with these characters. Rules out less
    /// than [`met_by`](Self::met_by), in next to no time.
    pub fn spelled_by(&self, text: Chars) -> bool {
        self.chars.0 & !text.0 == 0
    }

    /// Whether the pattern could match in `text`. If not, it can't.
    pub fn met_by(&self, text: &[u8]) -> bool {
        self.findings.iter().all(|finding| match finding {
            Finding::One(finder) => finder.find(text).is_some(),
            Finding::Any(ways) => ways.is_match(text),
        })
    }
}

/// How much a need rules out: the longer its shortest way and the fewer of them, the more.
fn worth(need: &Need) -> (usize, std::cmp::Reverse<usize>) {
    let shortest = need.iter().map(String::len).min().unwrap_or(0);
    (shortest, std::cmp::Reverse(need.len()))
}

/// What every match of `expr` has in it, or after it for a lookahead. Anything not
/// understood needs nothing, which is always safe to say.
fn needs(expr: &Expr) -> Vec<Need> {
    match expr {
        Expr::Literal { val, casei: false } if !val.is_empty() => vec![vec![val.clone()]],
        Expr::Delegate {
            inner,
            casei: false,
        } => few_chars(inner).into_iter().collect(),
        Expr::Concat(parts) => {
            let mut all = Vec::new();
            let mut run = String::new();
            for part in parts {
                if let Expr::Literal { val, casei: false } = part {
                    run.push_str(val);
                    continue;
                }
                if !run.is_empty() {
                    all.push(vec![std::mem::take(&mut run)]);
                }
                all.extend(needs(part));
            }
            if !run.is_empty() {
                all.push(vec![run]);
            }
            all
        }
        Expr::Alt(branches) => {
            let mut either = Need::new();
            for branch in branches {
                match needs(branch).into_iter().max_by_key(worth) {
                    Some(need) => either.extend(need),
                    None => return Vec::new(),
                }
            }
            either.sort();
            either.dedup();
            match either.len() {
                1..=MAX_WAYS => vec![either],
                _ => Vec::new(),
            }
        }
        Expr::Group(child) => needs(child),
        Expr::AtomicGroup(child)
        | Expr::LookAround(child, LookAround::LookAhead)
        | Expr::Repeat { child, lo: 1.., .. } => needs(child),
        _ => Vec::new(),
    }
}

/// Whether `expr` itself is beyond regex-automata, as far as is known.
fn irregular(expr: &Expr) -> bool {
    !matches!(
        expr,
        Expr::Empty
            | Expr::Any { .. }
            | Expr::Assertion(_)
            | Expr::Literal { .. }
            | Expr::Delegate { .. }
            | Expr::Concat(_)
            | Expr::Alt(_)
            | Expr::Group(_)
            | Expr::Repeat { .. }
    )
}

/// Whether every match of `expr` is at least a character long, as far as is known.
fn takes_text(expr: &Expr) -> bool {
    match expr {
        Expr::Literal { val, .. } => !val.is_empty(),
        Expr::Any { .. } => true,
        // A class, or else something like `\b`.
        Expr::Delegate { inner, .. } => regex_syntax::Parser::new()
            .parse(inner)
            .is_ok_and(|hir| hir.properties().minimum_len().is_some_and(|len| len > 0)),
        Expr::Concat(parts) => parts.iter().any(takes_text),
        Expr::Alt(branches) => branches.iter().all(takes_text),
        Expr::Group(child) => takes_text(child),
        Expr::AtomicGroup(child) | Expr::Repeat { child, lo: 1.., .. } => takes_text(child),
        _ => false,
    }
}

/// The characters of a class such as `[(<*]`, if they're few.
fn few_chars(class: &str) -> Option<Need> {
    let hir = regex_syntax::Parser::new().parse(class).ok()?;
    let HirKind::Class(Class::Unicode(class)) = hir.kind() else {
        return None;
    };
    let mut chars = Need::new();
    for range in class.ranges() {
        if range.len() + chars.len() > 8 {
            return None;
        }
        chars.extend((range.start()..=range.end()).map(String::from));
    }
    (!chars.is_empty()).then_some(chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn met(pattern: &str, text: &str) -> bool {
        let required = Required::of(pattern);
        let met = required.met_by(text.as_bytes());
        assert!(!met || required.spelled_by(Chars::of(text)));
        met
    }

    #[test]
    fn what_follows_a_name_is_needed() {
        let arrow = r"([_$\p{L}][_$\p{L}\p{N}]*)\s*(?==>)";
        assert!(met(arrow, "name => 1"));
        assert!(!met(arrow, "name = 1 > 2"));
        assert!(met("a(?:b|cd)+", "acd"));
        assert!(!met("a(?:b|cd)+", "ac"));
        assert!(!met("x[(<]", "x {"));
    }

    #[test]
    fn what_may_be_missing_is_not_needed() {
        for pattern in [
            "a?", "a*", "(?!a)", "(?<=a)", "(?<!a)", "a|", "(?i)a", "a{0,2}",
        ] {
            assert!(met(pattern, ""), "{pattern}");
        }
        assert!(met("(?:a|b)c", "bc"));
    }

    #[test]
    fn only_a_pattern_that_takes_text_is_never_empty() {
        let never_empty = |pattern| Required::of(pattern).never_empty;
        for pattern in ["a", r"\w+", "(a|b)", "a?b", "[^a]", "é(?=c)"] {
            assert!(never_empty(pattern), "{pattern}");
        }
        for pattern in ["", "a?", r"\w*", "(a|)", "(?=a)", r"\b", "^", "$", r"a\K"] {
            assert!(!never_empty(pattern), "{pattern}");
        }
    }
}
