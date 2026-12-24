//! `riffnav json`, run as the programs that read it do.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::Value;

/// A repository, with a state and config directory of its own.
struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("riffnav-json-{}-{id}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo")).unwrap();
        let repo = Self(root);
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    fn dir(&self) -> PathBuf {
        self.0.join("repo")
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(self.dir())
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
    }

    fn output(&self, args: &[&str]) -> Output {
        self.output_in(self.dir(), args)
    }

    fn output_in(&self, dir: PathBuf, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_riffnav"))
            .args(["json", "-C"])
            .arg(dir)
            .args(args)
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.output(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The error's code, from a command that fails.
    fn error(&self, args: &[&str]) -> Value {
        let out = self.output(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reply["schema"], 1);
        reply["error"].clone()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn list(value: &Value) -> &Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("a list: {value}"))
}

fn paths(reply: &Value) -> Vec<&str> {
    let files = list(&reply["files"]).iter();
    files.map(|f| f["path"].as_str().unwrap()).collect()
}

/// Every line of a file in a `files` reply, checking the hunks number them.
fn lines(file: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for hunk in list(&file["hunks"]) {
        if !out.is_empty() {
            assert!(hunk["row"].as_u64().is_some());
        }
        out.extend(list(&hunk["lines"]).iter().cloned());
    }
    out
}

/// `count` numbered lines of Rust.
fn code(count: usize) -> String {
    let line = |n| format!("    let value_{n} = compute(\"{n}\"); // note {n}\n");
    (1..=count).map(line).collect()
}

/// A branch whose file has two hunks, one with a block comment opened above it.
fn two_hunks() -> Repo {
    let repo = Repo::new();
    let text = code(60);
    repo.write("src/a.rs", &text);
    repo.commit("base");
    let text = text
        .replace("compute(\"5\")", "compute(\"five\", 5 == 5)")
        .replace(
            "    let value_40 ",
            "    let one = 1;\n    let value_forty ",
        )
        .replace("    let value_41 = compute(\"41\"); // note 41\n", "");
    repo.write("src/a.rs", &text);
    repo
}

#[test]
fn an_overview_describes_the_files_without_their_lines() {
    let repo = two_hunks();
    repo.write("zoo.txt", "new\n");
    repo.write("b/c.txt", "한글\n");
    let reply = repo.json(&["overview"]);
    assert_eq!(reply["schema"], 1);
    assert_eq!(reply["riffnav"], env!("CARGO_PKG_VERSION"));
    assert_eq!(reply["branch"], "main");
    assert_eq!(reply["base"], Value::Null);
    assert_eq!(reply["view"]["kind"], "unstaged");
    assert_eq!(reply["commits"][0]["subject"], "base");
    let all = &reply["views"][0];
    assert_eq!(
        (&all["kind"], &all["available"]),
        (&"all".into(), &false.into())
    );

    // Folders first, as the tree has them, where git would go by name.
    assert_eq!(paths(&reply), ["b/c.txt", "src/a.rs", "zoo.txt"]);
    assert_eq!(reply["files"][0]["status"], "added");
    assert_eq!(reply["files"][0]["width"], 4);
    let file = &reply["files"][1];
    let content = repo.json(&["files", "--", "src/a.rs"]);
    let content = &content["files"][0];
    for same in ["rows", "rev", "hash"] {
        assert_eq!(file[same], content[same], "{same}");
    }
    assert_eq!(file["rows"], lines(content).len());
    for (told, shown) in list(&file["hunks"]).iter().zip(list(&content["hunks"])) {
        for same in ["row", "oldStart", "oldLines", "newStart", "newLines"] {
            assert_eq!(told[same], shown[same], "{same}");
        }
        assert_eq!(told["rows"], list(&shown["lines"]).len());
    }
}

#[test]
fn the_automatic_view_is_the_one_a_bare_diff_shows() {
    let repo = two_hunks();
    repo.git(&["checkout", "-qb", "feat"]);
    assert_eq!(repo.json(&["overview"])["view"]["kind"], "unstaged");
    repo.git(&["add", "-A"]);
    assert_eq!(repo.json(&["overview"])["view"]["kind"], "all-uncommitted");
    repo.commit("change");
    let reply = repo.json(&["overview"]);
    assert_eq!(reply["view"]["kind"], "vs-base");
    assert_eq!(reply["base"], "main");
    assert_eq!(list(&reply["commits"]).len(), 1, "only the branch's own");
    repo.write("new.txt", "x\n");
    repo.git(&["add", "-A"]);
    assert_eq!(repo.json(&["overview"])["view"]["kind"], "all");

    let id = repo.git(&["rev-parse", "HEAD"]);
    let reply = repo.json(&["overview", "--commit", "HEAD"]);
    assert_eq!(reply["view"]["kind"], "commit");
    assert_eq!(reply["view"]["commit"], id);
    assert_eq!(paths(&reply), ["src/a.rs"]);
}

/// Colors can be laid over lines that were drawn without them.
#[test]
fn syntax_only_adds_to_the_same_lines() {
    let repo = two_hunks();
    let plain = repo.json(&["files", "--no-syntax", "--", "src/a.rs"]);
    let full = repo.json(&["files", "--", "src/a.rs"]);
    assert_eq!(full["files"][0]["language"], "Rust");
    let strip = |mut reply: Value| {
        let mut classes = 0;
        for hunk in reply["files"][0]["hunks"].as_array_mut().unwrap() {
            for line in hunk["lines"].as_array_mut().unwrap() {
                let line = line.as_object_mut().unwrap();
                classes += usize::from(line.remove("syntax").is_some());
                line.remove("changed"); // The syntax can widen these to whole tokens.
            }
        }
        (reply, classes)
    };
    let (plain, none) = strip(plain);
    let (full, some) = strip(full);
    assert_eq!(none, 0);
    assert!(some > 5);
    assert_eq!(plain, full);
}

/// A file read in parts is the file read whole, whatever the parts.
#[test]
fn rows_are_numbered_the_same_however_they_are_cut() {
    let repo = two_hunks();
    repo.write("long.rs", &format!("/* open\n{}*/\n", code(90)));
    for path in ["src/a.rs", "long.rs"] {
        let whole = repo.json(&["files", "--", path]);
        let whole = &whole["files"][0];
        assert_eq!(whole["next"], Value::Null);
        let expected = lines(whole);
        for step in [9, 50] {
            let (mut at, mut got) = (0, Vec::new());
            loop {
                let range = format!("{at}..{}", at + step);
                let part = repo.json(&["files", "--rows", &range, "--", path]);
                let part = &part["files"][0];
                assert_eq!(part["rows"], expected.len());
                assert_eq!(part["hunks"][0]["row"], at);
                got.extend(lines(part));
                let Some(next) = part["next"].as_u64() else {
                    break;
                };
                at = next as usize;
                assert_eq!(at, got.len());
            }
            assert_eq!(got, expected, "{path} in steps of {step}");
        }
    }
}

#[test]
fn a_reply_stops_at_its_limits_and_says_where() {
    let repo = two_hunks();
    repo.write("b.txt", &"line\n".repeat(30));
    let ask = |limit: &[&str]| {
        let args = [&["files"], limit, &["--", "src/a.rs", "b.txt", "gone.txt"]].concat();
        repo.json(&args)
    };
    let all = ask(&[]);
    let rows = all["files"][0]["rows"].as_u64().unwrap();
    assert_eq!(all["files"][2]["gone"], true);

    let some = ask(&["--max-rows", &(rows + 2).to_string()]);
    assert_eq!(some["files"][0]["next"], Value::Null);
    assert_eq!(some["files"][1]["next"], 2);

    let small = ask(&["--max-bytes", "1500"]);
    let next = small["files"][0]["next"].as_u64().unwrap();
    assert!(next > 0 && next < rows);
    assert_eq!(small["files"][1]["next"], 0);
    assert!(small.to_string().len() < 2500);
    // However low the limit, asking again gets further.
    assert_eq!(ask(&["--max-bytes", "1"])["files"][0]["next"], 1);
}

#[test]
fn edited_and_moved_lines_point_at_each_other() {
    let repo = Repo::new();
    let block = "fn alpha_value() {\n    first_call(1);\n    second_call(2);\n}\n";
    repo.write("from.rs", &format!("{block}// kept\n"));
    repo.write("to.rs", "// top\n");
    repo.write("edit.rs", "let 한 = \"😀\" + old_name;\n");
    repo.commit("base");
    repo.write("from.rs", "// kept\n");
    repo.write("to.rs", &format!("// top\n{block}"));
    repo.write("edit.rs", "let 한 = \"😀\" + new_name;");
    let reply = repo.json(&["files", "--", "from.rs", "to.rs", "edit.rs"]);

    let from = &lines(&reply["files"][0])[0];
    assert_eq!(from["kind"], "removed");
    assert_eq!(
        from["moved"],
        serde_json::json!({"path": "to.rs", "side": "new", "line": 2})
    );
    let to = &lines(&reply["files"][1])[1];
    assert_eq!(
        to["moved"],
        serde_json::json!({"path": "from.rs", "side": "old", "line": 1})
    );

    let edit = lines(&reply["files"][2]);
    assert_eq!((&edit[0]["pair"], &edit[1]["pair"]), (&1.into(), &0.into()));
    // The emoji is two units and the syllable one.
    assert_eq!(edit[0]["changed"], serde_json::json!([[15, 23]]));
    assert_eq!(edit[1]["noNewline"], true);
    assert_eq!(edit[0]["noNewline"], Value::Null);
}

#[test]
fn copied_code_says_where_its_source_is_when_asked() {
    let repo = Repo::new();
    let block = "pub fn describe_total(items: &[Item]) -> String {\n    \
                 let total: u64 = items.iter().map(|item| item.price).sum();\n    \
                 let average = total.checked_div(items.len() as u64);\n    \
                 match average {\n        \
                 Some(value) => format!(\"{total} at {value} each\"),\n        \
                 None => \"nothing to describe\".to_string(),\n    }\n}\n";
    repo.write("lib/source.rs", block);
    repo.write("paste.rs", "// top\n");
    repo.commit("base");
    repo.write("paste.rs", &format!("// top\n{block}"));
    let copied = |args: &[&str]| {
        let reply = repo.json(&[&["files"], args, &["--", "paste.rs"]].concat());
        lines(&reply["files"][0])[1]["copied"].clone()
    };
    assert_eq!(copied(&[]), Value::Null);
    let source = serde_json::json!({"path": "lib/source.rs", "side": "new", "line": 1});
    assert_eq!(copied(&["--copies"]), source);
}

#[test]
fn split_rows_count_pairs_once() {
    let repo = two_hunks();
    let file = repo.json(&["overview", "--split"])["files"][0].clone();
    let content = repo.json(&["files", "--", "src/a.rs"]);
    let lines = lines(&content["files"][0]);
    let pairs = lines.iter().filter(|l| l["pair"].is_u64()).count() / 2;
    assert!(pairs > 0);
    assert_eq!(file["splitRows"], lines.len() - pairs);
    let hunks = list(&file["hunks"]).iter();
    let sum: u64 = hunks.map(|h| h["splitRows"].as_u64().unwrap()).sum();
    assert_eq!(file["splitRows"], sum);
}

#[test]
fn lines_fill_the_gap_between_hunks() {
    let repo = two_hunks();
    let content = repo.json(&["files", "--", "src/a.rs"]);
    let hunks = list(&content["files"][0]["hunks"]);
    let end = |hunk: &Value, start: &str, len: &str| {
        hunk[start].as_u64().unwrap() + hunk[len].as_u64().unwrap()
    };
    let from = end(&hunks[0], "newStart", "newLines");
    let to = hunks[1]["newStart"].as_u64().unwrap() - 1;
    let ask = |from: u64, to: u64| {
        let (from, to) = (from.to_string(), to.to_string());
        repo.json(&["lines", "--from", &from, "--to", &to, "--", "src/a.rs"])
    };
    let gap = ask(from, to);
    assert_eq!(gap["total"], 60);
    assert_eq!(gap["rev"], content["files"][0]["rev"]);
    let gap = list(&gap["lines"]);
    assert_eq!(gap.len() as u64, to - from + 1);
    assert_eq!(gap[0]["new"], from);
    assert_eq!(gap[0]["old"], end(&hunks[0], "oldStart", "oldLines"));

    // Lines the diff has too come out as they are there, colors included.
    let shown = lines(&content["files"][0]);
    let shown: Vec<&Value> = shown.iter().filter(|l| l["new"].is_u64()).collect();
    let whole = ask(1, 60);
    for line in &shown {
        let at = line["new"].as_u64().unwrap() as usize - 1;
        for same in ["kind", "old", "new", "text", "syntax"] {
            assert_eq!(whole["lines"][at][same], line[same], "{same} of line {at}");
        }
    }
    // The same from wherever the reading starts.
    assert_eq!(ask(40, 42)["lines"][1], whole["lines"][40]);
    // After the last hunk, and past the end of the file.
    assert_eq!(ask(59, 500)["lines"][1]["old"], 60);
    assert_eq!(list(&ask(200, 300)["lines"]).len(), 0);

    // In parts of a few lines, or of one if none would fit, it adds up to the same.
    for (max, to) in [("1", 3), ("1500", 60)] {
        let (mut from, mut parts) = (Some(1), Vec::new());
        while let Some(at) = from {
            let (at, to) = (at.to_string(), to.to_string());
            let range = ["lines", "--from", &at, "--to", &to, "--max-bytes", max];
            let part = repo.json(&[&range[..], &["--", "src/a.rs"]].concat());
            assert!(list(&part["lines"]).len() < 60 && !list(&part["lines"]).is_empty());
            parts.extend(list(&part["lines"]).iter().cloned());
            from = part["next"].as_u64();
        }
        assert_eq!(parts, list(&whole["lines"])[..to]);
    }
    assert!(whole["next"].is_null());
}

#[test]
fn lines_come_from_the_version_the_view_shows() {
    let repo = Repo::new();
    repo.write("f", "one\ntwo\n");
    repo.commit("base");
    repo.git(&["checkout", "-qb", "feat"]);
    let first = |args: &[&str]| {
        let args = [&["lines", "--from", "1", "--to", "1"], args, &["--", "f"]].concat();
        repo.json(&args)["lines"][0]["text"].clone()
    };
    repo.write("f", "committed\ntwo\n");
    repo.commit("change");
    repo.write("f", "staged\ntwo\n");
    repo.git(&["add", "-A"]);
    repo.write("f", "unstaged\ntwo\n");
    assert_eq!(first(&["--view", "vs-base"]), "committed");
    assert_eq!(first(&["--commit", "HEAD"]), "committed");
    assert_eq!(first(&["--view", "staged"]), "staged");
    assert_eq!(first(&["--view", "all"]), "unstaged");
}

#[cfg(unix)]
#[test]
fn a_symlink_is_never_followed() {
    let repo = Repo::new();
    repo.write("f", "x\n");
    repo.commit("base");
    fs::write(repo.0.join("secret"), "secret\n").unwrap();
    std::os::unix::fs::symlink("../secret", repo.dir().join("link")).unwrap();
    let reply = repo.json(&["lines", "--from", "1", "--to", "9", "--", "link"]);
    assert_eq!(list(&reply["lines"]).len(), 1);
    assert_eq!(reply["lines"][0]["text"], "../secret");
}

#[test]
fn a_search_finds_every_line_with_the_text() {
    let repo = two_hunks();
    repo.write("b.txt", "한 Compute 😀 compute\n");
    let reply = repo.json(&["search", "--", "compute"]);
    let hits = list(&reply["files"][1]["matches"]);
    assert_eq!(reply["files"][1]["path"], "b.txt");
    assert_eq!((&hits[0]["start"], &hits[0]["end"]), (&2.into(), &9.into()));
    assert_eq!(
        (&hits[1]["start"], &hits[1]["end"]),
        (&13.into(), &20.into())
    );

    let content = repo.json(&["files", "--", "src/a.rs"]);
    let lines = lines(&content["files"][0]);
    let hits = list(&reply["files"][0]["matches"]);
    let with: Vec<&Value> = lines
        .iter()
        .filter(|l| l["text"].as_str().unwrap().contains("compute"))
        .collect();
    assert_eq!(hits.len(), with.len());
    for hit in hits {
        let line = &lines[hit["row"].as_u64().unwrap() as usize];
        assert!(line["text"].as_str().unwrap().contains("compute"));
        assert_eq!((&line["old"], &line["new"]), (&hit["old"], &hit["new"]));
    }
    let few = repo.json(&["search", "--max", "1", "--", "compute"]);
    assert_eq!(few["total"], reply["total"]);
    assert_eq!(list(&few["files"]).len(), 1);
    assert_eq!(repo.json(&["search", "--", "Compute"])["total"], 1);
}

#[test]
fn a_mark_needs_the_change_it_was_made_for() {
    let repo = two_hunks();
    let viewed = || repo.json(&["overview"])["files"][0]["viewed"].clone();
    let hash = repo.json(&["overview"])["files"][0]["hash"].clone();
    let hash = hash.as_str().unwrap();
    assert_eq!(viewed(), false);
    let reply = repo.json(&["viewed", "--set", "--hash", hash, "--", "src/a.rs"]);
    assert_eq!(reply["viewed"], true);
    assert_eq!(viewed(), true);
    // Setting it twice isn't a toggle.
    repo.json(&["viewed", "--set", "--hash", hash, "--", "src/a.rs"]);
    assert_eq!(viewed(), true);
    repo.json(&["viewed", "--clear", "--hash", hash, "--", "src/a.rs"]);
    assert_eq!(viewed(), false);

    repo.write("src/a.rs", "all new\n");
    let error = repo.error(&["viewed", "--set", "--hash", hash, "--", "src/a.rs"]);
    assert_eq!(error["code"], "changed");
    assert_eq!(error["hash"], repo.json(&["overview"])["files"][0]["hash"]);
    assert_eq!(viewed(), false);
}

#[test]
fn a_known_overview_is_not_sent_again() {
    let repo = two_hunks();
    let rev = repo.json(&["overview"])["rev"].clone();
    let rev = rev.as_str().unwrap();
    let again = repo.json(&["overview", "--if-changed", rev]);
    assert_eq!(again["same"], true);
    assert_eq!(again["files"], Value::Null);
    repo.write("other.txt", "x\n");
    let changed = repo.json(&["overview", "--if-changed", rev]);
    assert_eq!(list(&changed["files"]).len(), 2);
}

#[cfg(unix)]
#[test]
fn any_name_and_any_bytes_make_valid_json() {
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new();
    let names: [&[u8]; 5] = [
        b"-dash",
        b"new\nline",
        b"quo\"te 's",
        b"latin-\xe9",
        "한글 😀".as_bytes(),
    ];
    for name in names {
        let path = repo.dir().join(std::ffi::OsStr::from_bytes(name));
        fs::write(path, b"caf\xe9 \x01 text\n").unwrap();
    }
    let overview = repo.json(&["overview"]);
    let paths = paths(&overview);
    assert_eq!(paths.len(), names.len());
    let args = [&["files", "--"][..], &paths].concat();
    for file in list(&repo.json(&args)["files"]) {
        assert_eq!(lines(file)[0]["text"], "caf\u{fffd} \u{1} text");
    }
    for path in paths {
        let reply = repo.json(&["lines", "--from", "1", "--to", "1", "--", path]);
        assert_eq!(reply["total"], 1);
    }
}

#[test]
fn binary_and_overlong_text_say_why_they_have_no_colors() {
    let repo = Repo::new();
    repo.write("bin", "a\0b");
    repo.write("long.rs", &format!("let x = \"{}\";\n", "y".repeat(3000)));
    repo.write("big.rs", &code(12_000));
    let overview = repo.json(&["overview"]);
    assert_eq!(overview["files"][1]["binary"], true);
    assert_eq!(overview["files"][0]["syntaxSkipped"], "file-too-big");
    let args = ["files", "--rows", "11000..11001", "--", "big.rs"];
    let big = lines(&repo.json(&args)["files"][0]);
    assert!(big[0]["text"].as_str().unwrap().contains("value_11001"));
    let long = lines(&repo.json(&["files", "--", "long.rs"])["files"][0]);
    assert_eq!(long[0]["syntaxSkipped"], "line-too-long");
    let error = repo.error(&["lines", "--from", "1", "--to", "1", "--", "bin"]);
    assert_eq!(error["code"], "no_text");
}

/// Reading refreshes the index on the side, unless told not to.
#[test]
fn reading_leaves_the_index_alone() {
    let repo = two_hunks();
    repo.write("same.txt", "same\n");
    repo.commit("second");
    repo.write("src/a.rs", "changed\n");
    std::thread::sleep(Duration::from_millis(1100));
    repo.write("same.txt", "same\n"); // A new timestamp, which git would note down.
    let index = repo.dir().join(".git/index");
    let before = fs::read(&index).unwrap();
    repo.json(&["overview"]);
    repo.json(&["files", "--", "src/a.rs"]);
    assert_eq!(fs::read(&index).unwrap(), before);
    fs::write(repo.dir().join(".git/index.lock"), "").unwrap();
    assert_eq!(paths(&repo.json(&["overview"])), ["src/a.rs"]);
}

#[test]
fn failures_have_codes_and_nothing_to_show_is_not_one() {
    let repo = Repo::new();
    assert_eq!(repo.json(&["overview"])["files"], serde_json::json!([]));
    repo.write("f", "x\n");
    repo.commit("base");
    assert_eq!(repo.json(&["overview"])["files"], serde_json::json!([]));

    let code = |args: &[&str]| repo.error(args)["code"].clone();
    assert_eq!(code(&["overview", "--view", "vs-base"]), "no_base");
    assert_eq!(code(&["overview", "--commit", "nope"]), "bad_revision");
    assert_eq!(code(&["overview", "--commit=--output=x"]), "bad_revision");
    assert_eq!(code(&["overview", "--base=--output=x"]), "bad_revision");
    assert!(!repo.dir().join("x").exists());
    assert_eq!(
        code(&["lines", "--from", "1", "--to", "2", "--", "f"]),
        "no_such_file"
    );
    let outside = repo.output_in("/".into(), &["overview"]);
    let outside: Value = serde_json::from_slice(&outside.stdout).unwrap();
    assert_eq!(outside["error"]["code"], "not_a_repo");
    assert_eq!(repo.output(&["nonsense"]).status.code(), Some(2));

    fs::create_dir_all(repo.0.join("config/riffnav")).unwrap();
    fs::write(repo.0.join("config/riffnav/config.toml"), "nope = 1\n").unwrap();
    assert_eq!(code(&["overview"]), "bad_config");
}

/// What `json comments` says, by the body of each thread's first comment.
fn threads(repo: &Repo, args: &[&str]) -> Vec<Value> {
    list(&repo.json(&[&["comments"], args].concat())["threads"]).clone()
}

#[test]
fn a_comment_on_several_lines_follows_them() {
    let repo = two_hunks();
    let rev = repo.json(&["overview"])["files"][0]["rev"].clone();
    let rev = rev.as_str().unwrap();
    let add = [
        "comment",
        "add",
        "--side",
        "new",
        "--start-line",
        "4",
        "--line",
        "6",
    ];
    let text = ["--rev", rev, "--body=- why\nthis?", "--", "src/a.rs"];
    let made = repo.json(&[&add[..], &text].concat())["comment"].clone();
    assert_eq!(made["body"], "- why\nthis?");
    assert_eq!(
        (&made["mine"], &made["unsent"]),
        (&true.into(), &true.into())
    );

    let there = threads(&repo, &[]);
    assert_eq!(there.len(), 1);
    assert_eq!(
        (&there[0]["startLine"], &there[0]["line"]),
        (&4.into(), &6.into())
    );
    let content = repo.json(&["files", "--", "src/a.rs"]);
    let content = lines(&content["files"][0]);
    for (row, line) in [("startRow", 4), ("row", 6)] {
        let row = there[0][row].as_u64().unwrap() as usize;
        assert_eq!(content[row]["new"], line);
    }

    // An agent edits above it, and the comment can't be made on the old diff.
    let text = fs::read_to_string(repo.dir().join("src/a.rs")).unwrap();
    repo.write("src/a.rs", &format!("// one\n// two\n{text}"));
    let store = repo.0.join("state/riffnav/comments");
    let before = tree(&store);
    let there = threads(&repo, &[]);
    assert_eq!(
        (&there[0]["startLine"], &there[0]["line"]),
        (&6.into(), &8.into())
    );
    assert_eq!(there[0]["outdated"], false);
    assert_eq!(tree(&store), before, "reading saves nothing");
    let stale = ["--rev", rev, "--body", "x", "--", "src/a.rs"];
    assert_eq!(repo.error(&[&add[..], &stale].concat())["code"], "changed");

    // The agent's command line shows the range too.
    let out = comment(&repo, &["list"]);
    assert!(out.contains("src/a.rs:6-8 (new)"), "{out}");
}

/// Every file under `dir` and what's in it.
fn tree(dir: &std::path::Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => out.extend(tree(&path)),
            false => out.push((path.clone(), fs::read(&path).unwrap())),
        }
    }
    out.sort();
    out
}

/// `riffnav comment …`, as an agent runs it.
fn comment(repo: &Repo, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_riffnav"))
        .arg("comment")
        .args(args)
        .env("XDG_STATE_HOME", repo.0.join("state"))
        .env("XDG_CONFIG_HOME", repo.0.join("config"))
        .current_dir(repo.dir())
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn comments_go_on_lines_the_file_has() {
    let repo = two_hunks();
    let add = |side: &str, lines: &[&str]| {
        let args = [
            &["comment", "add", "--side", side, "--body", "x"],
            lines,
            &["--", "src/a.rs"],
        ];
        args.concat()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let ok = |args: Vec<String>| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        repo.json(&args)
    };
    let code = |args: Vec<String>| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        repo.error(&args)["code"].clone()
    };
    ok(add("old", &["--line", "5"]));
    // Between the hunks, which a reader can open on the new side.
    ok(add("new", &["--start-line", "20", "--line", "22"]));
    let gap = threads(&repo, &[]).pop().unwrap();
    assert_eq!((&gap["startLine"], &gap["row"]), (&20.into(), &Value::Null));
    assert_eq!(code(add("old", &["--line", "20"])), "bad_line");
    assert_eq!(code(add("new", &["--line", "61"])), "bad_line");
    assert_eq!(
        code(add("new", &["--start-line", "6", "--line", "5"])),
        "bad_line"
    );
    let blank = [
        "comment", "add", "--side", "new", "--line", "5", "--body", " ", "--", "src/a.rs",
    ];
    assert_eq!(repo.error(&blank)["code"], "bad_request");

    // A window on another view has no say, and its file isn't touched.
    repo.git(&["add", "-A"]);
    assert_eq!(
        repo.error(&[
            "comment", "add", "--view", "unstaged", "--side", "new", "--line", "5", "--body", "x",
            "--", "src/a.rs"
        ])["code"],
        "no_such_file"
    );
    assert!(!repo.0.join("state/riffnav/sessions").exists());
}

#[test]
fn a_thread_is_answered_edited_and_deleted() {
    let repo = two_hunks();
    let add = [
        "comment", "add", "--side", "new", "--line", "5", "--body", "why?", "--", "src/a.rs",
    ];
    let id = repo.json(&add)["comment"]["id"].clone();
    let id = id.as_str().unwrap();
    let unsent = || repo.json(&["comments", "--unsent"])["unsent"].clone();
    assert_eq!(unsent(), 1);

    // Answered, so read.
    comment(
        &repo,
        &[
            "add",
            "--reply-to",
            id,
            "--author",
            "claude",
            "--body",
            "because",
        ],
    );
    assert_eq!(unsent(), 0);
    let thread = &threads(&repo, &[])[0]["comments"];
    assert_eq!(thread[1]["replyTo"], id);
    assert_eq!(
        (&thread[0]["mine"], &thread[1]["mine"]),
        (&true.into(), &false.into())
    );
    let theirs = thread[1]["id"].as_str().unwrap().to_string();

    let edited = repo.json(&["comment", "edit", "--id", id, "--body=-really?"]);
    assert_eq!(edited["comment"]["body"], "-really?");
    assert!(edited["comment"]["edited"].is_u64());
    assert_eq!(unsent(), 1);
    assert!(comment(&repo, &["list"]).contains("(edited)"));
    let code = |args: &[&str]| repo.error(args)["code"].clone();
    assert_eq!(
        code(&["comment", "edit", "--id", &theirs, "--body", "x"]),
        "not_yours"
    );
    assert_eq!(
        code(&["comment", "edit", "--id", "nope", "--body", "x"]),
        "no_such_comment"
    );

    let mine = repo.json(&["comment", "reply", "--to", &theirs, "--body", "ok"]);
    assert_eq!(mine["comment"]["unsent"], true);
    assert_eq!(unsent(), 2);

    assert_eq!(
        code(&["comment", "rm", "--id", id, "--replies", "1"]),
        "changed"
    );
    let gone = repo.json(&["comment", "rm", "--id", id, "--replies", "2"]);
    assert_eq!(list(&gone["removed"]).len(), 3);
    assert_eq!(gone["wasSent"], true);
    assert_eq!(unsent(), 0);
    let id = repo.json(&add)["comment"]["id"].clone();
    let gone = repo.json(&["comment", "rm", "--id", id.as_str().unwrap()]);
    assert_eq!(gone["wasSent"], false);
}

#[test]
fn a_reader_learns_of_any_change_to_the_comments() {
    let repo = two_hunks();
    let add = [
        "comment", "add", "--side", "new", "--line", "5", "--body", "why?", "--", "src/a.rs",
    ];
    let id = repo.json(&add)["comment"]["id"].clone();
    let id = id.as_str().unwrap();
    let revs = || {
        let rev = |args: &[&str]| repo.json(args)["rev"].as_str().unwrap().to_string();
        (rev(&["comments"]), rev(&["overview"]))
    };
    let (comments, overview) = revs();
    let again = repo.json(&["comments", "--if-changed", &comments]);
    assert_eq!(
        (&again["same"], &again["threads"]),
        (&true.into(), &Value::Null)
    );
    // The same number of comments, saying something else.
    repo.json(&["comment", "edit", "--id", id, "--body", "how?"]);
    let (edited, overview_edited) = revs();
    assert_ne!(comments, edited);
    assert_ne!(overview, overview_edited);

    let watch = repo.json(&["comments", "--unsent"])["watch"].clone();
    assert!(fs::read_dir(watch.as_str().unwrap()).unwrap().count() > 0);
}

#[cfg(unix)]
#[test]
fn a_notice_goes_once_and_says_why_it_waits() {
    use std::os::unix::fs::PermissionsExt;
    let repo = two_hunks();
    let bin = repo.0.join("bin");
    fs::create_dir(&bin).unwrap();
    let hc = "#!/bin/sh\ncd \"$(dirname \"$0\")\"\ncase $1 in\n\
              get) cat get.json;;\n\
              read) echo '{\"text\":\"\"}';;\n\
              send) printf '%s\\n' \"$3\" >> sent; exit \"$(cat code)\";;\nesac\n";
    fs::write(bin.join("hc"), hc).unwrap();
    fs::set_permissions(bin.join("hc"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(bin.join("code"), "0").unwrap();
    let agent = |json: &str| fs::write(bin.join("get.json"), json).unwrap();
    let notify = || {
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let out = Command::new(env!("CARGO_BIN_EXE_riffnav"))
            .args(["json", "notify", "--terminal", "t9"])
            .env("PATH", path)
            .env("XDG_STATE_HOME", repo.0.join("state"))
            .env("XDG_CONFIG_HOME", repo.0.join("config"))
            .current_dir(repo.dir())
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(notify()["result"], "nothing");
    let add = [
        "comment", "add", "--side", "new", "--line", "5", "--body", "why?", "--", "src/a.rs",
    ];
    let id = repo.json(&add)["comment"]["id"].clone();

    // Before anything is typed, which makes it safe to try again.
    agent("not json");
    assert_eq!(notify()["error"]["code"], "not_checked");
    assert!(!bin.join("sent").exists());
    // An editor, which would take the notice for input.
    agent(r#"{"foreground":{"name":"vim"},"status":null}"#);
    assert_eq!(notify()["result"], "gone");
    agent(r#"{"foreground":{"name":"claude"},"status":{"state":"blocked"}}"#);
    let waiting = notify();
    assert_eq!(
        (&waiting["result"], &waiting["why"]),
        (&"waiting".into(), &"blocked".into())
    );
    agent(r#"{"foreground":{"name":"claude"},"status":{"state":"idle"}}"#);
    fs::write(bin.join("code"), "4").unwrap();
    assert_eq!(notify()["error"]["code"], "not_sent");
    assert_eq!(repo.json(&["comments", "--unsent"])["unsent"], 1);
    fs::write(bin.join("code"), "0").unwrap();
    let sent = notify();
    assert_eq!((&sent["result"], &sent["ids"][0]), (&"sent".into(), &id));
    assert_eq!(notify()["result"], "nothing");
    let told = fs::read_to_string(bin.join("sent")).unwrap();
    let told = told.lines().last().unwrap();
    assert!(
        told.contains(&format!("#{}", id.as_str().unwrap())),
        "{told}"
    );
}

impl Repo {
    /// The overview's entry for `path`.
    fn file(&self, view: &[&str], path: &str) -> Value {
        let reply = self.json(&[&["overview"], view].concat());
        let files = list(&reply["files"]).iter();
        let mut found = files.filter(|f| f["path"] == path);
        found
            .next()
            .unwrap_or_else(|| panic!("{path}: {reply}"))
            .clone()
    }

    fn mark(&self, view: &[&str], how: &str, path: &str) {
        let hash = self.file(view, path)["hash"].clone();
        let args = [&["viewed", how, "--hash", hash.as_str().unwrap()], view];
        self.json(&[&args.concat()[..], &["--", path]].concat());
    }

    /// The changed lines of `path` since it was viewed, each with its mark, checked
    /// against what the overview says of them.
    fn news(&self, view: &[&str], path: &str) -> Vec<String> {
        let told = self.file(view, path);
        let reply = self.json(&[&["files", "--since-viewed"], view, &["--", path]].concat());
        let file = &reply["files"][0];
        assert_eq!(file["sinceViewed"], told["sinceViewed"]);
        assert_eq!((&file["rev"], &file["hash"]), (&told["rev"], &told["hash"]));
        let lines = lines(file);
        assert_eq!(file["rows"], lines.len());
        let count = |kind: &str| lines.iter().filter(|l| l["kind"] == kind).count();
        assert_eq!(told["sinceViewed"]["additions"], count("added"));
        assert_eq!(told["sinceViewed"]["deletions"], count("removed"));
        assert_eq!(told["sinceViewed"]["rows"], lines.len());
        let changed = lines.iter().filter(|l| l["kind"] != "context");
        let shown = changed.map(|l| match l["kind"].as_str() {
            Some("added") => format!("+{}", l["text"].as_str().unwrap()),
            _ => format!("-{}", l["text"].as_str().unwrap()),
        });
        shown.collect()
    }

    /// The texts kept for marks.
    fn kept(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.0.join("state/riffnav/viewed")];
        let mut found = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.parent().unwrap().extension().is_some() {
                    found.push(path);
                }
            }
        }
        found
    }
}

const ALL: [&str; 2] = ["--view", "all"];

#[test]
fn a_file_viewed_before_shows_only_what_is_new() {
    let repo = two_hunks();
    let edited = fs::read_to_string(repo.dir().join("src/a.rs")).unwrap();
    assert!(repo.file(&[], "src/a.rs")["sinceViewed"].is_null());
    repo.mark(&[], "--set", "src/a.rs");
    assert!(
        repo.file(&[], "src/a.rs")["sinceViewed"].is_null(),
        "still viewed"
    );
    let reply = repo.json(&["files", "--since-viewed", "--", "src/a.rs", "no.rs"]);
    assert_eq!(reply["files"][0]["noComparison"], true);
    assert_eq!(reply["files"][1]["gone"], true);

    // Never committed or staged, so nothing but the mark has the text.
    repo.write("src/a.rs", &edited.replace("note 50\n", "note fifty\n"));
    let news = repo.news(&[], "src/a.rs");
    assert_eq!(news.len(), 2, "{news:?}");
    assert!(news[0].ends_with("note 50") && news[1].ends_with("note fifty"));

    // Numbered as the file is now, so the line can be commented on.
    let file = &repo.json(&["files", "--since-viewed", "--", "src/a.rs"])["files"][0];
    let added = lines(file)
        .into_iter()
        .find(|l| l["kind"] == "added")
        .unwrap();
    let (line, rev) = (added["new"].to_string(), file["rev"].as_str().unwrap());
    let at = ["--side", "new", "--line", &line, "--rev", rev, "--body=x"];
    repo.json(&[&["comment", "add"], &at[..], &["--", "src/a.rs"]].concat());
    let near = [
        "--since-viewed",
        "--from",
        "5",
        "--to",
        "50",
        "--",
        "src/a.rs",
    ];
    let near = repo.json(&[&["lines"], &near[..]].concat());
    assert_eq!(near["rev"], rev);
    assert_eq!(near["lines"][0]["kind"], "context", "seen already");
    let found = repo.json(&["search", "--since-viewed", "--", "fifty"]);
    assert_eq!(
        (&found["total"], &found["files"][0]["rev"]),
        (&1.into(), &rev.into())
    );
    let error = repo.error(&[
        "files",
        "--since-viewed",
        "--commit",
        "HEAD",
        "--",
        "src/a.rs",
    ]);
    assert_eq!(error["code"], "bad_request");

    // Viewing it again moves the start, and unmarking it forgets.
    repo.mark(&[], "--set", "src/a.rs");
    assert_eq!(repo.kept().len(), 1);
    repo.write("src/a.rs", &edited);
    assert_eq!(
        repo.file(&[], "src/a.rs")["viewed"],
        true,
        "back to one viewed"
    );
    repo.write("src/a.rs", &edited.replace("note 50\n", "note L\n"));
    assert!(repo.news(&[], "src/a.rs")[0].ends_with("note fifty"));
    repo.mark(&[], "--set", "src/a.rs");
    repo.mark(&[], "--clear", "src/a.rs");
    assert!(repo.file(&[], "src/a.rs")["sinceViewed"].is_null());
    assert!(repo.kept().is_empty());
}

#[test]
fn a_comparison_is_colored_from_the_top_of_the_file() {
    let repo = Repo::new();
    repo.commit_text("a.rs", "x\n");
    let prose = "let it = \"be\";\n".repeat(30);
    repo.write("a.rs", &format!("/*\n{prose}*/\n"));
    repo.mark(&[], "--set", "a.rs");
    repo.write("a.rs", &format!("/*\n{prose}let new = 1;\n*/\n"));
    let reply = repo.json(&["files", "--since-viewed", "--", "a.rs"]);
    let lines = lines(&reply["files"][0]);
    let added = lines.iter().find(|l| l["kind"] == "added").unwrap();
    assert_eq!(added["syntax"], serde_json::json!([[0, 12, "comment"]]));
}

impl Repo {
    fn commit_text(&self, path: &str, text: &str) {
        self.write(path, text);
        self.commit("x");
    }
}

/// Adding, deleting and bringing back a file, and what has no text to compare.
#[test]
fn files_that_come_and_go_are_compared_too() {
    let repo = Repo::new();
    repo.commit_text("old.txt", "one\ntwo\n");
    repo.write("new.txt", "one\n");
    repo.write("bin", "a\0b");
    fs::remove_file(repo.dir().join("old.txt")).unwrap();
    for path in ["new.txt", "bin", "old.txt"] {
        repo.mark(&[], "--set", path);
    }
    repo.write("new.txt", "one\ntwo\n");
    repo.write("bin", "a\0c");
    repo.write("old.txt", "one\n2\n");
    assert_eq!(repo.news(&[], "new.txt"), ["+two"]);
    assert_eq!(repo.news(&[], "old.txt"), ["+one", "+2"]);
    assert!(repo.file(&[], "bin")["sinceViewed"].is_null());
    repo.mark(&[], "--set", "old.txt");
    fs::remove_file(repo.dir().join("old.txt")).unwrap();
    // The very change that was marked first.
    assert_eq!(repo.file(&[], "old.txt")["viewed"], true);
}

#[test]
fn what_a_rebase_brings_in_is_not_new() {
    let repo = Repo::new();
    let text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
    repo.commit_text("a.txt", &text);
    repo.git(&["checkout", "-qb", "feat"]);
    let mine = text.replace("line 20\n", "mine\n");
    repo.commit_text("a.txt", &mine);
    repo.mark(&ALL, "--set", "a.txt");

    repo.git(&["checkout", "-q", "main"]);
    repo.commit_text("a.txt", &format!("upstream\n{text}"));
    repo.git(&["checkout", "-q", "feat"]);
    repo.git(&["rebase", "-q", "main"]);
    let file = repo.file(&ALL, "a.txt");
    assert_eq!(file["viewed"], false, "its lines have moved");
    assert_eq!(repo.news(&ALL, "a.txt"), [""; 0]);
    repo.write("a.txt", &format!("upstream\n{mine}and more\n"));
    assert_eq!(repo.news(&ALL, "a.txt"), ["+and more"]);
}

/// Going through a branch commit by commit adds up to having seen the branch.
#[test]
fn commits_viewed_in_order_count_in_the_branch_view() {
    let repo = Repo::new();
    repo.commit_text("a.txt", "1\n2\n3\n");
    repo.git(&["checkout", "-qb", "feat"]);
    for text in ["1\ntwo\n3\n", "1\ntwo\n3\n4\n"] {
        repo.commit_text("a.txt", text);
        repo.mark(&["--commit", "HEAD"], "--set", "a.txt");
    }
    assert_eq!(repo.news(&ALL, "a.txt"), [""; 0]);
    repo.write("a.txt", "one\ntwo\n3\n4\n");
    assert_eq!(repo.news(&ALL, "a.txt"), ["-1", "+one"]);
    // Seen before a commit, and compared after it.
    repo.mark(&["--view", "all-uncommitted"], "--set", "a.txt");
    repo.commit("third");
    assert_eq!(repo.news(&ALL, "a.txt"), [""; 0]);
}

#[cfg(unix)]
#[test]
fn only_the_user_can_read_what_a_mark_keeps() {
    use std::os::unix::fs::PermissionsExt;
    let repo = two_hunks();
    repo.mark(&[], "--set", "src/a.rs");
    let kept = repo.kept();
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&kept[0]), 0o600);
    assert_eq!(mode(kept[0].parent().unwrap()), 0o700);
}
