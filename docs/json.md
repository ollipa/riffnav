# The JSON format

`riffnav json` writes a diff as JSON, for a program that draws it itself. It never
needs a terminal and never opens a window.

```sh
riffnav json [-C DIR] overview [VIEW] [--split] [--if-changed REV]
riffnav json [-C DIR] files    [VIEW] [--no-syntax] [--copies] [--rows A..B] [--max-rows N] [--max-bytes N] [--since-viewed] -- PATH...
riffnav json [-C DIR] lines    [VIEW] --from N --to N [--no-syntax] [--max-bytes N] [--since-viewed] -- PATH
riffnav json [-C DIR] search   [VIEW] [--max N] [--since-viewed] -- TEXT
riffnav json [-C DIR] viewed   [VIEW] --set|--clear --hash HASH -- PATH
riffnav json [-C DIR] comments [VIEW] [--if-changed REV]
riffnav json [-C DIR] comments --unsent
riffnav json [-C DIR] comment add   [VIEW] --side new|old --line N [--start-line N] [--rev REV] --body=TEXT -- PATH
riffnav json [-C DIR] comment reply --to ID --body=TEXT
riffnav json [-C DIR] comment edit  --id ID --body=TEXT
riffnav json [-C DIR] comment rm    --id ID [--replies N]
riffnav json [-C DIR] notify --terminal ID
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
| `no_comparison` | `lines --since-viewed` of a file with nothing to compare with |
| `no_text` | `lines` of a file that's deleted, binary or a submodule |
| `changed` | The file, or the thread to delete, isn't as it was read. From `viewed`, `hash` is the file's hash now |
| `bad_line` | The file has no such line to comment on |
| `no_such_comment` | No comment has that id |
| `not_yours` | `comment edit` of a comment by someone else |
| `not_checked` | `notify` couldn't look at the terminal or the comments, and typed nothing, so it's safe to try again. `message` says why |
| `not_sent` | `notify` failed while typing, and part of it may be there; `message` says why. The comments stay unsent |
| `git_failed` | git failed; `message` is what it said |
| `store_failed` | The mark or comment couldn't be saved |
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
  replies, so are the file's rows. With `--since-viewed`, go by `sinceViewed.rev`.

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
  branch and its commits. It also changes when a comment's text does. With `--if-changed REV`, a reply that would have that `rev`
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
- `sinceViewed`: *optional*, what changed in the file since it was last marked viewed.
  See [Since it was viewed](#since-it-was-viewed).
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
reply has at least one row, however low the limit. A hunk cut in two has the
ranges of the whole hunk in both parts, so equal ranges tell that they belong
together, and `row` is the number of the first line that's there.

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
A range past the end is cut short. `--max-bytes` limits the reply as in `files`, and
`next` (*optional*) is then the line to go on from as `--from`. If `rev` isn't the one you have, the file has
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

### Since it was viewed

A mark also keeps the file's text as it was, so that when the file changes, only what's
new has to be read. `overview` then has this for the file:

```json
"viewed": false,
"sinceViewed": {"at": 1765000000, "additions": 3, "deletions": 1, "rev": "a01b...",
                "rows": 14, "width": 80}
```

`at` is when it was marked, and `rows` and `width` are the comparison's own.
`additions` and `deletions` can both be 0: the change isn't the one marked, but nothing in
it is new, as when a rebase only moved its lines, or only line endings differ.

`files --since-viewed` gives the rows of that comparison, from the text then to the text
now:

- `path`, `hash` and `rev` are the file's own, so `viewed --set` and `comment add` take
  them as always. `sinceViewed` is there too, and its `rev` is what changes with these rows.
- `new` numbers are today's lines, so comments on the new side work. `old` numbers are
  lines of the earlier text, which no comment can be put on. The `row` of a comment thread
  is about the usual rows, not these.
- `moved` only looks at what's new.
- A file with no `sinceViewed` in the overview is `{"path": ..., "noComparison": true}`.

`lines --since-viewed` opens the gaps between those hunks. It differs from plain `lines`
in `kind` and `old`. `search --since-viewed` searches only those rows, and passes over files
with no comparison.

There's no comparison for a file that is still viewed or never was, was unmarked with
`--clear` or `v`, or was marked by riffnav 1.3.0 or older. Nor is there for one that's
binary, over 500 kB, a submodule, in conflict, renamed since it was marked, or renamed
without an edit when it was. In `--commit` there is none at all, as a commit doesn't change,
and `--since-viewed` is refused as `bad_request`.

- **Which mark counts.** The latest one made in a view that starts from the same version
  of the file, or else the latest one. A mark that goes on from where an earlier one
  ended, such as on the next commit, counts as having seen both.
- **Rebasing, or another base.** What the base branch changed in the file is left out.
  Where it changed the very lines the branch had changed, or added lines right beside
  them, the two can't be told apart, and its lines show as new. So they do if git no longer
  has the old base.
- **What's kept.** The text is in riffnav's state folder, readable only by the user. It's
  deleted when the file is unmarked, when a later mark takes its place, and with the marks
  after `review_retention_days`.

## `comments`

The branch's review comments, each at the line its code is on now.

```json
{"rev": "91ab...", "view": {"kind": "vs-base"}, "unsent": 1,
 "watch": "/home/u/.local/state/riffnav/comments",
 "threads": [
   {"path": "src/b.ts", "side": "new", "startLine": 12, "line": 18,
    "startRow": 4, "row": 10, "outdated": false,
    "comments": [
      {"id": "a3f1c2", "author": "olli", "mine": true, "created": 1765000000,
       "unsent": true, "body": "Why?"},
      {"id": "b7e0d9", "author": "claude", "mine": false, "created": 1765000100,
       "replyTo": "a3f1c2", "body": "Because."}]}]}
```

- A thread hangs under `line`, the last line it's about. `startLine` is only there if
  it's about several, all numbered on the same `side`.
- `row` and `startRow` are those lines' rows in the view, and are missing if the
  view's diff doesn't show them. A thread is listed even if its file isn't in the
  view; those come last.
- `outdated`: the code was rewritten or deleted since, and the thread is on what took
  its place, or the nearest line left. `stale` (*optional*): the file's change isn't
  the one the comment was written on, and the comment couldn't be followed. In a
  commit, comments don't follow their code at all.
- `comments` start with the one the others answer. `replyTo` can also name a reply.
- `mine`: the author has the user's name. An agent that doesn't sign its comments is
  taken for the user.
- `edited` (*optional*): when it was last edited after an agent was told of it.
- `unsent` of a comment (*optional*): no agent has been told about it yet, or about
  its latest text. `unsent` of the reply counts them for the whole branch.
- With `--if-changed REV`, a reply that would have that `rev` is just
  `{"same": true, "rev": ...}`.

`comments --unsent` gives only `unsent` and `watch`, and needs no diff.

**Noticing changes.** `watch` is a folder that changes when any repository's comments
do. Watch it with everything under it: files in it are replaced and deleted as
comments are saved. Use it only as a sign to ask again, as what's in the files can
change with any version. An edit to the code can move comments without a change there.

## `comment`

Writes as the user: with their name, and for an agent to be told about. Agents use
`riffnav comment` instead.

`add`, `reply` and `edit` answer with the comment as `comments` has it:

```json
{"comment": {"id": "a3f1c2", "author": "olli", "mine": true, "created": 1765000000,
             "unsent": true, "body": "Why?"}}
```

- `add` takes any line of the view's diff, and on the new side any line of the file.
  For several lines, `--start-line` is the first and `--line` the last. Pass the
  file's `rev` as `--rev`, so a file that has changed since it was read is refused
  rather than commented on in the wrong place.
- `edit` changes only the user's own comments. If an agent had been told about it, it's
  unsent again and gets `edited`. The same text again changes nothing.
- `rm` takes the replies beneath it along. `--replies` is how many there were when it
  was read; if there are more now, it's refused as `changed`.
- `rm` answers `{"removed": ["a3f1c2", "b7e0d9"], "wasSent": true}`. With `wasSent`, an
  agent may know about the comment, and isn't told that it's gone. It's also true for
  comments from before riffnav kept track.
- A `--body` can have several lines. Write it as `--body=TEXT` if it can start with a
  dash.

## `notify`

Tells the agent in a herdr terminal about the unsent comments, as `S` does in a window.
`ID` is what `hc get` takes. It tries once; trying again is up to the caller. Allow it
30 seconds, as `hc` waits for someone typing in that terminal.

| Reply | Meaning |
|-------|---------|
| `{"result": "sent", "ids": [...]}` | The agent has been told about these. With `unsaved`, a message, that couldn't be saved: they still count as unsent, and trying again tells the agent twice |
| `{"result": "waiting", "why": ...}` | Nothing was typed. `why` is `blocked` (the agent has a question open), `draft` (there's unsent text in its prompt) or `sending` (a window or another `notify` is at it) |
| `{"result": "nothing"}` | Nothing is unsent |
| `{"result": "gone"}` | No agent runs in that terminal |

A comment stops being unsent when an agent has been told about it, or answers it. The
list is shared with riffnav's windows and kept when they close.
