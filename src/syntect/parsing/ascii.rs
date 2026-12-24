//! A smaller pattern that matches the same in text that is all ASCII.
//!
//! `\p{L}` has 140,000 letters, and an engine is built with all of them every place a
//! pattern has it. That's most of the time a language's first file takes, for letters
//! that nearly no line of code has.

/// The classes worth making smaller, and what they have in ASCII.
const CLASSES: [(&str, &str); 9] = [
    (r"\w", "[0-9A-Za-z_]"),
    (r"\d", "[0-9]"),
    (r"\s", r"[\t\n\x0B\x0C\r\x20]"),
    (r"\p{L}", "[A-Za-z]"),
    (r"\p{Lu}", "[A-Z]"),
    (r"\p{Ll}", "[a-z]"),
    (r"\p{N}", "[0-9]"),
    (r"\p{Nd}", "[0-9]"),
    (r"\p{Alphabetic}", "[A-Za-z]"),
];

/// `pattern` for text that is all ASCII, or `None` if it would be no smaller. The
/// classes in it can stand both on their own and within another.
pub fn ascii(pattern: &str) -> Option<String> {
    let mut out = String::with_capacity(pattern.len());
    let mut rest = pattern;
    let mut smaller = false;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match CLASSES.iter().find(|(class, _)| rest.starts_with(class)) {
            Some((class, chars)) => {
                out.push_str(chars);
                rest = &rest[class.len()..];
                smaller = true;
            }
            // Past what is escaped, which may be another backslash.
            None => {
                let escaped = rest.chars().nth(1).map_or(0, char::len_utf8);
                out.push_str(&rest[..1 + escaped]);
                rest = &rest[1 + escaped..];
            }
        }
    }
    out.push_str(rest);
    smaller.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_are_cut_down_to_ascii() {
        assert_eq!(
            ascii(r"[_$\p{L}][\w-]*\d").as_deref(),
            Some("[_$[A-Za-z]][[0-9A-Za-z_]-]*[0-9]")
        );
        assert_eq!(ascii(r"\bfn\b\(é"), None);
    }

    #[test]
    fn an_escaped_backslash_starts_no_class() {
        assert_eq!(ascii(r"\\w"), None);
        assert_eq!(ascii(r"\\\w").as_deref(), Some(r"\\[0-9A-Za-z_]"));
        assert_eq!(ascii(r"\é\"), None);
    }

    /// Each stands for the same characters as what it replaces.
    #[test]
    fn a_class_has_the_same_ascii_as_before() {
        for (class, chars) in CLASSES {
            let [whole, cut] = [class, chars].map(|re| fancy_regex::Regex::new(re).unwrap());
            for c in (0..128u8).map(|c| char::from(c).to_string()) {
                assert_eq!(
                    whole.is_match(&c).ok(),
                    cut.is_match(&c).ok(),
                    "{class} and {c:?}"
                );
            }
        }
    }
}
