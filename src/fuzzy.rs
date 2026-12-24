//! Fuzzy matching of file paths, for the file finder.
//!
//! A path matches when it has the query's letters in order. The score says how
//! likely it's the one meant: letters that start a word, follow each other or are in
//! the file's name count for more, and skipped ones between them count against it.

const MATCH: i32 = 16;
/// Per letter in the file's name rather than its folders.
const IN_NAME: i32 = 4;
const NAME_START: i32 = 12;
const WORD_START: i32 = 8;
/// For following the previous match directly. More than [`WORD_START`], so a run of
/// letters beats the same ones scattered over the starts of words.
const CONSECUTIVE: i32 = 10;
/// For the first letter skipped between two matches, and for each one after it.
const GAP: i32 = 3;
const GAP_MORE: i32 = 1;

/// How well `path` matches `query`, higher being better, or `None` if it doesn't.
/// Case only counts if the query has a capital, and spaces in it never do.
pub fn score(path: &str, query: &str) -> Option<i32> {
    let exact = query.chars().any(char::is_uppercase);
    let fold = |c: char| match exact {
        true => c,
        false => c.to_lowercase().next().unwrap_or(c),
    };
    let query: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(fold)
        .collect();
    let path: Vec<char> = path.chars().collect();
    let name = path.iter().rposition(|&c| c == '/').map_or(0, |at| at + 1);

    // The best score of the query so far with its last letter matched at each place.
    let mut ends: Option<Vec<Option<i32>>> = None;
    for wanted in query {
        let mut next = vec![None; path.len()];
        // The best of those ending before the previous letter, less the gap to here.
        let mut across: Option<i32> = None;
        for (at, &c) in path.iter().enumerate() {
            let before = match &ends {
                None => Some(0),
                Some(ends) => {
                    let skipped = at.checked_sub(2).and_then(|k| ends[k]).map(|s| s - GAP);
                    across = across.map(|s| s - GAP_MORE).max(skipped);
                    let next_to = at.checked_sub(1).and_then(|k| ends[k]);
                    across.max(next_to.map(|s| s + CONSECUTIVE))
                }
            };
            if fold(c) == wanted {
                next[at] = before.map(|s| s + worth(&path, name, at));
            }
        }
        // Most paths fall out here, early.
        next.iter().flatten().next()?;
        ends = Some(next);
    }
    match ends {
        None => Some(0),
        Some(ends) => ends.into_iter().flatten().max(),
    }
}

/// What matching the letter at `at` is worth by where it is.
fn worth(path: &[char], name: usize, at: usize) -> i32 {
    let starts_word = at.checked_sub(1).is_none_or(|before| {
        let (before, c) = (path[before], path[at]);
        !before.is_alphanumeric() || (before.is_lowercase() && c.is_uppercase())
    });
    let start = match at == name {
        true => NAME_START,
        false if starts_word => WORD_START,
        false => 0,
    };
    MATCH + start + if at >= name { IN_NAME } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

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
