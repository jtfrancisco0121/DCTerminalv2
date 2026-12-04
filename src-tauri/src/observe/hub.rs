//! ADE hub support for the Swarm page (dcv2-010).
//!
//! When a Claude tab's working folder is an ADE hub root, the Swarm page shows the hub: its folder agents, the role
//! runs it delegated, its event log, and where work landed today (journal entries and hub commits). The formats read
//! here are those of ADE hub release [`TESTED_RELEASE`]; `fixtures/hub/toy-hub` pins them.
//!
//! Strictly read-only. Files are opened for reading only; git runs `log` alone, with `--no-optional-locks`; nothing is
//! created, locked or written under the hub or its state folder. Every part may be missing (an events log that was
//! never written is normal): a missing or unreadable part reads as empty, never as an error.

use super::swarm::Severity;
use crate::flight::schema::CapturePolicy;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The ADE hub release whose formats this reader is pinned to.
pub const TESTED_RELEASE: &str = "1.2.0";
/// What the page shows for any other release (or none): parsing still runs, and degrades.
pub const UNTESTED_NOTE: &str = "hub version not tested";
/// Hub events kept per hub, like the per-tab hook ring.
pub const KEPT_EVENTS: usize = 200;
/// A first read starts this far from the end of the events log.
const FIRST_READ: u64 = 256 * 1024;
/// At most this much of the events log is read in one call.
const MAX_READ: u64 = 4 * 1024 * 1024;
/// Shown text is cut to this many characters.
const MAX_TEXT: usize = 500;
/// The newest role runs and hub commits shown.
const ROLE_RUNS: usize = 30;
const COMMITS: usize = 30;

/// A folder agent of the hub: `projects/<name>` runs as agent type `<name>`, `ops/<name>` as `ops-<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubFolder {
    pub folder: String,
    pub name: String,
    pub agent_type: String,
}

/// One finished role run, from `journal/delegations-YYYY-MM.md`. A non-zero exit is critical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleRun {
    pub time: String,
    pub at_ms: Option<i64>,
    pub role: String,
    pub folder: String,
    pub provider: String,
    pub model: String,
    pub exit: i64,
    pub secs: Option<u64>,
    pub severity: Severity,
}

/// Where work landed today: a journal entry or a hub commit. Both are "writes out".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrailItem {
    /// `journal` or `commit`.
    pub kind: String,
    pub at_ms: i64,
    /// The journal entry's folder.
    pub folder: Option<String>,
    /// The commit's short hash.
    pub sha: Option<String>,
    /// The entry's text or the commit's subject; None when the capture policy hides it.
    pub text: Option<String>,
}

/// One line of the hub's `events.jsonl`. `lane` is the log filter it belongs to: `you` (from the main session),
/// `writes` (a push or a contract), `agents` (anything else). An unknown kind reads as info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubEvent {
    pub seq: u64,
    pub time: String,
    pub at_ms: Option<i64>,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub severity: Severity,
    pub lane: String,
    /// The event's text; None when the capture policy hides it.
    pub text: Option<String>,
    /// The repo's folder name (never a full path) and branch, when the event names them.
    pub repo: Option<String>,
    pub branch: Option<String>,
}

/// Everything the Swarm page shows for a hub.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubView {
    pub name: String,
    /// `.ade/template.json` `release`.
    pub release: Option<String>,
    /// The release is [`TESTED_RELEASE`].
    pub tested: bool,
    /// [`UNTESTED_NOTE`] when not tested.
    pub version_note: Option<String>,
    /// The tab's capture policy: journal, event and commit text follow it.
    pub policy: CapturePolicy,
    pub folders: Vec<HubFolder>,
    pub role_runs: Vec<RoleRun>,
    pub trail: Vec<TrailItem>,
    pub events: Vec<HubEvent>,
    /// The events log exists (it often does not, which is normal).
    pub events_found: bool,
}

/// The answer of `hub_tab`: the hub when the tab's folder is a hub root, else None.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubTab {
    pub hub: Option<HubView>,
}

/// The incremental reader of one hub's events log: it remembers the file's inode and how far it read, so each call
/// reads only the new lines, follows a rotation to `events.jsonl.1`, and keeps the last [`KEPT_EVENTS`] events.
#[derive(Debug, Default)]
pub struct EventTail {
    inode: Option<u64>,
    offset: u64,
    next_seq: u64,
    found: bool,
    events: VecDeque<HubEvent>,
}

/// The folder is an ADE hub root: it has `hub.conf`, `bin/sessions` and `.ade/rules.md`.
pub fn hub_root(cwd: &Path) -> Option<PathBuf> {
    if cwd.as_os_str().is_empty() {
        return None;
    }
    ["hub.conf", "bin/sessions", ".ade/rules.md"]
        .iter()
        .all(|mark| cwd.join(mark).is_file())
        .then(|| cwd.to_path_buf())
}

/// A name that is one plain folder name (what a state folder may be called).
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A literal `KEY=value` of `hub.conf` (an optional `export`, quotes stripped); anything with an expansion is not
/// literal and is ignored, since the reader never runs the file.
fn conf_value(root: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(root.join("hub.conf")).ok()?;
    text.lines().rev().find_map(|line| {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let value = line.strip_prefix(key)?.strip_prefix('=')?.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        Some(value.to_string())
    })
}

/// `HUB_NAME` from `hub.conf` when it is one plain folder name, else the hub folder's name.
pub fn hub_name(root: &Path) -> String {
    conf_value(root, "HUB_NAME")
        .filter(|name| plain_name(name))
        .unwrap_or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

/// The hub's state folder: `agent_state` (the `AGENT_STATE` variable) when set, else `<home>/.agent-hub/<hub name>`.
pub fn state_dir(root: &Path, agent_state: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = agent_state.filter(|d| !d.trim().is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let name = hub_name(root);
    if !plain_name(&name) {
        return None;
    }
    home.map(|home| home.join(".agent-hub").join(name))
}

/// The hub's folders: `projects/*` then `ops/*`, each sorted by name.
pub fn list_folders(root: &Path) -> Vec<HubFolder> {
    let mut out = Vec::new();
    for (parent, prefix) in [("projects", ""), ("ops", "ops-")] {
        let Ok(entries) = std::fs::read_dir(root.join(parent)) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.') && plain_name(n))
            .collect();
        names.sort();
        out.extend(names.into_iter().map(|name| HubFolder {
            folder: format!("{parent}/{name}"),
            agent_type: format!("{prefix}{name}"),
            name,
        }));
    }
    out
}

/// `2026-01-15T08:00:00Z` as milliseconds.
fn utc_ms(time: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// One delegations line, or None when it is not one.
pub fn parse_role_run(line: &str) -> Option<RoleRun> {
    let mut words = line.trim().strip_prefix("- ")?.split_whitespace();
    let time = words.next()?.to_string();
    let fields: HashMap<&str, &str> = words.filter_map(|w| w.split_once('=')).collect();
    let field = |key: &str| fields.get(key).map(|v| v.to_string()).unwrap_or_default();
    let role = field("role");
    if role.is_empty() {
        return None;
    }
    let exit: i64 = fields.get("exit")?.parse().ok()?;
    Some(RoleRun {
        at_ms: utc_ms(&time),
        time,
        role,
        folder: field("folder"),
        provider: field("provider"),
        model: field("model"),
        exit,
        secs: fields.get("secs").and_then(|s| s.parse().ok()),
        severity: if exit == 0 {
            Severity::Passed
        } else {
            Severity::Critical
        },
    })
}

/// This month's role runs (UTC), the newest [`ROLE_RUNS`], oldest first.
pub fn role_runs(root: &Path, now: DateTime<Utc>) -> Vec<RoleRun> {
    let file = root.join("journal").join(format!(
        "delegations-{:04}-{:02}.md",
        now.year(),
        now.month()
    ));
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let runs: Vec<RoleRun> = text.lines().filter_map(parse_role_run).collect();
    let skip = runs.len().saturating_sub(ROLE_RUNS);
    runs.into_iter().skip(skip).collect()
}

/// Today's journal entries (`## HH:MM UTC · <folder>` and the lines under it), as (ms, folder, text).
fn journal_entries(root: &Path, day: NaiveDate) -> Vec<(i64, String, String)> {
    let file = root
        .join("journal")
        .join(format!("{}.md", day.format("%Y-%m-%d")));
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let mut out: Vec<(i64, String, Vec<&str>)> = Vec::new();
    for line in text.lines() {
        let head = line
            .strip_prefix("## ")
            .and_then(|rest| rest.split_once(" UTC · "))
            .and_then(|(hhmm, folder)| {
                let time = chrono::NaiveTime::parse_from_str(hhmm.trim(), "%H:%M").ok()?;
                Some((
                    Utc.from_utc_datetime(&day.and_time(time))
                        .timestamp_millis(),
                    folder.trim(),
                ))
            });
        match head {
            Some((ms, folder)) => out.push((ms, folder.to_string(), Vec::new())),
            None => {
                if let Some(last) = out.last_mut() {
                    last.2.push(line);
                }
            }
        }
    }
    out.into_iter()
        .map(|(ms, folder, lines)| (ms, folder, lines.join("\n").trim().to_string()))
        .collect()
}

/// Today's hub commits as (ms, short hash, subject), newest first. Only when the hub itself is a git repo (git never
/// looks above it), and with `log` alone: no lock, no index refresh, no prompt.
fn hub_commits(root: &Path, day: NaiveDate) -> Vec<(i64, String, String)> {
    if std::fs::symlink_metadata(root.join(".git")).is_err() {
        return Vec::new();
    }
    let start = Utc.from_utc_datetime(&day.and_hms_opt(0, 0, 0).expect("midnight"));
    let end = start + chrono::Duration::days(1);
    let mut cmd = std::process::Command::new("git");
    cmd.arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args([
            "log",
            "--no-color",
            &format!("--max-count={COMMITS}"),
            &format!("--since=@{}", start.timestamp()),
            &format!("--until=@{}", end.timestamp() - 1),
            "--format=%h%x1f%ct%x1f%s",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(parent) = root.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\u{1f}');
            let sha = parts.next()?.to_string();
            let secs: i64 = parts.next()?.parse().ok()?;
            Some((
                secs * 1000,
                sha,
                parts.next().unwrap_or_default().to_string(),
            ))
        })
        .collect()
}

/// What `text` shows under `policy`: as is under `full`, secret-redacted under `redacted`, nothing otherwise.
fn shown(text: &str, policy: CapturePolicy) -> Option<String> {
    let text: String = if text.chars().count() > MAX_TEXT {
        text.chars().take(MAX_TEXT - 1).chain(['…']).collect()
    } else {
        text.to_string()
    };
    match policy {
        CapturePolicy::Full => Some(text),
        CapturePolicy::Redacted => Some(crate::flight::redact::redact(&text).0),
        CapturePolicy::Metadata | CapturePolicy::Off => None,
    }
}

/// The severity and log lane of an event kind (ADE hub 1.2.0 kinds; any other kind is info, from its sender).
fn classify(from: &str, kind: &str) -> (Severity, &'static str) {
    let severity = match kind {
        "pushed" => Severity::Passed,
        "quiet" => Severity::Warning,
        _ => Severity::Info,
    };
    let lane = if matches!(kind, "pushed" | "contract") {
        "writes"
    } else if from == "main" {
        "you"
    } else {
        "agents"
    };
    (severity, lane)
}

/// One events line, or None when it is not a JSON object.
fn parse_event(line: &str, seq: u64) -> Option<HubEvent> {
    let value: Value = serde_json::from_str(line).ok()?;
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
    let from = text("from").unwrap_or_default();
    let kind = text("kind").unwrap_or_default();
    let time = text("time").unwrap_or_default();
    let (severity, lane) = classify(&from, &kind);
    Some(HubEvent {
        seq,
        at_ms: utc_ms(&time),
        time,
        to: text("to").unwrap_or_default(),
        severity,
        lane: lane.to_string(),
        text: text("text"),
        repo: text("repo").map(|r| {
            Path::new(&r)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(r)
        }),
        branch: text("branch"),
        from,
        kind,
    })
}

/// The file's inode and length (the inode is 0 where the platform has none: rotation is then seen as a shrink).
fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    Some((inode, meta.len()))
}

impl EventTail {
    /// Reads what is new in `<state>/events.jsonl` (and the rest of a log that rotated away).
    pub fn read(&mut self, state: &Path) {
        let log = state.join("events.jsonl");
        let now = file_id(&log);
        self.found = now.is_some();
        match (self.inode, now) {
            (Some(old), Some((inode, len))) if old == inode => {
                if len < self.offset {
                    self.offset = 0; // truncated in place
                }
                self.read_from(&log, false);
            }
            (Some(old), now) => {
                // Rotated (or removed): the old log's rest first, when it is the file now at `.1`.
                let rotated = state.join("events.jsonl.1");
                if file_id(&rotated).is_some_and(|(inode, _)| inode == old) {
                    self.read_from(&rotated, false);
                }
                self.offset = 0;
                self.inode = now.map(|(inode, _)| inode);
                if now.is_some() {
                    self.read_from(&log, false);
                }
            }
            (None, Some((inode, len))) => {
                self.inode = Some(inode);
                self.offset = len.saturating_sub(FIRST_READ);
                self.read_from(&log, self.offset > 0);
            }
            (None, None) => {}
        }
    }

    /// Reads complete lines from `self.offset` on and moves past them. `mid`: the offset may be inside a line,
    /// whose rest is skipped.
    fn read_from(&mut self, path: &Path, mid: bool) {
        let Ok(mut file) = std::fs::File::open(path) else {
            return;
        };
        let start = if mid { self.offset - 1 } else { self.offset };
        if file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.take(MAX_READ).read_to_end(&mut bytes).is_err() {
            return;
        }
        let Some(end) = bytes.iter().rposition(|b| *b == b'\n') else {
            return;
        };
        let mut chunk = &bytes[..=end];
        if mid {
            // The byte before the offset: a newline means the offset starts a line.
            let skip = chunk.iter().position(|b| *b == b'\n').unwrap_or(0);
            chunk = &chunk[skip + 1..];
        }
        self.offset = start + end as u64 + 1;
        for line in String::from_utf8_lossy(chunk).lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(event) = parse_event(line, self.next_seq + 1) {
                self.next_seq += 1;
                self.events.push_back(event);
                if self.events.len() > KEPT_EVENTS {
                    self.events.pop_front();
                }
            }
        }
    }

    pub fn events(&self) -> &VecDeque<HubEvent> {
        &self.events
    }

    /// The events log was there at the last read.
    pub fn found(&self) -> bool {
        self.found
    }
}

/// `.ade/template.json` `release`, when the file is JSON with a string release.
fn release(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join(".ade/template.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value["release"].as_str().map(str::to_string)
}

/// The whole hub view, read now. `tail` keeps the events log's read position between calls.
pub fn read_hub(
    root: &Path,
    state: Option<&Path>,
    tail: &mut EventTail,
    policy: CapturePolicy,
    now: DateTime<Utc>,
) -> HubView {
    let day = now.date_naive();
    let release = release(root);
    let tested = release.as_deref() == Some(TESTED_RELEASE);
    let mut trail: Vec<TrailItem> = journal_entries(root, day)
        .into_iter()
        .map(|(at_ms, folder, text)| TrailItem {
            kind: "journal".into(),
            at_ms,
            folder: Some(folder),
            sha: None,
            text: shown(&text, policy),
        })
        .chain(
            hub_commits(root, day)
                .into_iter()
                .map(|(at_ms, sha, subject)| TrailItem {
                    kind: "commit".into(),
                    at_ms,
                    folder: None,
                    sha: Some(sha),
                    text: shown(&subject, policy),
                }),
        )
        .collect();
    trail.sort_by_key(|t| t.at_ms);
    if let Some(state) = state {
        tail.read(state);
    }
    let events = tail
        .events()
        .iter()
        .map(|e| HubEvent {
            text: e.text.as_deref().and_then(|t| shown(t, policy)),
            ..e.clone()
        })
        .collect();
    HubView {
        name: hub_name(root),
        version_note: (!tested).then(|| UNTESTED_NOTE.to_string()),
        release,
        tested,
        policy,
        folders: list_folders(root),
        role_runs: role_runs(root, now),
        trail,
        events,
        events_found: state.is_some() && tail.found(),
    }
}

/// The open hubs' event readers, by hub root. Read only while a Swarm page asks.
#[derive(Default)]
pub struct HubState {
    tails: Mutex<HashMap<PathBuf, EventTail>>,
}

/// The tab's hub view (dcv2-010): `hub` is None unless the tab's working folder is an ADE hub root. Journal, event
/// and commit text follow the capture policy of the tab's Claude account (`metadata` when it has none).
#[tauri::command]
pub async fn hub_tab(app: tauri::AppHandle, tab_id: String) -> Result<HubTab, String> {
    use tauri::Manager;
    tauri::async_runtime::spawn_blocking(move || {
        let tab = {
            let state = app.state::<Mutex<crate::store::StateStore>>();
            let state = state.lock().map_err(|e| e.to_string())?;
            state.tab_by_id(&tab_id).cloned()
        }
        .ok_or_else(|| format!("unknown tab: {tab_id}"))?;
        let Some(root) = hub_root(Path::new(&tab.cwd)) else {
            return Ok(HubTab { hub: None });
        };
        let policy = {
            let settings = app.state::<Mutex<crate::store::SettingsStore>>();
            let settings = settings.lock().map_err(|e| e.to_string())?;
            tab.claude_config_dir
                .as_deref()
                .and_then(|dir| crate::flight::host::account_for_dir(settings.claude(), dir))
                .map(|account| account.capture_policy)
                .unwrap_or(CapturePolicy::Metadata)
        };
        let agent_state = std::env::var("AGENT_STATE").ok();
        let home = crate::provider::claude_config::home_dir();
        let state = state_dir(&root, agent_state.as_deref(), home.as_deref());
        let hubs = app.state::<HubState>();
        let mut tails = hubs.tails.lock().map_err(|e| e.to_string())?;
        let tail = tails.entry(root.clone()).or_default();
        Ok(HubTab {
            hub: Some(read_hub(&root, state.as_deref(), tail, policy, Utc::now())),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::process::Command;

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/hub/toy-hub")
    }

    /// Midday of the fixture's "today".
    fn day() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap()
    }

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
    }

    /// A copy of the fixture hub (tests that change files never touch the checked-in one).
    fn copy_fixture(tmp: &TempDir, name: &str) -> PathBuf {
        let root = tmp.join(name);
        copy_dir(&fixture(), &root);
        root
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    /// A git repo at `root` with one commit per (subject, UTC date) pair, made with a toy identity.
    fn commit_all(root: &Path, commits: &[(&str, &str)]) {
        let git = |args: &[&str], date: Option<&str>| {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(root).args([
                "-c",
                "user.name=toy",
                "-c",
                "user.email=toy@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ]);
            if let Some(date) = date {
                cmd.env("GIT_AUTHOR_DATE", date)
                    .env("GIT_COMMITTER_DATE", date);
            }
            let status = cmd
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"], None);
        for (subject, date) in commits {
            append(&root.join("trail.txt"), &format!("{subject}\n"));
            git(&["add", "-A"], None);
            git(&["commit", "-q", "-m", subject], Some(date));
        }
    }

    fn texts(view: &HubView) -> Vec<Option<String>> {
        view.trail
            .iter()
            .map(|t| t.text.clone())
            .chain(view.events.iter().map(|e| e.text.clone()))
            .collect()
    }

    #[test]
    fn hub_detected_from_tab_cwd() {
        assert_eq!(hub_root(&fixture()), Some(fixture()));
        // A folder inside the hub is not its root.
        assert_eq!(hub_root(&fixture().join("projects/alpha")), None);
        assert_eq!(hub_root(Path::new("")), None);
        let tmp = TempDir::new("hub_detect");
        for mark in ["hub.conf", "bin/sessions", ".ade/rules.md"] {
            let root = copy_fixture(&tmp, &mark.replace(['/', '.'], "_"));
            std::fs::remove_file(root.join(mark)).unwrap();
            assert_eq!(hub_root(&root), None, "without {mark}");
        }
    }

    #[test]
    fn hub_state_dir_resolution() {
        let home = Path::new("/home/toy");
        // AGENT_STATE wins.
        assert_eq!(
            state_dir(&fixture(), Some("/elsewhere/state"), Some(home)),
            Some(PathBuf::from("/elsewhere/state"))
        );
        // Else ~/.agent-hub/<HUB_NAME> (quoted in the fixture); an empty AGENT_STATE is unset.
        assert_eq!(hub_name(&fixture()), "toy-hub");
        for agent_state in [None, Some(""), Some("  ")] {
            assert_eq!(
                state_dir(&fixture(), agent_state, Some(home)),
                Some(home.join(".agent-hub/toy-hub"))
            );
        }
        // No HUB_NAME: the hub folder's name.
        let tmp = TempDir::new("hub_state");
        let plain = copy_fixture(&tmp, "plain-hub");
        std::fs::write(plain.join("hub.conf"), "# no name here\nOTHER=1\n").unwrap();
        assert_eq!(
            state_dir(&plain, None, Some(home)),
            Some(home.join(".agent-hub/plain-hub"))
        );
        // A HUB_NAME that is not one plain folder name is ignored.
        for bad in ["../escape", "a/b", "$(whoami)", ""] {
            std::fs::write(plain.join("hub.conf"), format!("HUB_NAME={bad}\n")).unwrap();
            assert_eq!(hub_name(&plain), "plain-hub", "HUB_NAME={bad}");
        }
        // No AGENT_STATE and no home: no state folder.
        assert_eq!(state_dir(&fixture(), None, None), None);
    }

    #[test]
    fn hub_folder_lane_lists_folders() {
        let folders = list_folders(&fixture());
        let got: Vec<(&str, &str, &str)> = folders
            .iter()
            .map(|f| (f.folder.as_str(), f.name.as_str(), f.agent_type.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("projects/alpha", "alpha", "alpha"),
                ("projects/beta", "beta", "beta"),
                ("ops/gamma", "gamma", "ops-gamma"),
            ]
        );
        // Files and hidden folders are not folders.
        let tmp = TempDir::new("hub_folders");
        let root = copy_fixture(&tmp, "hub");
        std::fs::write(root.join("projects/README.md"), "x").unwrap();
        std::fs::create_dir_all(root.join("projects/.cache")).unwrap();
        assert_eq!(list_folders(&root).len(), 3);
    }

    #[test]
    fn hub_role_runs_from_delegations_journal() {
        let runs = role_runs(&fixture(), day());
        let got: Vec<(&str, &str, i64, Severity)> = runs
            .iter()
            .map(|r| (r.role.as_str(), r.folder.as_str(), r.exit, r.severity))
            .collect();
        assert_eq!(
            got,
            vec![
                ("reviewer", "projects/alpha", 0, Severity::Passed),
                ("researcher", "projects/beta", 1, Severity::Critical),
                ("tester", "ops/gamma", 0, Severity::Passed),
            ]
        );
        assert_eq!(runs[0].model, "toy-large");
        assert_eq!(runs[0].provider, "toyai");
        assert_eq!(runs[0].secs, Some(42));
        assert_eq!(
            runs[0].at_ms,
            Some(
                Utc.with_ymd_and_hms(2026, 1, 15, 8, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
        // Another month reads its own file (missing here).
        let february = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
        assert!(role_runs(&fixture(), february).is_empty());
        // A line without a numeric exit is not a run; a negative exit (a signal) is critical.
        assert_eq!(
            parse_role_run("- 2026-01-15T08:00:00Z role=r folder=f exit=x"),
            None
        );
        assert_eq!(
            parse_role_run("- 2026-01-15T08:00:00Z folder=f exit=0"),
            None
        );
        assert_eq!(parse_role_run("just text"), None);
        let killed = parse_role_run("- 2026-01-15T08:00:00Z role=r folder=f exit=-9").unwrap();
        assert_eq!(killed.severity, Severity::Critical);
        assert_eq!((killed.provider.as_str(), killed.secs), ("", None));
    }

    #[test]
    fn hub_events_jsonl_read_only_tail() {
        let tmp = TempDir::new("hub_tail");
        let state = tmp.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let log = state.join("events.jsonl");
        let mut tail = EventTail::default();

        // A missing log is normal: nothing, no error.
        tail.read(&state);
        assert!(tail.events().is_empty());
        assert!(!tail.found());

        std::fs::copy(fixture().join("state/events.jsonl"), &log).unwrap();
        tail.read(&state);
        assert!(tail.found());
        let got: Vec<(&str, Severity, &str)> = tail
            .events()
            .iter()
            .map(|e| (e.kind.as_str(), e.severity, e.lane.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("note", Severity::Info, "you"),
                ("pushed", Severity::Passed, "writes"),
                ("idle", Severity::Info, "agents"),
                ("quiet", Severity::Warning, "agents"),
                // An unknown kind becomes info; the broken line after it is skipped.
                ("sparkle", Severity::Info, "agents"),
                ("ended", Severity::Info, "agents"),
            ]
        );
        let pushed = &tail.events()[1];
        assert_eq!(pushed.repo.as_deref(), Some("widgets"));
        assert_eq!(pushed.branch.as_deref(), Some("toy/widget"));
        assert!(pushed.at_ms.is_some());

        let line = |time: &str, text: &str| {
            format!(
                r#"{{"time":"{time}","from":"projects/alpha","to":"main","kind":"note","text":"{text}"}}"#
            )
        };
        // Only the new lines next time; a partial last line waits for its end.
        let two = line("2026-01-15T12:01:00Z", "two");
        let (head, rest) = two.split_at(20);
        append(
            &log,
            &format!("{}\n{head}", line("2026-01-15T12:00:00Z", "one")),
        );
        tail.read(&state);
        assert_eq!(tail.events().len(), 7);
        append(&log, &format!("{rest}\n"));
        tail.read(&state);
        let last: Vec<&str> = tail
            .events()
            .iter()
            .rev()
            .take(2)
            .map(|e| e.text.as_deref().unwrap())
            .collect();
        assert_eq!(last, vec!["two", "one"]);

        // Rotation: the old log's rest (written before the move) comes first, then the new log from its start.
        append(
            &log,
            &format!("{}\n", line("2026-01-15T12:02:00Z", "three")),
        );
        std::fs::rename(&log, state.join("events.jsonl.1")).unwrap();
        std::fs::write(&log, format!("{}\n", line("2026-01-15T12:03:00Z", "four"))).unwrap();
        tail.read(&state);
        let last: Vec<&str> = tail
            .events()
            .iter()
            .rev()
            .take(2)
            .map(|e| e.text.as_deref().unwrap())
            .collect();
        assert_eq!(last, vec!["four", "three"]);
        // Nothing new: nothing added; seq only grows.
        let count = tail.events().len();
        tail.read(&state);
        assert_eq!(tail.events().len(), count);
        let seqs: Vec<u64> = tail.events().iter().map(|e| e.seq).collect();
        assert!(seqs.windows(2).all(|w| w[0] < w[1]));

        // A log that vanished after being read is normal again.
        std::fs::remove_file(&log).unwrap();
        tail.read(&state);
        assert!(!tail.found());

        // A large log: the first read starts near its end and keeps the last KEPT_EVENTS.
        let big_state = tmp.join("big");
        std::fs::create_dir_all(&big_state).unwrap();
        let mut big = String::new();
        let mut n = 0;
        while big.len() < 2 * FIRST_READ as usize {
            big.push_str(&line("2026-01-15T12:00:00Z", &format!("n{n}")));
            big.push('\n');
            n += 1;
        }
        std::fs::write(big_state.join("events.jsonl"), &big).unwrap();
        let mut fresh = EventTail::default();
        fresh.read(&big_state);
        assert_eq!(fresh.events().len(), KEPT_EVENTS);
        let newest = format!("n{}", n - 1);
        assert_eq!(
            fresh.events().back().unwrap().text.as_deref(),
            Some(newest.as_str())
        );
    }

    #[test]
    fn hub_trail_from_journal_and_git() {
        let tmp = TempDir::new("hub_trail");
        let root = copy_fixture(&tmp, "hub");
        commit_all(
            &root,
            &[
                ("toy: yesterday's notes", "2026-01-14T15:00:00Z"),
                ("toy: widget notes", "2026-01-15T09:30:00Z"),
            ],
        );
        let view = read_hub(
            &root,
            None,
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        let got: Vec<(&str, Option<&str>, Option<&str>)> = view
            .trail
            .iter()
            .map(|t| (t.kind.as_str(), t.folder.as_deref(), t.text.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    "journal",
                    Some("projects/alpha"),
                    Some("Started the widget story on a branch.")
                ),
                ("commit", None, Some("toy: widget notes")),
                (
                    "journal",
                    Some("ops/gamma"),
                    Some("Checked the toy backup; all green.\nSecond line of the same entry.")
                ),
                (
                    "journal",
                    Some("projects/beta"),
                    Some("Gadget review done; waiting on the owner.")
                ),
            ]
        );
        let commit = &view.trail[1];
        assert!(commit.sha.as_deref().is_some_and(|s| s.len() >= 7));
        assert_eq!(
            commit.at_ms,
            Utc.with_ymd_and_hms(2026, 1, 15, 9, 30, 0)
                .unwrap()
                .timestamp_millis()
        );
        // A hub that is not a git repo has journal entries only (git never looks above the hub).
        let plain = copy_fixture(&tmp, "plain");
        let view = read_hub(
            &plain,
            None,
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert!(view.trail.iter().all(|t| t.kind == "journal"));
        assert_eq!(view.trail.len(), 3);
    }

    #[test]
    fn hub_text_follows_capture_policy() {
        let tmp = TempDir::new("hub_policy");
        let root = copy_fixture(&tmp, "hub");
        let state = root.join("state");
        commit_all(&root, &[("toy: widget notes", "2026-01-15T09:30:00Z")]);
        // A credential-shaped URL, built here so no fixture holds one.
        let url = format!("{}://{}:{}@toy.invalid/repo", "https", "toy", "pw12345");
        append(
            &root.join("journal/2026-01-15.md"),
            &format!("\n## 11:50 UTC · projects/alpha\nCloned {url}\n"),
        );
        append(
            &state.join("events.jsonl"),
            &format!(
                r#"{{"time":"2026-01-15T11:50:00Z","from":"main","to":"all","kind":"note","text":"see {url}"}}"#
            ),
        );
        append(&state.join("events.jsonl"), "\n");

        let full = read_hub(
            &root,
            Some(&state),
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert_eq!(full.policy, CapturePolicy::Full);
        assert!(texts(&full).iter().all(Option::is_some));
        assert!(texts(&full).iter().flatten().any(|t| t.contains(&url)));

        let redacted = read_hub(
            &root,
            Some(&state),
            &mut EventTail::default(),
            CapturePolicy::Redacted,
            day(),
        );
        let shown: Vec<String> = texts(&redacted).into_iter().flatten().collect();
        assert_eq!(shown.len(), texts(&full).len());
        assert!(shown.iter().all(|t| !t.contains("pw12345")));
        assert_eq!(shown.iter().filter(|t| t.contains("[redacted:")).count(), 2);
        assert!(shown
            .iter()
            .any(|t| t == "Started the widget story on a branch."));

        for policy in [CapturePolicy::Metadata, CapturePolicy::Off] {
            let view = read_hub(
                &root,
                Some(&state),
                &mut EventTail::default(),
                policy,
                day(),
            );
            assert!(texts(&view).iter().all(Option::is_none), "{policy:?}");
            // The metadata stays: who, when, which kind.
            assert_eq!(view.events.len(), full.events.len());
            assert_eq!(view.trail.len(), full.trail.len());
            assert!(view.trail.iter().any(|t| t.sha.is_some()));
        }
    }

    /// Every path under `dir` with its bytes and modification time.
    fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, Option<std::time::SystemTime>)> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(next) = stack.pop() {
            for entry in std::fs::read_dir(&next).unwrap() {
                let entry = entry.unwrap();
                let meta = entry.metadata().unwrap();
                let bytes = if meta.is_dir() {
                    stack.push(entry.path());
                    Vec::new()
                } else {
                    std::fs::read(entry.path()).unwrap()
                };
                out.push((entry.path(), bytes, meta.modified().ok()));
            }
        }
        out.sort();
        out
    }

    fn set_readonly(dir: &Path, readonly: bool) {
        let mut paths = vec![dir.to_path_buf()];
        let mut stack = vec![dir.to_path_buf()];
        while let Some(next) = stack.pop() {
            for entry in std::fs::read_dir(&next).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    stack.push(entry.path());
                }
                paths.push(entry.path());
            }
        }
        // Directories last when locking (so the walk can finish), first when unlocking.
        if readonly {
            paths.reverse();
        }
        for path in paths {
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(readonly);
            std::fs::set_permissions(&path, perms).unwrap();
        }
    }

    #[test]
    fn hub_reads_never_write() {
        let tmp = TempDir::new("hub_readonly");
        let root = copy_fixture(&tmp, "hub");
        commit_all(&root, &[("toy: widget notes", "2026-01-15T09:30:00Z")]);
        let state = root.join("state");
        let before = snapshot(&root);
        set_readonly(&root, true);
        let mut tail = EventTail::default();
        let first = read_hub(&root, Some(&state), &mut tail, CapturePolicy::Full, day());
        let second = read_hub(&root, Some(&state), &mut tail, CapturePolicy::Full, day());
        set_readonly(&root, false);
        assert_eq!(
            snapshot(&root),
            before,
            "the hub (and its git repo) is unchanged"
        );
        // A read-only hub reads in full.
        assert_eq!(first.events.len(), 6);
        assert_eq!(second.events.len(), 6);
        assert_eq!(first.trail.len(), 4);
        assert_eq!(first.role_runs.len(), 3);
        assert_eq!(first.folders.len(), 3);
    }

    #[test]
    fn hub_missing_parts_degrade() {
        let tmp = TempDir::new("hub_missing");
        let root = tmp.join("bare-hub");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join(".ade")).unwrap();
        std::fs::write(root.join("hub.conf"), "").unwrap();
        std::fs::write(root.join("bin/sessions"), "").unwrap();
        std::fs::write(root.join(".ade/rules.md"), "").unwrap();
        assert!(hub_root(&root).is_some());
        let view = read_hub(
            &root,
            Some(&tmp.join("no-state")),
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert_eq!(view.name, "bare-hub");
        assert!(view.folders.is_empty() && view.role_runs.is_empty());
        assert!(view.trail.is_empty() && view.events.is_empty());
        assert!(!view.events_found);
        assert_eq!(view.release, None);
        assert_eq!(view.version_note.as_deref(), Some(UNTESTED_NOTE));

        // Parts of the wrong kind: a folder where a file belongs, binary bytes in the journal.
        std::fs::create_dir_all(root.join("journal/delegations-2026-01.md")).unwrap();
        std::fs::write(root.join("journal/2026-01-15.md"), [0xff, 0xfe, 0x00, b'#']).unwrap();
        std::fs::create_dir_all(root.join(".ade/template.json")).unwrap();
        std::fs::write(root.join("projects"), "not a folder").unwrap();
        let view = read_hub(
            &root,
            None,
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert!(view.folders.is_empty() && view.role_runs.is_empty() && view.trail.is_empty());
    }

    #[test]
    fn hub_template_version_checked() {
        let view = read_hub(
            &fixture(),
            None,
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert_eq!(view.release.as_deref(), Some(TESTED_RELEASE));
        assert!(view.tested);
        assert_eq!(view.version_note, None);

        // A newer release: flagged, and parsing still runs (and degrades on what it does not know).
        let tmp = TempDir::new("hub_version");
        let root = copy_fixture(&tmp, "hub");
        std::fs::write(
            root.join(".ade/template.json"),
            r#"{"release":"1.3.0","extra":{"x":1}}"#,
        )
        .unwrap();
        append(
            &root.join("journal/delegations-2026-01.md"),
            "- 2026-01-15T11:00:00Z role=r2 folder=projects/alpha newfield=1 exit=0\n",
        );
        append(
            &root.join("state/events.jsonl"),
            "{\"time\":5,\"kind\":[\"odd\"],\"text\":{}}\n",
        );
        let state = root.join("state");
        let view = read_hub(
            &root,
            Some(&state),
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert_eq!(view.release.as_deref(), Some("1.3.0"));
        assert!(!view.tested);
        assert_eq!(view.version_note.as_deref(), Some(UNTESTED_NOTE));
        assert_eq!(view.folders.len(), 3);
        assert_eq!(view.role_runs.len(), 4);
        assert_eq!(view.trail.len(), 3);
        let odd = view.events.last().unwrap();
        assert_eq!(
            (odd.kind.as_str(), odd.severity, odd.at_ms),
            ("", Severity::Info, None)
        );

        // A template that is not JSON: no release, flagged.
        std::fs::write(root.join(".ade/template.json"), "release = 1.2.0").unwrap();
        let view = read_hub(
            &root,
            None,
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert_eq!(view.release, None);
        assert_eq!(view.version_note.as_deref(), Some(UNTESTED_NOTE));
    }
}
