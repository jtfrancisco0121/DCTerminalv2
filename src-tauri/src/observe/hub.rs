//! ADE hub support for the Swarm page (dcv2-010).
//!
//! When a Claude tab's working folder is an ADE hub root, the Swarm page shows the hub: its folder agents, the role
//! runs it delegated, its event log, and where work landed today (journal entries and hub commits). The formats read
//! here are those of ADE hub release [`TESTED_RELEASE`]; `fixtures/hub/toy-hub` pins them.
//!
//! Strictly read-only, and never runs anything: hub commits come from the hub repo's reflog (`.git/logs/HEAD`), read
//! as a file, so no git process (and none of the hub's git config) is involved. Every file is read only when it is a
//! regular file (never a symlink, FIFO or device), opened non-blocking, and read with a size cap. Nothing is created,
//! locked or written under the hub or its state folder. Every part may be missing (an events log that was never
//! written is normal): a missing or unreadable part reads as empty, never as an error.
//!
//! Only text follows the capture policy; every other field is metadata and must look like metadata (a plain name, a
//! hub folder, a known kind, an ISO time, a ref-shaped branch), else it is dropped, so free text never rides along in
//! a metadata field.

use super::swarm::Severity;
use crate::flight::schema::CapturePolicy;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The ADE hub release whose formats this reader is pinned to.
pub const TESTED_RELEASE: &str = "1.2.0";
/// What the page shows for any other release (or none): parsing still runs, and degrades.
pub const UNTESTED_NOTE: &str = "hub version not tested";
/// Hub events kept per hub, like the per-tab hook ring.
pub const KEPT_EVENTS: usize = 200;
/// A first read of the events log starts this far from its end.
const FIRST_READ: u64 = 256 * 1024;
/// At most this much of any file is read in one call (the newest part of a journal or log).
const MAX_READ: u64 = 1024 * 1024;
/// Shown text is cut to this many characters (after redaction).
const MAX_TEXT: usize = 500;
/// A metadata field longer than this is dropped.
const MAX_FIELD: usize = 100;
/// The newest role runs, hub commits and journal entries shown, and the folders listed.
const ROLE_RUNS: usize = 30;
const COMMITS: usize = 30;
const JOURNAL_ENTRIES: usize = 100;
const MAX_FOLDERS: usize = 200;
/// A hub's event reader is dropped when no Swarm page read it for this long.
const TAIL_IDLE: Duration = Duration::from_secs(10 * 60);
/// The event kinds of ADE hub 1.2.0. Any other kind is shown as none (and reads as info).
const KINDS: &[&str] = &["idle", "ended", "pushed", "contract", "quiet", "note"];

/// A folder agent of the hub: `projects/<name>` runs as agent type `<name>`, `ops/<name>` as `ops-<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubFolder {
    pub folder: String,
    pub name: String,
    pub agent_type: String,
}

/// One finished role run, from `journal/delegations-YYYY-MM.md`. A non-zero exit is critical. Fields that do not
/// look like what they name are None.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleRun {
    pub time: Option<String>,
    pub at_ms: Option<i64>,
    pub role: String,
    pub folder: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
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
    /// The journal entry's folder, when it is a hub folder.
    pub folder: Option<String>,
    /// The commit's short hash.
    pub sha: Option<String>,
    /// The entry's text or the commit's subject; None when the capture policy hides it.
    pub text: Option<String>,
}

/// One line of the hub's `events.jsonl`. `lane` is the log filter it belongs to: `you` (from the main session),
/// `writes` (a push or a contract), `agents` (anything else). An unknown kind reads as info, with `kind` None.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubEvent {
    pub seq: u64,
    pub time: Option<String>,
    pub at_ms: Option<i64>,
    /// `main`, `all` or a hub folder.
    pub from: Option<String>,
    pub to: Option<String>,
    pub kind: Option<String>,
    pub severity: Severity,
    pub lane: String,
    /// The event's text; None when the capture policy hides it.
    pub text: Option<String>,
    /// The repo's folder name (never a path) and the branch, when they look like names.
    pub repo: Option<String>,
    pub branch: Option<String>,
}

/// Everything the Swarm page shows for a hub.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubView {
    pub name: String,
    /// `.ade/template.json` `release`, when it looks like a version.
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

// ---- metadata fields: kept only when they look like what they name ----

/// A name that is one plain folder name (what a state folder may be called).
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FIELD
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn plain(value: &str) -> Option<String> {
    plain_name(value).then(|| value.to_string())
}

/// `projects/<name>` or `ops/<name>`.
fn hub_folder(value: &str) -> Option<String> {
    let (parent, name) = value.split_once('/')?;
    (matches!(parent, "projects" | "ops") && plain_name(name)).then(|| value.to_string())
}

/// An event's sender or target: `main`, `all` or a hub folder.
fn party(value: &str) -> Option<String> {
    if matches!(value, "main" | "all") {
        return Some(value.to_string());
    }
    hub_folder(value)
}

fn known_kind(value: &str) -> Option<String> {
    KINDS.contains(&value).then(|| value.to_string())
}

/// An ISO 8601 / RFC 3339 time.
fn iso_time(value: &str) -> Option<String> {
    (value.len() <= 40 && DateTime::parse_from_rfc3339(value).is_ok()).then(|| value.to_string())
}

/// A ref-shaped value (a branch, a model id): ref-safe characters only, no `..`, no leading `-` or `/`.
fn ref_shaped(value: &str) -> Option<String> {
    let ok = !value.is_empty()
        && value.len() <= MAX_FIELD
        && !value.starts_with(['-', '/'])
        && !value.ends_with('/')
        && !value.contains("..")
        && !value.contains("//")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    ok.then(|| value.to_string())
}

/// A version like `1.2.0`.
fn version(value: &str) -> Option<String> {
    let ok = !value.is_empty()
        && value.len() <= 32
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    ok.then(|| value.to_string())
}

// ---- reading files: regular files only, non-blocking, capped ----

/// `path` opened for reading when it is a regular file: never a symlink, FIFO or device (checked before the open and
/// again on the opened handle; the open itself never blocks and never follows a final symlink). With its length.
fn open_regular(path: &Path) -> Option<(File, std::fs::Metadata)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    let opened = file.metadata().ok()?;
    opened.file_type().is_file().then_some((file, opened))
}

/// At most [`MAX_READ`] bytes of a regular file: its start, or (`newest`) its end from the first whole line on.
fn read_capped(path: &Path, newest: bool) -> Option<String> {
    let (mut file, meta) = open_regular(path)?;
    let start = if newest {
        meta.len().saturating_sub(MAX_READ)
    } else {
        0
    };
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_READ).read_to_end(&mut bytes).ok()?;
    if start > 0 {
        // The first line may be cut: start after it.
        let from = bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |n| n + 1);
        bytes.drain(..from);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

// ---- the hub's parts ----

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

/// A literal `KEY=value` of `hub.conf` (an optional `export`, quotes stripped); the reader never runs the file.
fn conf_value(root: &Path, key: &str) -> Option<String> {
    let text = read_capped(&root.join("hub.conf"), false)?;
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

/// `HUB_NAME` from `hub.conf` when it is one plain folder name, else the hub folder's name (`hub` when that is not
/// a plain name either).
pub fn hub_name(root: &Path) -> String {
    conf_value(root, "HUB_NAME")
        .filter(|name| plain_name(name))
        .or_else(|| root.file_name().and_then(|n| n.to_str()).and_then(plain))
        .unwrap_or_else(|| "hub".to_string())
}

/// The hub's state folder: `agent_state` (the `AGENT_STATE` variable) when set, else `<home>/.agent-hub/<hub name>`.
pub fn state_dir(root: &Path, agent_state: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = agent_state.filter(|d| !d.trim().is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.map(|home| home.join(".agent-hub").join(hub_name(root)))
}

/// The hub's folders: `projects/*` then `ops/*`, each sorted by name, at most [`MAX_FOLDERS`]. Symlinks are not
/// followed.
pub fn list_folders(root: &Path) -> Vec<HubFolder> {
    let mut out = Vec::new();
    for (parent, prefix) in [("projects", ""), ("ops", "ops-")] {
        let dir = root.join(parent);
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| !n.starts_with('.') && plain_name(n))
            .collect();
        names.sort();
        out.extend(names.into_iter().map(|name| HubFolder {
            folder: format!("{parent}/{name}"),
            agent_type: format!("{prefix}{name}"),
            name,
        }));
    }
    out.truncate(MAX_FOLDERS);
    out
}

/// An RFC 3339 time as milliseconds.
fn utc_ms(time: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// One delegations line, or None when it is not one (no plain role, or no numeric exit).
pub fn parse_role_run(line: &str) -> Option<RoleRun> {
    let mut words = line.trim().strip_prefix("- ")?.split_whitespace();
    let time = iso_time(words.next()?);
    let fields: HashMap<&str, &str> = words.filter_map(|w| w.split_once('=')).collect();
    let role = plain(fields.get("role")?)?;
    let exit: i64 = fields.get("exit")?.parse().ok()?;
    Some(RoleRun {
        at_ms: time.as_deref().and_then(utc_ms),
        time,
        role,
        folder: fields.get("folder").and_then(|f| hub_folder(f)),
        provider: fields.get("provider").and_then(|p| ref_shaped(p)),
        model: fields.get("model").and_then(|m| ref_shaped(m)),
        exit,
        secs: fields.get("secs").and_then(|s| s.parse().ok()),
        severity: if exit == 0 {
            Severity::Passed
        } else {
            Severity::Critical
        },
    })
}

/// dcv2-012: one failed hub gate (a role run that exited non-zero), as the attention detector sees it. `key` names
/// the run (its time, role and folder), so it alerts once; `label` is the role and folder only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateFact {
    pub key: String,
    pub label: String,
}

/// The failed runs among `runs`: any non-zero exit, a signal included. The delegations line has no verdict of its
/// own, so a FAIL verdict and a crash read the same.
pub fn gate_failures(runs: &[RoleRun]) -> Vec<GateFact> {
    runs.iter()
        .filter(|r| r.exit != 0)
        .map(|r| {
            let folder = r.folder.as_deref().unwrap_or("");
            GateFact {
                key: format!("{}:{}:{folder}", r.at_ms.unwrap_or(0), r.role),
                label: match &r.folder {
                    Some(folder) => format!("{} ({folder})", r.role),
                    None => r.role.clone(),
                },
            }
        })
        .collect()
}

/// This month's role runs (UTC), the newest [`ROLE_RUNS`], oldest first.
pub fn role_runs(root: &Path, now: DateTime<Utc>) -> Vec<RoleRun> {
    let file = root.join("journal").join(format!(
        "delegations-{:04}-{:02}.md",
        now.year(),
        now.month()
    ));
    let Some(text) = read_capped(&file, true) else {
        return Vec::new();
    };
    let runs: Vec<RoleRun> = text.lines().filter_map(parse_role_run).collect();
    let skip = runs.len().saturating_sub(ROLE_RUNS);
    runs.into_iter().skip(skip).collect()
}

/// UTC midnight of `day` and of the next day, in seconds.
fn day_bounds(day: NaiveDate) -> (i64, i64) {
    let start = Utc
        .from_utc_datetime(&day.and_hms_opt(0, 0, 0).expect("midnight"))
        .timestamp();
    (start, start + 86_400)
}

/// Today's journal entries (`## HH:MM UTC · <folder>` and the lines under it), the newest [`JOURNAL_ENTRIES`], as
/// (ms, folder, text).
fn journal_entries(root: &Path, day: NaiveDate) -> Vec<(i64, Option<String>, String)> {
    let file = root
        .join("journal")
        .join(format!("{}.md", day.format("%Y-%m-%d")));
    let Some(text) = read_capped(&file, true) else {
        return Vec::new();
    };
    let mut out: Vec<(i64, Option<String>, Vec<&str>)> = Vec::new();
    for line in text.lines() {
        let head = line
            .strip_prefix("## ")
            .and_then(|rest| rest.split_once(" UTC · "))
            .and_then(|(hhmm, folder)| {
                let time = chrono::NaiveTime::parse_from_str(hhmm.trim(), "%H:%M").ok()?;
                Some((
                    Utc.from_utc_datetime(&day.and_time(time))
                        .timestamp_millis(),
                    hub_folder(folder.trim()),
                ))
            });
        match head {
            Some((ms, folder)) => out.push((ms, folder, Vec::new())),
            None => {
                if let Some(last) = out.last_mut() {
                    last.2.push(line);
                }
            }
        }
    }
    let skip = out.len().saturating_sub(JOURNAL_ENTRIES);
    out.into_iter()
        .skip(skip)
        .map(|(ms, folder, lines)| (ms, folder, lines.join("\n").trim().to_string()))
        .collect()
}

/// Today's hub commits as (ms, short hash, subject), from the reflog `.git/logs/HEAD`: lines
/// `<old> <new> <name> <<email>> <unix ts> <tz>\t<message>` whose message is `commit…: <subject>`. The name and email
/// are never read into anything. No git process runs.
fn hub_commits(root: &Path, day: NaiveDate) -> Vec<(i64, String, String)> {
    let Some(text) = read_capped(&root.join(".git/logs/HEAD"), true) else {
        return Vec::new();
    };
    let (start, end) = day_bounds(day);
    let commits: Vec<(i64, String, String)> = text
        .lines()
        .filter_map(|line| {
            let (head, message) = line.split_once('\t')?;
            let new = head.split(' ').nth(1)?;
            let mut back = head.rsplitn(3, ' ');
            let _tz = back.next()?;
            let secs: i64 = back.next()?.parse().ok()?;
            if new.len() < 7 || !new.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            let rest = message.strip_prefix("commit")?;
            if !(rest.starts_with(':') || rest.starts_with(" (")) {
                return None;
            }
            let subject = message.split_once(": ").map_or("", |(_, s)| s);
            (start..end)
                .contains(&secs)
                .then(|| (secs * 1000, new[..7].to_string(), subject.to_string()))
        })
        .collect();
    let skip = commits.len().saturating_sub(COMMITS);
    commits.into_iter().skip(skip).collect()
}

/// What `text` shows under `policy`: as is under `full`, secret-redacted under `redacted`, nothing otherwise. The
/// redaction runs on the whole text before the cut, so a secret across the cut is never half shown.
fn shown(text: &str, policy: CapturePolicy) -> Option<String> {
    let text = match policy {
        CapturePolicy::Full => text.to_string(),
        CapturePolicy::Redacted => crate::flight::redact::redact(text).0,
        CapturePolicy::Metadata | CapturePolicy::Off => return None,
    };
    Some(if text.chars().count() > MAX_TEXT {
        text.chars().take(MAX_TEXT - 1).chain(['…']).collect()
    } else {
        text
    })
}

/// The severity and log lane of an event (ADE hub 1.2.0 kinds; any other kind is info, from its sender).
fn classify(from: Option<&str>, kind: Option<&str>) -> (Severity, &'static str) {
    let severity = match kind {
        Some("pushed") => Severity::Passed,
        Some("quiet") => Severity::Warning,
        _ => Severity::Info,
    };
    let lane = if matches!(kind, Some("pushed" | "contract")) {
        "writes"
    } else if from == Some("main") {
        "you"
    } else {
        "agents"
    };
    (severity, lane)
}

/// One events line, or None when it is not a JSON object. Its text is kept as is (the policy applies when shown);
/// every other field only when it looks like what it names.
fn parse_event(line: &str, seq: u64) -> Option<HubEvent> {
    let value: Value = serde_json::from_str(line).ok()?;
    let object = value.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    let from = text("from").and_then(party);
    let kind = text("kind").and_then(known_kind);
    let time = text("time").and_then(iso_time);
    let (severity, lane) = classify(from.as_deref(), kind.as_deref());
    Some(HubEvent {
        seq,
        at_ms: time.as_deref().and_then(utc_ms),
        time,
        to: text("to").and_then(party),
        severity,
        lane: lane.to_string(),
        text: text("text").map(str::to_string),
        repo: text("repo")
            .and_then(|r| Path::new(r).file_name()?.to_str().map(str::to_string))
            .and_then(|r| plain(&r)),
        branch: text("branch").and_then(ref_shaped),
        from,
        kind,
    })
}

// ---- the events log tail ----

/// Where a hub's events reader stands: the log's inode, the offset read up to, the next event number, and whether
/// the bytes up to the next newline are the rest of a line to skip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cursor {
    inode: Option<u64>,
    offset: u64,
    next_seq: u64,
    skipping: bool,
}

/// What one read of the events log found after a cursor: done without the tail (no lock held), applied after.
#[derive(Debug, Default)]
pub struct TailRead {
    cursor: Cursor,
    events: Vec<HubEvent>,
    found: bool,
}

/// The incremental reader of one hub's events log: it remembers the file's inode and how far it read, so each call
/// reads only the new lines, follows a rotation to `events.jsonl.1`, and keeps the last [`KEPT_EVENTS`] events.
#[derive(Debug, Default)]
pub struct EventTail {
    cursor: Cursor,
    found: bool,
    events: VecDeque<HubEvent>,
}

/// The file's inode (0 where the platform has none: rotation is then seen as a shrink) and length, when it is a
/// regular file.
fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.file_type().is_file())?;
    Some((inode_of(&meta), meta.len()))
}

fn inode_of(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::ino(meta);
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

impl EventTail {
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Reads what is new in `<state>/events.jsonl` after `cursor` (and the rest of a log that rotated away). Touches
    /// no tail, so it runs with no lock held.
    pub fn read_new(state: &Path, cursor: Cursor) -> TailRead {
        let log = state.join("events.jsonl");
        let now = file_id(&log);
        let mut read = TailRead {
            cursor,
            events: Vec::new(),
            found: now.is_some(),
        };
        match (cursor.inode, now) {
            (Some(old), Some((inode, len))) if old == inode => {
                if len < read.cursor.offset {
                    read.cursor.offset = 0; // truncated in place
                    read.cursor.skipping = false;
                }
                read.read_file(&log, inode);
            }
            (Some(old), now) => {
                // Rotated (or removed): the old log's rest first, when it is the file now at `.1`.
                let rotated = state.join("events.jsonl.1");
                if file_id(&rotated).is_some_and(|(inode, _)| inode == old) {
                    read.read_file(&rotated, old);
                }
                read.cursor.offset = 0;
                read.cursor.skipping = false;
                read.cursor.inode = now.map(|(inode, _)| inode);
                if let Some((inode, _)) = now {
                    read.read_file(&log, inode);
                }
            }
            (None, Some((inode, len))) => {
                read.cursor.inode = Some(inode);
                if len > FIRST_READ {
                    // Start at the byte before the window: everything up to its first newline is skipped.
                    read.cursor.offset = len - FIRST_READ - 1;
                    read.cursor.skipping = true;
                }
                read.read_file(&log, inode);
            }
            (None, None) => {}
        }
        read
    }

    /// Applies a read made from `from`. False, and nothing applied, when the tail moved on since (another read of the
    /// same hub applied first): its events are not taken twice.
    pub fn apply(&mut self, from: Cursor, read: TailRead) -> bool {
        if self.cursor != from {
            return false;
        }
        self.cursor = read.cursor;
        self.found = read.found;
        for event in read.events {
            self.events.push_back(event);
            if self.events.len() > KEPT_EVENTS {
                self.events.pop_front();
            }
        }
        true
    }

    /// Reads what is new in `<state>/events.jsonl` and keeps it (tests; the app goes through [`HubState::read`]).
    #[cfg(test)]
    pub fn read(&mut self, state: &Path) {
        let from = self.cursor;
        let read = Self::read_new(state, from);
        self.apply(from, read);
    }

    pub fn events(&self) -> &VecDeque<HubEvent> {
        &self.events
    }

    /// The events log was there at the last read.
    pub fn found(&self) -> bool {
        self.found
    }
}

impl TailRead {
    /// Reads complete lines of `path` (the file with `inode`) from the cursor's offset on, at most [`MAX_READ`] bytes,
    /// and moves past them. A read with no newline at all that filled the cap moves past it too and skips to the next
    /// line, so one huge line never stalls the log.
    fn read_file(&mut self, path: &Path, inode: u64) {
        let Some((mut file, meta)) = open_regular(path) else {
            return;
        };
        if cfg!(unix) && inode_of(&meta) != inode {
            return; // replaced between the check and the open: next time
        }
        let start = self.cursor.offset;
        if file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.take(MAX_READ).read_to_end(&mut bytes).is_err() {
            return;
        }
        let Some(end) = bytes.iter().rposition(|b| *b == b'\n') else {
            if bytes.len() as u64 >= MAX_READ {
                self.cursor.offset = start + bytes.len() as u64;
                self.cursor.skipping = true;
            }
            return;
        };
        let mut chunk = &bytes[..=end];
        if self.cursor.skipping {
            let skip = chunk.iter().position(|b| *b == b'\n').unwrap_or(0);
            chunk = &chunk[skip + 1..];
            self.cursor.skipping = false;
        }
        self.cursor.offset = start + end as u64 + 1;
        for line in String::from_utf8_lossy(chunk).lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(event) = parse_event(line, self.cursor.next_seq + 1) {
                self.cursor.next_seq += 1;
                self.events.push(event);
            }
        }
        // Only the newest are ever kept.
        let skip = self.events.len().saturating_sub(KEPT_EVENTS);
        self.events.drain(..skip);
    }
}

// ---- the view ----

/// `.ade/template.json` `release`, when the file is JSON with a version-shaped release.
fn release(root: &Path) -> Option<String> {
    let text = read_capped(&root.join(".ade/template.json"), false)?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value["release"].as_str().and_then(version)
}

/// The hub view without its events: every file but the events log, read now.
fn read_files(root: &Path, policy: CapturePolicy, now: DateTime<Utc>) -> HubView {
    let day = now.date_naive();
    let release = release(root);
    let tested = release.as_deref() == Some(TESTED_RELEASE);
    let mut trail: Vec<TrailItem> = journal_entries(root, day)
        .into_iter()
        .map(|(at_ms, folder, text)| TrailItem {
            kind: "journal".into(),
            at_ms,
            folder,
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
    HubView {
        name: hub_name(root),
        version_note: (!tested).then(|| UNTESTED_NOTE.to_string()),
        release,
        tested,
        policy,
        folders: list_folders(root),
        role_runs: role_runs(root, now),
        trail,
        events: Vec::new(),
        events_found: false,
    }
}

/// The kept events as shown under `policy`.
fn shown_events(tail: &EventTail, policy: CapturePolicy) -> Vec<HubEvent> {
    tail.events()
        .iter()
        .map(|e| HubEvent {
            text: e.text.as_deref().and_then(|t| shown(t, policy)),
            ..e.clone()
        })
        .collect()
}

/// The whole hub view, read now. `tail` keeps the events log's read position between calls (tests; the app goes
/// through [`HubState::read`]).
#[cfg(test)]
pub fn read_hub(
    root: &Path,
    state: Option<&Path>,
    tail: &mut EventTail,
    policy: CapturePolicy,
    now: DateTime<Utc>,
) -> HubView {
    let mut view = read_files(root, policy, now);
    if let Some(state) = state {
        tail.read(state);
        view.events_found = tail.found();
    }
    view.events = shown_events(tail, policy);
    view
}

/// The open hubs' event readers, by canonical hub root, with when each was last read. The lock is held only to take
/// a cursor and to apply a read: never across file I/O.
#[derive(Default)]
pub struct HubState {
    tails: Mutex<HashMap<PathBuf, (EventTail, Instant)>>,
    /// dcv2-012: tab id → the failed gates its last `hub_tab` read saw (memory only; the detector reads it).
    gates: Mutex<HashMap<String, Vec<GateFact>>>,
}

impl HubState {
    /// The hub view, read now; `at` is the time the idle readers are measured against.
    pub fn read(
        &self,
        root: &Path,
        state: Option<&Path>,
        policy: CapturePolicy,
        now: DateTime<Utc>,
        at: Instant,
    ) -> Result<HubView, String> {
        let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let from = {
            let mut tails = self.tails.lock().map_err(|e| e.to_string())?;
            tails.retain(|k, (_, seen)| {
                *k == key || at.saturating_duration_since(*seen) < TAIL_IDLE
            });
            tails
                .entry(key.clone())
                .or_insert_with(|| (EventTail::default(), at))
                .0
                .cursor()
        };
        // Every read happens here, with no lock held.
        let fresh = state.map(|state| EventTail::read_new(state, from));
        let mut view = read_files(root, policy, now);
        let mut tails = self.tails.lock().map_err(|e| e.to_string())?;
        let (tail, seen) = tails
            .entry(key)
            .or_insert_with(|| (EventTail::default(), at));
        *seen = at;
        if let Some(fresh) = fresh {
            tail.apply(from, fresh);
            view.events_found = tail.found();
        }
        view.events = shown_events(tail, policy);
        Ok(view)
    }

    /// Keeps the failed gates of the tab's latest hub read, for the attention detector (dcv2-012).
    pub fn note_gates(&self, tab_id: &str, runs: &[RoleRun]) {
        if let Ok(mut gates) = self.gates.lock() {
            gates.insert(tab_id.to_string(), gate_failures(runs));
        }
    }

    /// The failed gates of the tab's latest hub read; None when its hub was never read (no Swarm page polls it).
    pub fn gates(&self, tab_id: &str) -> Option<Vec<GateFact>> {
        self.gates.lock().ok()?.get(tab_id).cloned()
    }

    /// Forgets the tabs `keep` says no to (closed tabs).
    pub fn retain_gates(&self, keep: impl Fn(&str) -> bool) {
        if let Ok(mut gates) = self.gates.lock() {
            gates.retain(|tab, _| keep(tab));
        }
    }

    /// How many hubs have a reader.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.tails.lock().map(|t| t.len()).unwrap_or(0)
    }
}

/// The tab's hub view (dcv2-010): `hub` is None unless the tab's working folder is an ADE hub root. Journal, event
/// and commit text follow the capture policy of the tab's Claude account (`metadata` when it has none). Every read is
/// capped and non-blocking, so a call is bounded.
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
        let view = hubs.read(&root, state.as_deref(), policy, Utc::now(), Instant::now())?;
        // dcv2-012: the attention detector reads the failed gates from here, never the hub itself.
        hubs.note_gates(&tab_id, &view.role_runs);
        Ok(HubTab { hub: Some(view) })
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
        let got: Vec<(&str, Option<&str>, i64, Severity)> = runs
            .iter()
            .map(|r| (r.role.as_str(), r.folder.as_deref(), r.exit, r.severity))
            .collect();
        assert_eq!(
            got,
            vec![
                ("reviewer", Some("projects/alpha"), 0, Severity::Passed),
                ("researcher", Some("projects/beta"), 1, Severity::Critical),
                ("tester", Some("ops/gamma"), 0, Severity::Passed),
            ]
        );
        assert_eq!(runs[0].model.as_deref(), Some("toy-large"));
        assert_eq!(runs[0].provider.as_deref(), Some("toyai"));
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
        assert_eq!((killed.provider.as_deref(), killed.secs), (None, None));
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
        let got: Vec<(Option<&str>, Severity, &str)> = tail
            .events()
            .iter()
            .map(|e| (e.kind.as_deref(), e.severity, e.lane.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Some("note"), Severity::Info, "you"),
                (Some("pushed"), Severity::Passed, "writes"),
                (Some("idle"), Severity::Info, "agents"),
                (Some("quiet"), Severity::Warning, "agents"),
                // An unknown kind becomes info; the broken line after it is skipped.
                (None, Severity::Info, "agents"),
                (Some("ended"), Severity::Info, "agents"),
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
            (odd.kind.as_deref(), odd.severity, odd.at_ms),
            (None, Severity::Info, None)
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

    /// git in `root` with a toy identity; its stdout. Test code only: the reader itself never runs git.
    #[cfg(unix)]
    fn git_out(root: &Path, args: &[&str], stdin: Option<&str>) -> String {
        use std::io::Write;
        let mut child = Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=toy",
                "-c",
                "user.email=toy@example.invalid",
            ])
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        if let Some(text) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn hub_hostile_git_config_executes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("hub_hostile_git");
        let root = copy_fixture(&tmp, "hub");
        commit_all(&root, &[("toy: widget notes", "2026-01-15T09:30:00Z")]);
        // A fake-signed commit at HEAD, and a repo config that verifies signatures with a script of the hub's choosing.
        let tree = git_out(&root, &["rev-parse", "HEAD^{tree}"], None);
        let head = git_out(&root, &["rev-parse", "HEAD"], None);
        let signed = format!(
            "tree {tree}\nparent {head}\nauthor toy <toy@example.invalid> 1768469400 +0000\n\
             committer toy <toy@example.invalid> 1768469400 +0000\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n \
             AAAA\n -----END PGP SIGNATURE-----\n\ntoy: signed\n"
        );
        let sha = git_out(
            &root,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            Some(&signed),
        );
        git_out(
            &root,
            &["update-ref", "-m", "commit: toy: signed", "HEAD", &sha],
            None,
        );
        let marker = tmp.join("ran");
        let script = tmp.join("gpg.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        append(
            &root.join(".git/config"),
            &format!(
                "[log]\n\tshowSignature = true\n[gpg]\n\tprogram = {}\n",
                script.display()
            ),
        );
        // The attack is real: git itself runs the script.
        git_out(&root, &["log", "-1"], None);
        assert!(
            marker.exists(),
            "the hostile config runs its script under git log"
        );
        std::fs::remove_file(&marker).unwrap();

        let view = read_hub(
            &root,
            None,
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        assert!(
            !marker.exists(),
            "reading the hub ran the hub's gpg.program"
        );
        // The commits still show, read from the reflog.
        assert!(view.trail.iter().any(|t| t.kind == "commit"));
    }

    #[test]
    fn hub_production_code_spawns_no_process() {
        let prod = crate::test_support::without_test_items(include_str!("hub.rs"));
        for word in ["Command", "process::"] {
            assert!(!prod.contains(word), "hub.rs production code uses `{word}`");
        }
    }

    /// Runs `read` on its own thread; panics when it has not finished within 10 s (a blocking read).
    #[cfg(unix)]
    fn within_10s<T: Send + 'static>(read: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("a hub read blocked")
    }

    #[cfg(unix)]
    #[test]
    fn hub_special_files_never_block_or_follow() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new("hub_special");
        let root = copy_fixture(&tmp, "hub");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        // Today's journal is a FIFO nobody writes to.
        let journal = root.join("journal/2026-01-15.md");
        std::fs::remove_file(&journal).unwrap();
        let fifo = std::ffi::CString::new(journal.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        // The delegations, the template and the events log are symlinks to files outside the hub.
        std::fs::write(
            outside.join("runs.md"),
            "- 2026-01-15T08:00:00Z role=outside folder=projects/alpha exit=0\n",
        )
        .unwrap();
        std::fs::write(outside.join("template.json"), r#"{"release":"1.2.0"}"#).unwrap();
        let delegations = root.join("journal/delegations-2026-01.md");
        std::fs::remove_file(&delegations).unwrap();
        symlink(outside.join("runs.md"), &delegations).unwrap();
        std::fs::remove_file(root.join(".ade/template.json")).unwrap();
        symlink(
            outside.join("template.json"),
            root.join(".ade/template.json"),
        )
        .unwrap();
        let state = root.join("state");
        std::fs::rename(state.join("events.jsonl"), outside.join("events.jsonl")).unwrap();
        symlink(outside.join("events.jsonl"), state.join("events.jsonl")).unwrap();

        let view = within_10s(move || {
            read_hub(
                &root,
                Some(&state),
                &mut EventTail::default(),
                CapturePolicy::Full,
                day(),
            )
        });
        assert!(view.trail.is_empty(), "the FIFO journal reads as empty");
        assert!(
            view.role_runs.is_empty(),
            "a symlinked delegations file is skipped"
        );
        assert_eq!(view.release, None, "a symlinked template is skipped");
        assert!(
            view.events.is_empty() && !view.events_found,
            "a symlinked events log is skipped"
        );
    }

    #[test]
    fn hub_large_journal_is_capped() {
        let tmp = TempDir::new("hub_large");
        let root = copy_fixture(&tmp, "hub");
        let mut text = String::from("## 00:01 UTC · projects/alpha\nthe first entry\n");
        let filler = format!("## 01:00 UTC · projects/beta\n{}\n", "x".repeat(100));
        while text.len() < 5 * 1024 * 1024 {
            text.push_str(&filler);
        }
        text.push_str("## 23:00 UTC · ops/gamma\nthe last entry\n");
        std::fs::write(root.join("journal/2026-01-15.md"), &text).unwrap();
        let view = read_hub(
            &root,
            None,
            &mut EventTail::default(),
            CapturePolicy::Full,
            day(),
        );
        let shown: Vec<&str> = view
            .trail
            .iter()
            .filter_map(|t| t.text.as_deref())
            .collect();
        assert!(shown.contains(&"the last entry"));
        assert!(
            !shown.contains(&"the first entry"),
            "only the newest part of a large journal is read"
        );
        assert!(view.trail.len() <= 200, "{} trail items", view.trail.len());
    }

    #[test]
    fn hub_redacts_before_truncating() {
        // A token that straddles the cut: truncating first would leave its head unredacted.
        let token = format!("{}{}", "ghp_", "Ab3".repeat(12));
        let text = format!("{} {token}", "a".repeat(MAX_TEXT - 13));
        let out = shown(&text, CapturePolicy::Redacted).unwrap();
        assert!(!out.contains("ghp_"), "{out}");
        assert!(out.chars().count() <= MAX_TEXT);
    }

    #[test]
    fn hub_events_skip_a_line_longer_than_a_read() {
        let tmp = TempDir::new("hub_long_line");
        let state = tmp.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let log = state.join("events.jsonl");
        let line = |text: &str| {
            format!(
                r#"{{"time":"2026-01-15T12:00:00Z","from":"projects/alpha","to":"main","kind":"note","text":"{text}"}}"#
            )
        };
        std::fs::write(&log, format!("{}\n", line("before"))).unwrap();
        let mut tail = EventTail::default();
        tail.read(&state);
        append(&log, &"x".repeat(MAX_READ as usize + 1000));
        append(&log, &format!("\n{}\n", line("after")));
        for _ in 0..4 {
            tail.read(&state);
        }
        let texts: Vec<&str> = tail
            .events()
            .iter()
            .filter_map(|e| e.text.as_deref())
            .collect();
        assert_eq!(texts, vec!["before", "after"]);
    }

    #[test]
    fn hub_metadata_fields_carry_no_free_text() {
        let tmp = TempDir::new("hub_fields");
        let root = copy_fixture(&tmp, "hub");
        let state = root.join("state");
        // Client-like free text in every metadata field.
        let free = "Call Dana at Acme about the overdue invoice";
        append(
            &root.join("journal/2026-01-15.md"),
            &format!("\n## 11:55 UTC · {free}\nbody\n"),
        );
        append(
            &state.join("events.jsonl"),
            &format!(
                "{}\n",
                serde_json::json!({
                    "time": free, "from": free, "to": free, "kind": free,
                    "text": "t", "repo": format!("/Users/someone/clients/{free}"), "branch": free,
                })
            ),
        );
        append(
            &root.join("journal/delegations-2026-01.md"),
            "- 2026-01-15T11:00:00Z role=reviewer folder=Acme_invoice_follow-up_call! provider=Dana@acme model=call:Dana exit=0\n",
        );
        append(
            &root.join("journal/delegations-2026-01.md"),
            &format!("- {} role=r folder=f exit=0\n", "x".repeat(120)),
        );
        for policy in [CapturePolicy::Metadata, CapturePolicy::Off] {
            let view = read_hub(
                &root,
                Some(&state),
                &mut EventTail::default(),
                policy,
                day(),
            );
            let payload = serde_json::to_string(&view).unwrap();
            for word in ["Dana", "Acme", "invoice", "someone", "clients", "xxxxxxxx"] {
                assert!(
                    !payload.contains(word),
                    "{policy:?}: `{word}` reached the payload"
                );
            }
            let odd = view.events.last().unwrap();
            assert_eq!(
                (odd.time.as_deref(), odd.from.as_deref(), odd.to.as_deref()),
                (None, None, None)
            );
            assert_eq!(
                (
                    odd.kind.as_deref(),
                    odd.repo.as_deref(),
                    odd.branch.as_deref()
                ),
                (None, None, None)
            );
            let entry = view
                .trail
                .iter()
                .find(|t| t.kind == "journal" && t.folder.is_none());
            assert!(entry.is_some(), "the entry stays, without its heading text");
            let run = view
                .role_runs
                .iter()
                .find(|r| r.role == "reviewer" && r.time.as_deref() == Some("2026-01-15T11:00:00Z"))
                .unwrap();
            assert_eq!(
                (
                    run.folder.as_deref(),
                    run.provider.as_deref(),
                    run.model.as_deref()
                ),
                (None, None, None)
            );
        }
        // A repo path becomes its folder name only; good fields pass.
        let event = parse_event(
            r#"{"time":"2026-01-15T09:30:00Z","from":"projects/alpha","to":"main","kind":"pushed","repo":"/abs/ws/widgets","branch":"toy/widget-2"}"#,
            1,
        )
        .unwrap();
        assert_eq!(event.repo.as_deref(), Some("widgets"));
        assert_eq!(event.branch.as_deref(), Some("toy/widget-2"));
        for bad in ["../x", "-x", "a b", "a..b", "x".repeat(101).as_str()] {
            assert_eq!(ref_shaped(bad), None, "{bad}");
        }
    }

    #[test]
    fn hub_reads_apply_once_and_hold_no_lock() {
        let tmp = TempDir::new("hub_apply");
        let state = tmp.join("state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::copy(
            fixture().join("state/events.jsonl"),
            state.join("events.jsonl"),
        )
        .unwrap();
        let mut tail = EventTail::default();
        let from = tail.cursor();
        // Two reads from the same cursor (two pages polling at once): the first applies, the second is dropped.
        let first = EventTail::read_new(&state, from);
        let second = EventTail::read_new(&state, from);
        assert!(tail.apply(from, first));
        assert!(!tail.apply(from, second));
        assert_eq!(tail.events().len(), 6);
        // HubState: the lock is free while a read runs (a FIFO journal cannot hold it), and a hub read twice keeps one reader.
        let hubs = std::sync::Arc::new(HubState::default());
        let root = copy_fixture(&tmp, "hub");
        let at = Instant::now();
        for _ in 0..2 {
            let view = hubs
                .read(
                    &root,
                    Some(&root.join("state")),
                    CapturePolicy::Full,
                    day(),
                    at,
                )
                .unwrap();
            assert_eq!(view.events.len(), 6);
        }
        assert_eq!(hubs.len(), 1);
        // The key is the canonical root: another spelling of the same folder shares the reader.
        let other = root.join("projects/..");
        hubs.read(
            &other,
            Some(&root.join("state")),
            CapturePolicy::Full,
            day(),
            at,
        )
        .unwrap();
        assert_eq!(hubs.len(), 1);
        assert!(
            hubs.tails.try_lock().is_ok(),
            "no lock is left held after a read"
        );
    }

    #[test]
    fn hub_idle_readers_are_dropped() {
        let tmp = TempDir::new("hub_idle");
        let one = copy_fixture(&tmp, "one");
        let two = copy_fixture(&tmp, "two");
        let hubs = HubState::default();
        let at = Instant::now();
        hubs.read(
            &one,
            Some(&one.join("state")),
            CapturePolicy::Full,
            day(),
            at,
        )
        .unwrap();
        hubs.read(
            &two,
            Some(&two.join("state")),
            CapturePolicy::Full,
            day(),
            at + Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(hubs.len(), 2);
        hubs.read(
            &two,
            Some(&two.join("state")),
            CapturePolicy::Full,
            day(),
            at + TAIL_IDLE + Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(
            hubs.len(),
            1,
            "the hub not read for a while lost its reader"
        );
    }

    #[test]
    fn hub_folders_are_capped() {
        let tmp = TempDir::new("hub_many");
        let root = copy_fixture(&tmp, "hub");
        for n in 0..250 {
            std::fs::create_dir_all(root.join(format!("projects/p{n:03}"))).unwrap();
        }
        assert_eq!(list_folders(&root).len(), MAX_FOLDERS);
    }

    #[cfg(unix)]
    #[test]
    fn hub_device_symlinks_are_skipped() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new("hub_dev");
        let root = copy_fixture(&tmp, "hub");
        for file in [
            "journal/2026-01-15.md",
            "journal/delegations-2026-01.md",
            "hub.conf",
        ] {
            std::fs::remove_file(root.join(file)).unwrap();
            symlink("/dev/zero", root.join(file)).unwrap();
        }
        std::fs::remove_file(root.join("state/events.jsonl")).unwrap();
        symlink("/dev/zero", root.join("state/events.jsonl")).unwrap();
        let view = within_10s(move || {
            read_hub(
                &root,
                Some(&root.join("state")),
                &mut EventTail::default(),
                CapturePolicy::Full,
                day(),
            )
        });
        assert!(view.trail.is_empty() && view.role_runs.is_empty() && view.events.is_empty());
        assert_eq!(view.name, "hub");
    }

    /// dcv2-012: a role run that exited non-zero is a failed gate the attention detector reads from what the page's
    /// own `hub_tab` poll kept: no hub read of its own.
    #[test]
    fn failed_gate_alerts() {
        let tmp = TempDir::new("hub_gates");
        let root = copy_fixture(&tmp, "hub");
        let hubs = HubState::default();
        assert_eq!(hubs.gates("t1"), None, "not read yet: nothing to seed from");
        let view = hubs
            .read(
                &root,
                Some(&root.join("state")),
                CapturePolicy::Full,
                day(),
                Instant::now(),
            )
            .unwrap();
        hubs.note_gates("t1", &view.role_runs);
        let gates = hubs.gates("t1").unwrap();
        // Only the researcher's exit=1; the passed runs are not gates that failed.
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].label, "researcher (projects/beta)");
        let at = Utc
            .with_ymd_and_hms(2026, 1, 15, 8, 30, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(gates[0].key, format!("{at}:researcher:projects/beta"));
        // The same run read again is the same key (one alert per run).
        hubs.note_gates("t1", &view.role_runs);
        assert_eq!(hubs.gates("t1").unwrap(), gates);
        // A killed run (negative exit) is a failure too; the label never carries the provider or model.
        let killed = parse_role_run(
            "- 2026-01-15T10:00:00Z role=tester folder=ops/gamma provider=p model=m exit=-9",
        )
        .unwrap();
        let label = &gate_failures(&[killed])[0].label;
        assert_eq!(label, "tester (ops/gamma)");
        // A closed tab's gates are forgotten.
        hubs.retain_gates(|tab| tab != "t1");
        assert_eq!(hubs.gates("t1"), None);
    }
}
