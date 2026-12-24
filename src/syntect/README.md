# syntect, vendored

The parser and highlighter of [syntect](https://github.com/trishume/syntect), at commit
`8e5b9a72db01a99037efde3e8852e217947d929d` (2026-12-04). It's here because that version is
several times faster than 5.3.0, the latest release, and crates.io takes no dependency on
an unreleased one. Once a release has the same speed, it can take this copy's place.

## What's different

The commit that added this folder has syntect's files unchanged, so
`git log -p -- src/syntect` shows everything done to them since. The main ones:

- What riffnav doesn't use is gone: reading syntaxes and themes from YAML and plist, HTML,
  metadata, building syntax sets, Oniguruma, and syntect's tests, which need its test data.
- `SearchCache` in `parsing/parser.rs` is keyed by the pointer as a `usize`, so that a
  `ParseState` can go from one thread to another.
- `conjuncts` in `highlighting/selector.rs` isn't read, as the themes don't have it.
- Regexes are searched and compiled less, in `parsing/regex.rs`. `parsing/required.rs` works
  out what a line needs for a pattern to match, so that most are never tried on it.
  `parsing/ascii.rs` makes patterns smaller for lines that are all ASCII. Debug builds check
  every pattern this turns away against the full regex, so running one over real files is a
  good test of a change here.
- `ParseState::continues_as` says whether two parsers would go on alike, so that the lines
  both sides of a diff share are parsed once.

`parse_line` can correct earlier lines (`ParseLineOutput::replayed`). riffnav ignores that:
only syntaxes that use `branch` need it, and none of the ones here do.

## Bringing over a fix

Take the change from syntect's repository, as a patch with the paths changed to
`src/syntect/`, and drop what touches removed code. Then compare `riffnav json files` from
before and after on real files of many languages.

## The syntaxes and themes

`assets/` is made from the [two-face](https://codeberg.org/CosmicHarper/two-face) crate,
0.5.3+bat-0.27.0, whose files are in syntect 5.3.0's format. For a newer version, unpack
that crate and run:

```sh
env TWO_FACE=/path/to/two-face cargo test --bin riffnav syntect::legacy::convert -- --ignored
```

## Licenses

syntect is under the MIT license in `LICENSE`. `assets/licenses.md` has the licenses of the
syntaxes and themes.
