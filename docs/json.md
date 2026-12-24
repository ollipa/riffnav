# The JSON format

`riffnav json` writes a diff as JSON, for a program that draws it itself. It never
needs a terminal and never opens a window.

```sh
riffnav json [-C DIR] overview [VIEW] [--split] [--if-changed REV]
riffnav json [-C DIR] files    [VIEW] [--no-syntax] [--copies] [--rows A..B] [--max-rows N] [--max-bytes N] -- PATH...
riffnav json [-C DIR] lines    [VIEW] --from N --to N [--no-syntax] -- PATH
riffnav json [-C DIR] search   [VIEW] [--max N] -- TEXT
riffnav json [-C DIR] viewed   [VIEW] --set|--clear --hash HASH -- PATH
```

`VIEW` is `--view all|all-uncommitted|staged|unstaged|vs-base`, with an optional
`--base REF`, or `--commit REV`. Without one, it's the view a bare `riffnav diff`
picks, the user's config included. `overview` says which that was. Pass it on to the
other commands, or their pick can differ once the work tree has changed.

Everything is passed as arguments, never on stdin. Paths and search text go after
`--`, so they can start with a dash.

## Replies

Every reply is one JSON object on one line:

```json
{"schema": 1, "riffnav": "1.2.0", ...}
```

`schema` goes up only when a change would break a reader. New fields can appear at
any time, so ignore those you don't know. A field that would be `false`, `null` or
empty is often left out; those are marked *optional* below.

A failure exits with 1 and says why:

```json
{"schema": 1, "riffnav": "1.2.0", "error": {"code": "no_base", "message": "..."}}
```

| Code | Meaning |
|------|---------|
| `not_a_repo` | Not a directory in a git work tree |
| `no_base` | The view needs a base branch and none was found |
| `bad_revision` | `--commit` or `--base` names nothing |
| `no_such_file` | The path isn't in the view |
| `no_text` | `lines` of a file that's deleted, binary or a submodule |
| `changed` | The file isn't the one that was read. From `viewed`, `hash` is its hash now |
| `git_failed` | git failed; `message` is what it said |
| `store_failed` | The mark couldn't be saved |
| `bad_config` | The user's config file has a mistake in it |
| `bad_request` | Options that don't go together |

A command line riffnav doesn't understand exits with 2 and has no JSON. So does
`riffnav json` in a version from before the command existed.

A view with no changes is a reply with no files, not a failure.

## Conventions

- **Rows** are the lines of code in a file's diff, counted from 0. Hunk headers and
  "no newline" markers aren't rows. The numbering is the same in every command and
  with every option.
- **Offsets** into a line's `text` are in UTF-16 code units, as JavaScript counts.
  `[start, end]` doesn't include `end`. Spans are in order and don't overlap.
- **Text** is the line as it is, without the `+` or `-` and with tabs left alone.
  A line ending in CRLF loses the CR, and terminal escape sequences are taken out.
  Bytes that aren't UTF-8 become U+FFFD.
- **Paths** are from the top of the repository. Send them back exactly as they came:
  a byte that isn't UTF-8 is a private-use character, which riffnav turns back.
- **One path can have two entries** in `files`, when a file became a symlink or the
  other way round. One is deleted and the other added.
- **`hash`** is what viewed marks go by. It stays the same when only the context
  around the change differs.
- **`rev`** of a file changes with anything in its diff. If it's the same in two
  replies, so are the file's rows.

Nothing is written to the repository or its index.

## `overview`

```json
{"rev": "8fb7...", "repo": "/home/u/p", "branch": "feat", "base": "origin/main",
 "view": {"kind": "vs-base"},
 "views": [{"kind": "all", "available": true}],
 "commits": [{"id": "cd0d463f...", "subject": "Add x"}],
 "tabWidth": 4,
 "files": [
   {"path": "src/b.ts", "oldPath": "src/a.ts", "status": "renamed",
    "additions": 12, "deletions": 3, "binary": false, "submodule": false,
    "viewed": false, "comments": 2, "hash": "c8c5...", "rev": "3f7c...",
    "rows": 812, "width": 96,
    "hunks": [{"oldStart": 10, "oldLines": 3, "newStart": 10, "newLines": 4,
               "row": 0, "rows": 5}]}]}
```

- `rev` covers the whole reply: the files, their marks and comment counts, the
  branch and its commits. With `--if-changed REV`, a reply that would have that `rev`
  is just `{"same": true, "rev": ...}`. It takes as long to work out.
- `branch` is `null` on a detached HEAD, and `base` when no base was found.
- `view` is `{"kind": "commit", "commit": "<full id>"}` for a commit. A merge shows
  what the merge itself changed, so a clean one has no files.
- `views` says which views can be shown, not whether they have changes.
- `commits` are the branch's own, newest first and at most 200, or the latest 20 if
  it has none.
- `files` are in the order of riffnav's file tree: folders first, then by name.
- `status` is `added`, `modified`, `deleted`, `renamed`, `copied` or `unmerged`.
- `oldMode`, `newMode`: *optional*, git's file modes, if the mode changed or the file
  was added or deleted.
- `conflict`: *optional*, how a merge left the file, such as `deleted by them`.
- `syntaxSkipped`: *optional*, `file-too-big` if the file's diff is over 500 kB. It
  has no syntax classes, but all its text.
- `comments` counts replies too.
- `width` is the widest row in columns of a fixed-width font. Wide characters take
  two, and tabs go to the next multiple of `tabWidth`.
- `row` is the number of the hunk's first row.
- With `--split`, files and hunks also have `splitRows`: their height side by side,
  where a pair takes one row.

## `files`

```json
{"view": {"kind": "vs-base"}, "files": [
  {"path": "src/b.ts", "hash": "c8c5...", "rev": "3f7c...", "language": "TypeScript",
   "rows": 812, "next": 200,
   "hunks": [
     {"oldStart": 10, "oldLines": 3, "newStart": 10, "newLines": 4,
      "context": "function foo()", "row": 0, "lines": [
        {"kind": "removed", "old": 11, "text": "let a = 1",
         "syntax": [[0, 3, "keyword"], [6, 7, "operator"], [8, 9, "number"]],
         "changed": [[8, 9]], "pair": 1},
        {"kind": "added", "new": 11, "text": "let a = 2",
         "changed": [[8, 9]], "pair": 0},
        {"kind": "added", "new": 12, "text": "foo()",
         "moved": {"path": "src/c.ts", "side": "old", "line": 40}}]}]},
  {"path": "gone.ts", "gone": true}]}
```

A path that isn't in the view has `"gone": true` and doesn't fail the others.

**Reading in parts.** `--rows A..B` gives rows A up to but not including B of one
file. `--max-rows` and `--max-bytes` limit the whole reply; the bytes counted are
those of the lines, so leave some room for the rest. `rows` is always what the file
has in all. `next` (*optional*) is the row to ask for to go on, and is missing at the
end of the file. A file the limit left no room for has no hunks and `"next": 0`. A
reply has at least one row, however low the limit. A hunk cut in two has its own
ranges in both parts, and `row` is the number of the first line that's there.

**Lines.** All but `kind` and `text` are *optional*.

- `kind`: `context`, `added` or `removed`.
- `old`, `new`: the line's number on each side it's on.
- `syntax`: `[start, end, class]`. See below.
- `syntaxSkipped`: `line-too-long`, for a line over 2,000 bytes.
- `changed`: what changed within a line that was edited.
- `pair`: the row opposite this one, side by side. A line without one stands alone.
- `moved`: the diff took this line from there, or to there. With
  `"whitespaceOnly": true` it stayed where it was and was only re-indented.
- `copied`: the same code exists there too, whether or not the diff shows it. Only
  with `--copies`, which searches the repository and can take 2 seconds.
- `noNewline`: this is the last line of the file, with no newline after it.

**Colors.** Working out the syntax takes most of the time, so a program can draw
the file with `--no-syntax` first and ask again without it. For the same `rev`, both
have the same hunks, rows, numbers, text and pairs. Take both `syntax` and `changed`
from the second reply, as knowing the syntax can widen a changed span to a whole token.

The classes are `comment`, `string`, `number`, `constant`, `keyword`, `operator`,
`punctuation`, `function`, `type`, `variable`, `property`, `tag`, `attribute`,
`heading` and `link`. Text in no span is plain. Treat a class you don't know as plain
too, so that adding one breaks nothing.

## `lines`

Lines of the file as the view's new side has it, both ends included, for opening the
gap between two hunks.

```json
{"view": {"kind": "vs-base"}, "path": "src/b.ts", "rev": "3f7c...", "total": 340,
 "lines": [{"kind": "context", "old": 19, "new": 20, "text": "..."}]}
```

The lines are like those of `files`, without `changed`, `pair`, `moved` and `copied`.
A range past the end is cut short. If `rev` isn't the one you have, the file has
changed since.

## `search`

Finds text in the rows of every file, as `/` does: upper and lower case are the same
unless the text has a capital in it.

```json
{"view": {"kind": "vs-base"}, "total": 31, "files": [
  {"path": "src/b.ts", "rev": "3f7c...",
   "matches": [{"row": 4, "old": 11, "new": 12, "start": 8, "end": 13}]}]}
```

`total` counts every match, even if `--max` (1000 by default) left some out.

## `viewed`

Marks a file viewed, or not viewed with `--clear`, if its `hash` is still the one
given. It's the mark `v` makes, and an open riffnav window shows it right away.

```json
{"path": "src/b.ts", "hash": "c8c5...", "viewed": true}
```

Marks are kept per branch and go by the change, not by the view. A file marked in a
commit is also marked in the branch's views if its change there is the same one.
Marks made here aren't sent to GitHub, whatever `review_sync_github` says.
