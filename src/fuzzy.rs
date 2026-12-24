//! Fuzzy matching of file paths, for the file finder.
//!
//! A path matches when it has the query's letters in order. The score says how
//! likely it's the one meant: letters that follow each other or start a word count for
//! more, as does ending in the file's name, and skipped letters count against it.
//!
//! What should win, in this order: letters in a row over the same ones scattered, the
//! start of a word over the middle of one, and the file's name over its folders.

const MATCH: i32 = 16;
/// For following the previous match directly. It has to be more than skipping to the
/// start of the file's name can gain (`NAME_START - GAP + IN_NAME`), or `api` finds
/// `app/index.ts` before `api/users.ts`.
const CONSECUTIVE: i32 = 14;
const NAME_START: i32 = 12;
const WORD_START: i32 = 8;
/// Once, for a match that ends in the file's name. Less than [`WORD_START`], or
/// `search` finds `research.rs` before `search/mod.rs`.
const IN_NAME: i32 = 4;
/// For the first letter skipped between two matches, and for each one after it.
const GAP: i32 = 3;
const GAP_MORE: i32 = 1;

/// What's typed in the finder, ready to score paths against.
pub struct Query {
    letters: Vec<char>,
    /// Whether case counts, which it does once the query has a capital.
    exact: bool,
}

impl Query {
    /// Spaces in `text` are left out.
    pub fn new(text: &str) -> Self {
        let exact = text.chars().any(char::is_uppercase);
        let letters = text.chars().filter(|c| !c.is_whitespace());
        Self {
            letters: letters.map(|c| fold(c, exact)).collect(),
            exact,
        }
    }

    /// How well `path` matches, higher being better, or `None` if it doesn't.
    pub fn score(&self, path: &str) -> Option<i32> {
        // Most paths don't match, so find that out before anything is allocated.
        let mut rest = path.chars();
        let fits = |&wanted: &char| rest.any(|c| fold(c, self.exact) == wanted);
        if !self.letters.iter().all(fits) {
            return None;
        }

        let path: Vec<char> = path.chars().collect();
        let name = path.iter().rposition(|&c| c == '/').map_or(0, |at| at + 1);
        let dot = path.iter().rposition(|&c| c == '.');
        let extension = dot.filter(|&at| at > name).map(|at| at + 1);
        let places: Vec<(char, i32)> = (0..path.len())
            .map(|at| {
                (
                    fold(path[at], self.exact),
                    worth(&path, name, extension, at),
                )
            })
            .collect();

        let Some((&first, others)) = self.letters.split_first() else {
            return Some(0);
        };
        // The best score of the query so far with its last letter matched at each place.
        let start = |&(c, worth): &(char, i32)| if c == first { worth } else { NEVER };
        let mut ends: Vec<i32> = places.iter().map(start).collect();
        for &wanted in others {
            // The best of those ending before the previous place, less the gap to here.
            let mut across = NEVER;
            let mut previous = NEVER;
            for (end, &(c, worth)) in ends.iter_mut().zip(&places) {
                let before = across.max(previous + CONSECUTIVE);
                across = (across - GAP_MORE).max(previous - GAP);
                previous = *end;
                *end = if c == wanted { before + worth } else { NEVER };
            }
        }
        let ends = ends.into_iter().enumerate();
        ends.map(|(at, score)| if at >= name { score + IN_NAME } else { score })
            .max()
    }
}

/// Stands for no match. Far below any score, and far enough from the lowest number
/// for the points of a long path to be added and taken away.
const NEVER: i32 = i32::MIN / 2;

fn fold(c: char, exact: bool) -> char {
    match exact {
        true => c,
        false if c.is_ascii() => c.to_ascii_lowercase(),
        false => c.to_lowercase().next().unwrap_or(c),
    }
}

/// What matching the letter at `at` is worth by where it is. The extension isn't a word:
/// `json` is more likely to mean the folder than every `.json` file.
fn worth(path: &[char], name: usize, extension: Option<usize>, at: usize) -> i32 {
    let c = path[at];
    let starts_word = at.checked_sub(1).is_none_or(|before| {
        let before = path[before];
        // In `HTMLParser`, the last capital in a row starts the next word.
        let ends_capitals = || path.get(at + 1).is_some_and(|next| next.is_lowercase());
        !before.is_alphanumeric()
            || (c.is_uppercase() && (!before.is_uppercase() || ends_capitals()))
    });
    MATCH
        + match starts_word {
            _ if at == name => NAME_START,
            true if Some(at) != extension => WORD_START,
            _ => 0,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(path: &str, query: &str) -> Option<i32> {
        Query::new(query).score(path)
    }

    /// `better` ranks above `worse` for `query`.
    fn prefers(query: &str, better: &str, worse: &str) {
        let (a, b) = (score(better, query), score(worse, query));
        assert!(b.is_some(), "{query} should match {worse}");
        assert!(a > b, "{query}: {better} {a:?}, {worse} {b:?}");
    }

    #[test]
    fn a_path_needs_every_letter_in_order() {
        assert!(score("src/app/files.rs", "saf").is_some());
        assert!(score("src/app/files.rs", "fas").is_none());
        assert!(score("a.rs", "aa").is_none());
        assert_eq!(score("a.rs", ""), Some(0));
        assert!(score("", "a").is_none());
    }

    #[test]
    fn only_a_capital_in_the_query_makes_case_count() {
        assert!(score("README.md", "readme").is_some());
        assert!(score("README.md", "README").is_some());
        assert!(score("readme.md", "README").is_none());
        assert!(score("docs/Älä.md", "älä").is_some());
    }

    #[test]
    fn spaces_only_part_the_query() {
        assert_eq!(
            score("src/app/files.rs", "app files"),
            score("src/app/files.rs", "appfiles")
        );
    }

    #[test]
    fn the_likelier_file_scores_higher() {
        prefers("search", "src/app/search.rs", "src/search/mod.rs");
        prefers("search", "src/search/mod.rs", "src/research.rs");
        prefers("git", "src/git/mod.rs", "src/digit.rs");
        prefers("api", "src/api/users.ts", "src/app/index.ts");
        prefers("lib", "src/lib/users.ts", "src/list/button.ts");
        prefers("db", "src/db/users.ts", "src/dir/button.ts");
        prefers("file", "src/users/userprofile.ts", "profile/index.ts");
        prefers("json", "src/json/mod.rs", "package.json");
        prefers("client", "src/OAuth2Client.ts", "src/client/index.ts");
        prefers("parser", "src/HTMLParser.ts", "src/parser/a.ts");
        prefers("app", "src/app.rs", "src/app/keys.rs");
        prefers("files", "src/app/files.rs", "src/forge/profiles.rs");
        prefers("button", "src/Button.tsx", "test/speak-button.test.tsx");
        prefers("dv", "src/DiffView.tsx", "src/advice.tsx");
        prefers("jc", "src/json/comments.rs", "src/project.rs");
        prefers("cmt", "src/comment.rs", "src/account/format.rs");
    }

    /// The first place a letter fits isn't always the one meant.
    #[test]
    fn the_best_way_to_match_is_the_one_that_counts() {
        prefers("mod", "src/my_old/mod.rs", "src/my_old/m_o_d.rs");
    }
}
