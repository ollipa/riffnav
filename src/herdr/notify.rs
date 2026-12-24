//! Telling an agent in the desktop app that the person left it review comments.
//!
//! A notice is typed into the agent's terminal with `hc send`, as if the person
//! had typed it. An agent mid-turn gets it at once, as the agent queues it. An
//! agent waiting on a question the text would answer isn't typed at: the notice
//! waits in a background thread until the agent is free, and reports how it's
//! getting on over a channel. `riffnav json notify` makes a single attempt instead,
//! and leaves trying again to its caller.
//!
//! What a notice says is settled only when it's about to be typed, under a lock that
//! windows and `riffnav json` share (see [`crate::comment::unsent`]), so comments
//! someone else has told an agent about meanwhile aren't sent twice.

use std::ffi::{OsStr, OsString};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::desktop::{AppPane, run_for};
use crate::comment::unsent::{Claim, Mailbox};

/// How often a waiting notice looks at the agent again.
const POLL: Duration = Duration::from_secs(1);
/// How long `hc send` may take. It waits for the person to stop typing in that
/// terminal before it pastes, so this is generous.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// `hc send`'s exit code for a program blocked on a dialog.
const BLOCKED: i32 = 9;
/// `hc`'s exit code for a terminal that doesn't exist.
const NOT_FOUND: i32 = 3;
/// How long `hc get` may take.
const GET_TIMEOUT: Duration = Duration::from_secs(2);
/// Programs a terminal falls back to once its agent quits. The notice must
/// never be typed into one: a shell would run it as a command.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "tcsh", "csh", "nu", "pwsh", "elvish",
    "xonsh",
];
/// How long `hc read` may take.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// The status a notice waits on while the person has text in the agent's prompt.
pub const DRAFT: &str = "draft in prompt";
/// The status a notice waits on while another window or program is sending.
pub const SENDING: &str = "another notice going";
/// The status of an agent whose question the notice would answer.
const BLOCKED_STATUS: &str = "blocked";
/// Listing failures in a row that give up on the notice. One slow `herdr-app ls`
/// shouldn't drop a notice that has been waiting for minutes.
const LISTING_TRIES: u32 = 3;

/// The comments to tell one agent about.
#[derive(Debug, Clone)]
pub struct Notice {
    pub terminal: String,
    pub label: String,
    pub ids: Vec<String>,
    /// Where they're kept, to see what's still unsent.
    pub mailbox: Mailbox,
}

/// How a notice is getting on.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// The agent is busy, with this status; the notice waits.
    Waiting(String),
    /// It went, with this many comments.
    Sent(usize),
    /// There was nothing left to tell: it was sent elsewhere, answered or deleted.
    Nothing,
    /// The agent's terminal is gone.
    Gone,
    Failed(String),
}

impl Progress {
    fn is_final(&self) -> bool {
        !matches!(self, Self::Waiting(_))
    }
}

/// A notice on its way, in a thread of its own. Dropping it stops the thread
/// before it next looks or types, so a notice left behind by quitting never goes.
pub struct Delivery {
    pub notice: Notice,
    progress: Receiver<Progress>,
    stop: Arc<AtomicBool>,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Delivery {
    pub(super) fn start(pane: AppPane, hc: OsString, notice: Notice) -> Self {
        let (sender, progress) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (sent, stopped) = (notice.clone(), stop.clone());
        thread::spawn(move || {
            deliver(&pane, &hc, &sent, POLL, &stopped, |p| {
                sender.send(p).is_ok()
            });
        });
        Self {
            notice,
            progress,
            stop,
        }
    }

    #[cfg(test)]
    pub fn for_test(notice: Notice, progress: Receiver<Progress>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        Self {
            notice,
            progress,
            stop,
        }
    }

    /// The latest news, if any, without blocking. A thread that died without a
    /// last word reads as a failure, so the notice is never stuck as queued.
    pub fn poll(&self) -> Option<Progress> {
        let mut latest = None;
        loop {
            match self.progress.try_recv() {
                Ok(p) => {
                    let done = p.is_final();
                    latest = Some(p);
                    if done {
                        return latest;
                    }
                }
                Err(TryRecvError::Empty) => return latest,
                Err(TryRecvError::Disconnected) => {
                    return latest.or(Some(Progress::Failed("delivery stopped".into())));
                }
            }
        }
    }
}

/// Wait for the agent to be free, then type the notice. Every look is reported.
/// `stopped`, or a `false` from `report` (nobody listening), ends it unsent.
fn deliver(
    pane: &AppPane,
    hc: &OsStr,
    notice: &Notice,
    poll: Duration,
    stopped: &AtomicBool,
    mut report: impl FnMut(Progress) -> bool,
) {
    let mut misses = 0;
    loop {
        if stopped.load(Ordering::Relaxed) {
            return;
        }
        let waiting = match pane.agent(&notice.terminal) {
            Err(e) => {
                misses += 1;
                if misses >= LISTING_TRIES {
                    report(Progress::Failed(format!("{e:#}")));
                    return;
                }
                None
            }
            Ok(None) => {
                report(Progress::Gone);
                return;
            }
            Ok(Some(agent)) if agent.busy() => {
                misses = 0;
                agent.status
            }
            Ok(Some(_)) if stopped.load(Ordering::Relaxed) => return,
            Ok(Some(_)) => {
                match attempt(hc, &notice.terminal, &notice.mailbox, Some(&notice.ids)) {
                    Ok(Attempt::Waiting(status)) => {
                        misses = 0;
                        Some(status)
                    }
                    Ok(Attempt::Sent(ids)) => {
                        report(Progress::Sent(ids.len()));
                        return;
                    }
                    Ok(Attempt::Unsaved(_, e)) => {
                        report(Progress::Failed(format!(
                            "the agent was told, but that couldn't be saved: {e}"
                        )));
                        return;
                    }
                    Ok(Attempt::Nothing) => {
                        report(Progress::Nothing);
                        return;
                    }
                    Ok(Attempt::Failed(e)) => {
                        report(Progress::Failed(e));
                        return;
                    }
                    Ok(Attempt::Gone) => {
                        report(Progress::Gone);
                        return;
                    }
                    Err(e) => {
                        report(Progress::Failed(format!("{e:#}")));
                        return;
                    }
                }
            }
        };
        if let Some(status) = waiting
            && !report(Progress::Waiting(status))
        {
            return;
        }
        thread::sleep(poll);
    }
}

/// How one try at telling an agent went.
#[derive(Debug, PartialEq)]
pub enum Attempt {
    /// Not now, for this reason. Nothing was typed.
    Waiting(String),
    /// Told about the comments with these ids.
    Sent(Vec<String>),
    /// Told about these, but that couldn't be saved, so they still count as unsent.
    Unsaved(Vec<String>, String),
    Nothing,
    /// No agent runs in the terminal any more.
    Gone,
    /// `hc` failed while typing, so part of it may be there.
    Failed(String),
}

/// Tell the agent in `terminal` about what's unsent in `mailbox`, of `only` those
/// ids if given, unless now is a bad time for it. An error means that couldn't be
/// told, and that nothing was typed.
pub fn attempt(
    hc: &OsStr,
    terminal: &str,
    mailbox: &Mailbox,
    only: Option<&[String]>,
) -> Result<Attempt> {
    // herdr keeps an agent's name and last status after it quits, so only what
    // runs in the terminal right now says it's still there.
    let Some(got) = get(hc, terminal)?.filter(HcGet::runs_program) else {
        return Ok(Attempt::Gone);
    };
    if got.status.is_some_and(|s| s.state == BLOCKED_STATUS) {
        return Ok(Attempt::Waiting(BLOCKED_STATUS.into()));
    }
    // Typed after the person's unsent text, the notice would go out as part of
    // their message.
    if has_draft(hc, terminal)? {
        return Ok(Attempt::Waiting(DRAFT.into()));
    }
    let letter = match mailbox.claim(only).context("reading the comments")? {
        Claim::Ready(letter) => letter,
        Claim::Nothing => return Ok(Attempt::Nothing),
        Claim::Busy => return Ok(Attempt::Waiting(SENDING.into())),
    };
    let sent = match send(hc, terminal, &letter.text()) {
        Ok(sent) => sent,
        Err(e) => return Ok(Attempt::Failed(format!("{e:#}"))),
    };
    match sent {
        Sent::Blocked => Ok(Attempt::Waiting(BLOCKED_STATUS.into())),
        Sent::Yes => {
            let ids = letter.ids();
            Ok(match letter.sent() {
                Ok(()) => Attempt::Sent(ids),
                Err(e) => Attempt::Unsaved(ids, e.to_string()),
            })
        }
    }
}

/// Whether an agent still runs in `terminal`: something other than a shell at
/// its prompt is in front. A terminal that's gone runs nothing.
pub(super) fn agent_running(hc: &OsStr, terminal: &str) -> Result<bool> {
    Ok(get(hc, terminal)?.is_some_and(|got| got.runs_program()))
}

/// Whether `terminal` has ever had an agent that says how it's doing. Anything else
/// there, such as an editor, would take a notice for input.
pub fn has_agent(hc: &OsStr, terminal: &str) -> Result<bool> {
    Ok(get(hc, terminal)?.is_some_and(|got| got.status.is_some() && got.runs_program()))
}

/// What `hc` says of `terminal`, or `None` if there's no such terminal.
fn get(hc: &OsStr, terminal: &str) -> Result<Option<HcGet>> {
    let done = run_for(hc, &["get", terminal, "--json"], GET_TIMEOUT)?;
    if done.status.code() == Some(NOT_FOUND) {
        return Ok(None);
    }
    if !done.status.success() {
        match serde_json::from_str::<HcError>(&done.stderr) {
            Ok(reply) => bail!("{}", reply.error.message),
            Err(_) => bail!("hc get failed ({})", done.status),
        }
    }
    serde_json::from_str(&done.stdout)
        .context("parsing hc get")
        .map(Some)
}

/// Whether a shell's `argv` has it running a command (`fish -ic 'claude'`)
/// rather than waiting at its prompt. A program the shell runs that way can
/// stay in the shell's process group, so `hc` reports the shell in front.
fn runs_command(argv: &[String]) -> bool {
    argv.iter()
        .skip(1)
        .take_while(|arg| arg.starts_with('-'))
        .any(|arg| match arg.strip_prefix("--") {
            Some(long) => long == "command",
            None => arg[1..].contains('c'),
        })
}

fn program_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether `name` is a shell: a known one, or the person's own `$SHELL`.
fn is_shell(name: &str, own_shell: &str) -> bool {
    let name = program_name(name);
    let name = name.strip_prefix('-').unwrap_or(name); // a login shell
    SHELLS.contains(&name) || (!own_shell.is_empty() && name == own_shell)
}

/// `hc get --json`, keeping only what runs in front and what it last reported.
#[derive(Deserialize)]
struct HcGet {
    foreground: Option<HcForeground>,
    #[serde(default)]
    status: Option<HcStatus>,
}

impl HcGet {
    /// Whether something other than a shell at its prompt is in front.
    fn runs_program(&self) -> bool {
        let shell = std::env::var("SHELL").unwrap_or_default();
        self.foreground
            .as_ref()
            .is_some_and(|f| !is_shell(&f.name, program_name(&shell)) || runs_command(&f.argv))
    }
}

#[derive(Deserialize)]
struct HcStatus {
    state: String,
}

#[derive(Deserialize)]
struct HcForeground {
    name: String,
    #[serde(default)]
    argv: Vec<String>,
}

enum Sent {
    Yes,
    /// The program put up a dialog first; typing now would answer it.
    Blocked,
}

/// Whether the person has typed text into the agent's prompt and not sent it.
pub(super) fn has_draft(hc: &OsStr, terminal: &str) -> Result<bool> {
    let done = run_for(hc, &["read", terminal, "--json"], READ_TIMEOUT)?;
    if !done.status.success() {
        match serde_json::from_str::<HcError>(&done.stderr) {
            Ok(reply) => bail!("{}", reply.error.message),
            Err(_) => bail!("hc read failed ({})", done.status),
        }
    }
    let read: HcRead = serde_json::from_str(&done.stdout).context("parsing hc read")?;
    Ok(prompt_draft(&read.text))
}

/// Whether the screen shows Claude Code's prompt box with text in it: the last
/// `❯` line right under a rule, and any lines up to the rule that closes it.
/// A screen without that box (another agent) never reads as holding a draft.
fn prompt_draft(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let is_rule = |l: &str| {
        let l = l.trim();
        l.chars().count() >= 3 && l.chars().all(|c| c == '─')
    };
    let Some(start) = (1..lines.len())
        .rev()
        .find(|&i| lines[i].starts_with('❯') && is_rule(lines[i - 1]))
    else {
        return false;
    };
    let Some(len) = lines[start..].iter().position(|l| is_rule(l)) else {
        return false;
    };
    let first = lines[start].trim_start_matches('❯');
    std::iter::once(first)
        .chain(lines[start + 1..start + len].iter().copied())
        .any(|l| !l.trim().is_empty())
}

/// `hc read --json`, keeping only the screen's text.
#[derive(Deserialize)]
struct HcRead {
    text: String,
}

fn send(hc: &OsStr, terminal: &str, text: &str) -> Result<Sent> {
    let done = run_for(hc, &["send", terminal, text], SEND_TIMEOUT)?;
    if done.status.success() {
        return Ok(Sent::Yes);
    }
    if done.status.code() == Some(BLOCKED) {
        return Ok(Sent::Blocked);
    }
    match serde_json::from_str::<HcError>(&done.stderr) {
        Ok(reply) => bail!("{}", reply.error.message),
        Err(_) => bail!("hc send failed ({})", done.status),
    }
}

/// `hc`'s error reply on stderr.
#[derive(Deserialize)]
struct HcError {
    error: HcErrorBody,
}

#[derive(Deserialize)]
struct HcErrorBody {
    message: String,
}

/// Delivery against a fake `herdr-app` that answers `ls` from `ls.json`, and a
/// fake `hc` that logs what it's asked to send and exits with the code in
/// `code` (0 when there's none).
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::comment::CommentStore;
    use crate::comment::testing::note;
    use crate::testing::TempDir;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

    fn ls(status: &str) -> String {
        format!(
            r#"{{"spaces":[{{"tabs":[{{"id":"a","terminals":[
            {{"terminal":"t1","pane":"p1"}},
            {{"terminal":"t2","pane":"p2","app":"claude-code","name":"review","status":{status}}}]}}]}}]}}"#
        )
    }

    struct Fake {
        dir: TempDir,
        pane: AppPane,
        hc: OsString,
        notice: Notice,
    }

    fn script(dir: &Path, name: &str, body: &str) -> OsString {
        let exe = dir.join(name);
        std::fs::write(
            &exe,
            format!("#!/bin/sh\ncd \"$(dirname \"$0\")\"\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A test thread forking while the script was open for writing makes
        // exec fail until that fork has exec'd too.
        while let Err(e) = Command::new(&exe).arg("--probe").output() {
            assert_eq!(e.kind(), std::io::ErrorKind::ExecutableFileBusy);
            thread::sleep(Duration::from_millis(1));
        }
        exe.into_os_string()
    }

    impl Fake {
        fn new(label: &str, status: &str) -> Self {
            let dir = TempDir::new(label);
            std::fs::write(dir.join("ls.json"), ls(status)).unwrap();
            let app = script(&dir, "herdr-app", "[ \"$1\" = ls ] && cat ls.json");
            let hc = script(
                &dir,
                "hc",
                r#"[ "$1" = --probe ] && exit
if [ "$1" = get ]; then
    cat get.json 2>/dev/null || echo '{"foreground":{"name":"claude"}}'
    exit
fi
if [ "$1" = read ]; then
    cat read.json 2>/dev/null || printf '%s\n' '{"text":"done\n────\n❯ \n────\n  status"}'
    exit
fi
printf '%s|%s|%s\n' "$1" "$2" "$3" >> sent
[ -f stderr ] && cat stderr >&2
exit "$(cat code 2>/dev/null || echo 0)""#,
            );
            let pane = AppPane::new("t1".into(), app, dir.join("view.json"));
            let mut store = CommentStore::with_path(dir.join("comments").join("scope.json"));
            let id = store.update(|s| s.add_own(note("f", 1, "mine"))).unwrap();
            let notice = Notice {
                terminal: "t2".into(),
                label: "review".into(),
                ids: vec![id],
                mailbox: store.mailbox().unwrap(),
            };
            Self {
                dir,
                pane,
                hc,
                notice,
            }
        }

        /// One try, as `riffnav json notify` makes.
        fn attempt(&self) -> Attempt {
            attempt(&self.hc, "t2", &self.notice.mailbox, None).unwrap()
        }

        /// [`Self::attempt`], once no one else seems to be sending (see
        /// [`Mailbox::claim_when_free`]).
        fn attempt_when_free(&self) -> Attempt {
            loop {
                match self.attempt() {
                    Attempt::Waiting(why) if why == SENDING => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    went => return went,
                }
            }
        }

        /// Run a delivery to the end, letting `step` change the world after each
        /// report. Returns every report.
        fn run(&self, mut step: impl FnMut(&Self, usize)) -> Vec<Progress> {
            let mut seen = Vec::new();
            deliver(
                &self.pane,
                &self.hc,
                &self.notice,
                Duration::ZERO,
                &AtomicBool::new(false),
                |p| {
                    seen.push(p);
                    step(self, seen.len());
                    seen.len() < 20
                },
            );
            seen
        }

        fn sent(&self) -> String {
            std::fs::read_to_string(self.dir.join("sent")).unwrap_or_default()
        }

        fn set(&self, file: &str, text: &str) {
            std::fs::write(self.dir.join(file), text).unwrap();
        }
    }

    #[test]
    fn a_free_agent_is_sent_to_at_once() {
        for status in ["null", r#""idle""#, r#""done""#, r#""working""#] {
            let fake = Fake::new("free", status);
            assert_eq!(fake.run(|_, _| {}), [Progress::Sent(1)], "{status}");
            let sent = fake.sent();
            assert!(
                sent.starts_with("send|t2|[riffnav] The user left 1 new"),
                "{sent}"
            );
        }
    }

    #[test]
    fn an_agent_waiting_on_the_person_is_waited_for() {
        let fake = Fake::new("busy", r#""blocked""#);
        let seen = fake.run(|fake, n| {
            if n == 2 {
                fake.set("ls.json", &ls(r#""working""#));
            }
        });
        let blocked = Progress::Waiting("blocked".into());
        assert_eq!(seen, [blocked.clone(), blocked, Progress::Sent(1)]);
        assert_eq!(
            fake.sent().lines().count(),
            1,
            "typed only once it was free"
        );
    }

    /// Typed after the person's unsent text, the notice would go out as part
    /// of their message.
    #[test]
    fn a_draft_in_the_prompt_is_waited_out() {
        let fake = Fake::new("draft", r#""idle""#);
        fake.set(
            "read.json",
            r#"{"text":"────\n❯ How configurable is\n────"}"#,
        );
        let seen = fake.run(|fake, n| {
            if n == 2 {
                fake.set("read.json", r#"{"text":"────\n❯ \n────"}"#);
            }
        });
        let draft = Progress::Waiting(DRAFT.into());
        assert_eq!(seen, [draft.clone(), draft, Progress::Sent(1)]);
        assert_eq!(fake.sent().lines().count(), 1);
    }

    #[test]
    fn a_single_attempt_says_what_it_would_wait_for() {
        let fake = Fake::new("attempt", r#""idle""#);
        let status = |state: &str| {
            let front = r#""foreground":{"name":"claude"}"#;
            fake.set(
                "get.json",
                &format!(r#"{{{front},"status":{{"state":"{state}"}}}}"#),
            );
        };
        status("blocked");
        assert_eq!(fake.attempt(), Attempt::Waiting("blocked".into()));
        status("working");
        fake.set("code", "9");
        assert_eq!(fake.attempt(), Attempt::Waiting("blocked".into()));
        fake.set("code", "0");
        let held = fake.notice.mailbox.claim_when_free(None);
        assert_eq!(fake.attempt(), Attempt::Waiting(SENDING.into()));
        drop(held);
        assert_eq!(
            fake.attempt_when_free(),
            Attempt::Sent(fake.notice.ids.clone())
        );
        assert_eq!(fake.attempt_when_free(), Attempt::Nothing);
        assert_eq!(fake.sent().lines().count(), 2, "one refused and one taken");
    }

    /// Read as a failure, it would be sent again.
    #[test]
    fn a_notice_that_went_but_could_not_be_noted_is_told_apart() {
        let fake = Fake::new("unsaved", r#""idle""#);
        let _held = crate::state::lock(&fake.dir.join("comments")).unwrap();
        let Attempt::Unsaved(ids, why) = fake.attempt() else {
            panic!("the list can't be saved while the lock is held");
        };
        assert_eq!(ids, fake.notice.ids);
        assert!(why.contains("couldn't lock"), "{why}");
        assert_eq!(fake.sent().lines().count(), 1);
    }

    /// `S` in a window and `riffnav json notify` at the same moment.
    #[test]
    fn two_senders_at_once_send_once() {
        let fake = Fake::new("race", r#""idle""#);
        let ends: Vec<Progress> = thread::scope(|scope| {
            let sender = || fake.run(|_, _| thread::sleep(Duration::from_millis(20)));
            let both = [scope.spawn(sender), scope.spawn(sender)];
            both.map(|s| s.join().unwrap().pop().unwrap()).into()
        });
        assert_eq!(fake.sent().lines().count(), 1);
        assert!(ends.contains(&Progress::Sent(1)), "{ends:?}");
        assert!(ends.contains(&Progress::Nothing), "{ends:?}");
    }

    #[test]
    fn drafts_are_read_off_claudes_prompt_box() {
        let rule = "─".repeat(40);
        let screen = |prompt: &str| format!("● Done.\n\n{rule}\n{prompt}\n{rule}\n  Opus  ⏵⏵ auto");
        assert!(!prompt_draft(&screen("❯ ")));
        assert!(!prompt_draft(&screen("❯")));
        assert!(prompt_draft(&screen("❯ fix it")));
        assert!(prompt_draft(&screen("❯ \n  second line")));
        // A menu's cursor isn't the prompt, nor is a screen without the box.
        assert!(!prompt_draft("Pick one\n❯ 1. Yes\n  2. No"));
        assert!(!prompt_draft("› codex prompt"));
        assert!(!prompt_draft(""));
    }

    #[test]
    fn a_send_refused_as_blocked_keeps_waiting() {
        let fake = Fake::new("refused", r#""idle""#);
        fake.set("code", "9");
        let seen = fake.run(|fake, n| {
            if n == 2 {
                fake.set("code", "0");
            }
        });
        let blocked = Progress::Waiting("blocked".into());
        assert_eq!(seen, [blocked.clone(), blocked, Progress::Sent(1)]);
    }

    #[test]
    fn a_failed_send_says_why() {
        let fake = Fake::new("failed", r#""idle""#);
        fake.set("code", "3");
        fake.set(
            "stderr",
            r#"{"error":{"kind":"not_found","message":"no terminal t2","hint":"hc ls"}}"#,
        );
        assert_eq!(
            fake.run(|_, _| {}),
            [Progress::Failed("no terminal t2".into())]
        );
        std::fs::remove_file(fake.dir.join("stderr")).unwrap();
        assert_eq!(
            fake.run(|_, _| {}),
            [Progress::Failed("hc send failed (exit status: 3)".into())]
        );
    }

    #[test]
    fn an_agent_that_leaves_is_gone() {
        let fake = Fake::new("gone", r#""blocked""#);
        let seen = fake.run(|fake, _| fake.set("ls.json", r#"{"spaces":[]}"#));
        assert_eq!(seen, [Progress::Waiting("blocked".into()), Progress::Gone]);
        assert_eq!(fake.sent(), "");
    }

    /// herdr still lists an agent that quit, with its last status: the shell
    /// left in front would run the notice as a command.
    #[test]
    fn an_agent_that_quit_to_its_shell_is_gone() {
        let fake = Fake::new("quit", r#""done""#);
        fake.set("get.json", r#"{"foreground":{"name":"fish"}}"#);
        assert_eq!(fake.run(|_, _| {}), [Progress::Gone]);
        fake.set(
            "get.json",
            r#"{"foreground":{"name":"fish","argv":["/usr/bin/fish","-i"]}}"#,
        );
        assert_eq!(fake.run(|_, _| {}), [Progress::Gone]);
        fake.set("get.json", r#"{"foreground":null}"#);
        assert_eq!(fake.run(|_, _| {}), [Progress::Gone]);
        assert_eq!(fake.sent(), "", "nothing typed into the shell");
    }

    #[test]
    fn shells_are_told_from_agents() {
        for name in ["fish", "/usr/bin/zsh", "-bash", "nu", "myshell"] {
            assert!(is_shell(name, "myshell"), "{name}");
        }
        for name in ["claude", "codex", "node", "pi"] {
            assert!(!is_shell(name, "fish"), "{name}");
        }
        assert!(!is_shell("claude", ""));
    }

    /// An agent started as `fish -ic 'command claude; exec fish -i'` runs in
    /// fish's process group, so fish is reported in front until it quits.
    #[test]
    fn a_shell_running_a_command_is_not_at_its_prompt() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for a in [
            &["fish", "-ic", "command claude", "fish", "claude"][..],
            &["bash", "-c", "claude"],
            &["/bin/zsh", "-l", "-c", "claude"],
            &["fish", "--command", "claude"],
        ] {
            assert!(runs_command(&argv(a)), "{a:?}");
        }
        for a in [
            &["fish"][..],
            &["fish", "-i"],
            &["-bash"],
            &["bash", "script-c.sh"],
            &["bash", "--login"],
            &[],
        ] {
            assert!(!runs_command(&argv(a)), "{a:?}");
        }
    }

    #[test]
    fn listing_failures_give_up_after_a_few_tries() {
        let fake = Fake::new("ls-fails", r#""idle""#);
        fake.set("ls.json", "not json");
        let seen = fake.run(|_, _| {});
        assert_eq!(seen.len(), 1);
        assert!(matches!(&seen[0], Progress::Failed(e) if e.contains("parsing")));
    }

    #[test]
    fn nobody_listening_stops_the_wait() {
        let fake = Fake::new("dropped", r#""blocked""#);
        let mut looks = 0;
        deliver(
            &fake.pane,
            &fake.hc,
            &fake.notice,
            Duration::ZERO,
            &AtomicBool::new(false),
            |_| {
                looks += 1;
                false
            },
        );
        assert_eq!(looks, 1);
        assert_eq!(fake.sent(), "");
    }

    /// Quitting riffnav drops the delivery: a notice still waiting on a busy
    /// agent must not be typed once that agent comes free.
    #[test]
    fn a_stopped_delivery_never_types() {
        let fake = Fake::new("stopped", r#""blocked""#);
        let stopped = AtomicBool::new(false);
        let mut seen = Vec::new();
        deliver(
            &fake.pane,
            &fake.hc,
            &fake.notice,
            Duration::ZERO,
            &stopped,
            |p| {
                seen.push(p);
                stopped.store(true, Ordering::Relaxed);
                fake.set("ls.json", &ls(r#""idle""#));
                seen.len() < 5
            },
        );
        assert_eq!(seen, [Progress::Waiting("blocked".into())]);
        assert_eq!(fake.sent(), "");
    }

    #[test]
    fn a_delivery_reports_through_its_channel() {
        let fake = Fake::new("thread", r#""idle""#);
        let delivery = Delivery::start(fake.pane.clone(), fake.hc.clone(), fake.notice.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let last = loop {
            if let Some(p) = delivery.poll() {
                break p;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(last, Progress::Sent(1));
    }
}
