//! The app side of the hook forwarder (A2): a std-thread HTTP listener on
//! `127.0.0.1:<random port>` that takes `dcv2-hook` posts, checks the
//! per-launch token of the tab, and keeps a per-tab state:
//! working / waiting / needs-you.

use super::forward::{PATH, TAB_HEADER, TOKEN_HEADER};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// What a tab's Claude is doing, from its hook events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TabActivity {
    /// No hook event yet.
    #[default]
    Unknown,
    /// A turn or a sub-agent is running.
    Working,
    /// The turn ended; Claude waits for your next message.
    Waiting,
    /// Claude asks for a permission (or another answer) in the tab.
    NeedsYou,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TabHookState {
    pub activity: TabActivity,
    pub last_event: Option<String>,
    /// Unix milliseconds of the last event.
    pub updated_ms: Option<u64>,
    /// Sub-agents started and not stopped (foreground or background).
    pub subagents_running: u32,
    /// A tool started (`PreToolUse`) and has not finished yet: a long Bash
    /// is work, not a stall. Derived: some tool id is running, or an event
    /// without an id set the legacy flag.
    pub tool_running: bool,
    /// Ids (`tool_use_id`) of the tools started and not finished, so parallel
    /// tools stay running until the last one ends. At most [`MAX_RUNNING_TOOLS`].
    #[serde(skip)]
    pub running_tools: BTreeSet<String>,
    /// A `PreToolUse` without an id: the old one-flag behaviour.
    #[serde(skip)]
    pub legacy_flag: bool,
    /// The session the events are for (a `/clear` or resume starts a new one).
    pub session_id: Option<String>,
    /// Unix milliseconds when `activity` last changed. Unlike `updated_ms`
    /// (any recognised event, a `SubagentStop` included) this is the start
    /// of an episode: how long the tab has been needs-you, say.
    pub activity_since_ms: Option<u64>,
    /// Between `PreCompact` and `PostCompact`: the context is being compacted,
    /// which is work, not a stall.
    pub compacting: bool,
    /// The model a `PostModelSwitch` named (cleared by a new session).
    pub model: Option<String>,
    /// (agent id, unix ms) of the latest `SubagentStop`s, newest last, at most
    /// [`MAX_STOPPED_AGENTS`]: a background agent whose completion notice is
    /// never read (a nested one) is done once its stop came (`swarm::end_stopped`).
    #[serde(skip)]
    pub stopped_agents: Vec<(String, u64)>,
}

/// `SubagentStop`s remembered per tab for [`TabHookState::stopped_agents`].
pub const MAX_STOPPED_AGENTS: usize = 64;

/// More running tool ids than this is a runaway (lost `Post` events): the
/// set is cleared instead of growing.
pub const MAX_RUNNING_TOOLS: usize = 64;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl TabHookState {
    /// Nothing runs any more: no tool, no flag.
    fn clear_tools(&mut self) {
        self.running_tools.clear();
        self.legacy_flag = false;
        self.tool_running = false;
    }

    fn sync_tool_running(&mut self) {
        self.tool_running = !self.running_tools.is_empty() || self.legacy_flag;
    }

    /// The launch's program exited: nothing runs, nothing is working.
    pub fn exited(&mut self) {
        self.clear_tools();
        self.subagents_running = 0;
        self.compacting = false;
    }

    /// One reduced hook event (`forward::reduce`).
    pub fn apply(&mut self, event: &Value, at_ms: u64) {
        let name = event
            .get("hook_event_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let background = event
            .get("background_running")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let before = self.activity;
        let tool_id = event
            .get("tool_use_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        match name {
            "SessionStart" => {
                self.activity = TabActivity::Waiting;
                self.clear_tools();
                self.compacting = false;
                self.model = None;
                // Only SessionStart moves the session (a /clear or a resume
                // starts a new one). Any other event may come from a
                // sub-agent or an old session.
                if let Some(id) = event.get("session_id").and_then(Value::as_str) {
                    if crate::provider::claude::valid_session_id(id) {
                        self.session_id = Some(id.to_string());
                    }
                }
            }
            "UserPromptSubmit" => {
                self.activity = TabActivity::Working;
                self.compacting = false;
            }
            "PreCompact" => {
                self.activity = TabActivity::Working;
                self.compacting = true;
            }
            "PostCompact" => self.compacting = false,
            "PostToolBatch" => {
                // The ids are absent when the payload was cut at the input cap.
                if let Some(ids) = event.get("batch_tool_ids").and_then(Value::as_array) {
                    for id in ids.iter().filter_map(Value::as_str) {
                        self.running_tools.remove(id);
                    }
                    self.sync_tool_running();
                }
            }
            "PostModelSwitch" => {
                self.model = event
                    .get("to_model")
                    .and_then(Value::as_str)
                    .filter(|m| !m.is_empty())
                    .map(str::to_string);
            }
            "PreToolUse" => {
                self.activity = TabActivity::Working;
                self.compacting = false;
                match tool_id {
                    Some(_) if self.running_tools.len() >= MAX_RUNNING_TOOLS => {
                        // A runaway (Post events lost): start over rather than grow.
                        self.clear_tools();
                    }
                    Some(id) => {
                        self.running_tools.insert(id.to_string());
                    }
                    None => self.legacy_flag = true,
                }
                self.sync_tool_running();
            }
            "PostToolUse" | "PostToolUseFailure" => {
                self.activity = TabActivity::Working;
                match tool_id {
                    Some(id) => {
                        self.running_tools.remove(id);
                    }
                    None => self.legacy_flag = false,
                }
                self.sync_tool_running();
            }
            "SubagentStart" => {
                self.subagents_running += 1;
                self.activity = TabActivity::Working;
            }
            "SubagentStop" => {
                // A stop can come for an agent that never started (internal).
                self.subagents_running = self.subagents_running.saturating_sub(1);
                if let Some(id) = event
                    .get("agent_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    self.stopped_agents.retain(|(known, _)| known != id);
                    if self.stopped_agents.len() >= MAX_STOPPED_AGENTS {
                        self.stopped_agents.remove(0);
                    }
                    self.stopped_agents
                        .push((id.chars().take(200).collect(), at_ms));
                }
            }
            "PermissionRequest" => self.activity = TabActivity::NeedsYou,
            "Notification" => {
                match event.get("notification_type").and_then(Value::as_str) {
                    Some("idle_prompt") => self.activity = TabActivity::Waiting,
                    Some("auth_success") => {}
                    // permission_prompt, elicitation_dialog and the like.
                    _ => self.activity = TabActivity::NeedsYou,
                }
            }
            "Stop" | "StopFailure" => {
                // The orchestrator's turn ended (a failed turn too) while
                // background sub-agents may still run: it is waiting on
                // them, not on you.
                self.subagents_running = background;
                self.clear_tools();
                self.compacting = false;
                self.activity = if background > 0 {
                    TabActivity::Working
                } else {
                    TabActivity::Waiting
                };
            }
            "SessionEnd" => {
                self.activity = TabActivity::Unknown;
                self.subagents_running = 0;
                self.clear_tools();
                self.compacting = false;
            }
            _ => return,
        }
        self.last_event = Some(name.to_string());
        self.updated_ms = Some(at_ms);
        if self.activity != before {
            self.activity_since_ms = Some(at_ms);
        }
    }
}

#[derive(Default)]
struct Shared {
    /// tab id → the token its launch got.
    tokens: HashMap<String, String>,
    states: HashMap<String, TabHookState>,
    /// tab id → its recent agent-relevant events (Swarm S2). Kept across a
    /// relaunch of the tab (its seq keeps increasing); dropped with the tab.
    rings: HashMap<String, super::swarm::HookRing>,
}

/// Called with (tab id, session id) when a tab's `SessionStart` reports a
/// session other than the one the hook state had. Runs on a connection
/// thread with no hook-server lock held.
pub type SessionSink = Box<dyn Fn(&str, &str) + Send + Sync>;

/// The listener and the per-tab states. Cheap to clone.
#[derive(Clone)]
pub struct HookServer {
    pub port: u16,
    shared: Arc<Mutex<Shared>>,
    session_sink: Arc<OnceLock<SessionSink>>,
    live: Arc<AtomicUsize>,
}

/// At most this many connections are served at once; extras are dropped.
pub const MAX_CONNECTIONS: usize = 32;
/// A whole request (line, headers, body) must arrive within this.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(2);
/// The request line and headers together stay under this many bytes.
pub const MAX_HEAD: usize = 8 * 1024;

/// A reader that fails once the request's deadline has passed, and sets
/// each read's timeout to the time left.
pub struct Deadline<R> {
    pub inner: R,
    pub until: Instant,
    pub set_timeout: fn(&R, Duration),
}

impl<R: Read> Read for Deadline<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        (self.set_timeout)(&self.inner, left);
        self.inner.read(buf)
    }
}

/// Equal-time compare, so the token cannot be guessed byte by byte.
pub fn same_token(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub const MAX_BODY: usize = 64 * 1024;

/// A parsed post: (tab, token, body). None for anything else.
pub fn parse_request(reader: &mut impl BufRead) -> Option<(String, String, Vec<u8>)> {
    let mut line = String::new();
    reader
        .by_ref()
        .take(MAX_HEAD as u64)
        .read_line(&mut line)
        .ok()?;
    let mut head = line.len();
    let mut parts = line.split_whitespace();
    if parts.next()? != "POST" || parts.next()? != PATH {
        return None;
    }
    let (mut tab, mut token, mut length) = (None, None, 0usize);
    for _ in 0..64 {
        let mut header = String::new();
        let left = MAX_HEAD.checked_sub(head)?;
        reader
            .by_ref()
            .take(left as u64)
            .read_line(&mut header)
            .ok()?;
        head += header.len();
        if head >= MAX_HEAD || !header.ends_with('\n') {
            return None;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        let value = value.trim().to_string();
        match name.trim().to_ascii_lowercase().as_str() {
            TAB_HEADER => tab = Some(value),
            TOKEN_HEADER => token = Some(value),
            "content-length" => length = value.parse().ok()?,
            _ => {}
        }
    }
    if length > MAX_BODY {
        return None;
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((tab?, token?, body))
}

impl HookServer {
    /// Binds `127.0.0.1:0` and serves on a thread.
    pub fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let server = Self {
            port,
            shared: Arc::new(Mutex::new(Shared::default())),
            session_sink: Arc::new(OnceLock::new()),
            live: Arc::new(AtomicUsize::new(0)),
        };
        let serving = server.clone();
        std::thread::Builder::new()
            .name("dcv2-hook-listener".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if serving.live.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        serving.live.fetch_sub(1, Ordering::SeqCst);
                        drop(stream);
                        continue;
                    }
                    let handler = serving.clone();
                    let spawned = std::thread::Builder::new()
                        .name("dcv2-hook-conn".into())
                        .spawn(move || {
                            handler.handle(stream);
                            handler.live.fetch_sub(1, Ordering::SeqCst);
                        });
                    if spawned.is_err() {
                        serving.live.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })?;
        Ok(server)
    }

    /// Installs the sink for new session ids (once; a second call is ignored).
    pub fn set_session_sink(&self, sink: SessionSink) {
        let _ = self.session_sink.set(sink);
    }

    /// A new token for a tab's launch (the old one stops working).
    pub fn register_tab(&self, tab_id: &str) -> String {
        let token = uuid::Uuid::new_v4().simple().to_string();
        if let Ok(mut shared) = self.shared.lock() {
            shared.tokens.insert(tab_id.to_string(), token.clone());
            shared.states.remove(tab_id);
        }
        token
    }

    /// The program of the launch that got `token` exited: its tab's hook
    /// state goes back to unknown (nothing is running, no tool, no
    /// sub-agent). Nothing happens when `token` is no longer the tab's
    /// (a newer launch replaced it, or the tab was forgotten).
    pub fn launch_exited(&self, tab_id: &str, token: &str) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        if !shared
            .tokens
            .get(tab_id)
            .is_some_and(|want| same_token(want, token))
        {
            return;
        }
        let state = shared.states.entry(tab_id.to_string()).or_default();
        if state.activity != TabActivity::Unknown {
            state.activity_since_ms = Some(now_ms());
        }
        state.activity = TabActivity::Unknown;
        state.exited();
        state.last_event = Some("PtyExit".to_string());
        state.updated_ms = Some(now_ms());
    }

    /// The tab's launch got hooks (a token) from this app run.
    pub fn has_tab(&self, tab_id: &str) -> bool {
        self.shared
            .lock()
            .is_ok_and(|s| s.tokens.contains_key(tab_id))
    }

    pub fn forget_tab(&self, tab_id: &str) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.tokens.remove(tab_id);
            shared.states.remove(tab_id);
            shared.rings.remove(tab_id);
        }
    }

    /// The tab's kept hook events newer than `since` (`swarm_tab`). The
    /// copy is made under the lock; nothing else is done while it is held.
    pub fn events_since(&self, tab_id: &str, since: Option<u64>) -> super::swarm::SwarmFeed {
        // A poisoned lock still holds whole rings (a push never panics
        // half-way): read on, as `windows.rs` does.
        let shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        match shared.rings.get(tab_id) {
            Some(ring) => ring.since(since),
            None => super::swarm::SwarmFeed::unknown(since),
        }
    }

    /// The tab's kept critical events (dcv2-009), copied under the lock.
    pub fn criticals(&self, tab_id: &str) -> Vec<super::swarm::CriticalFact> {
        let shared = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        shared
            .rings
            .get(tab_id)
            .map(|ring| ring.criticals())
            .unwrap_or_default()
    }

    /// Whether the tab has a ring (tests: `forget_tab` frees it).
    #[cfg(test)]
    pub fn has_ring(&self, tab_id: &str) -> bool {
        self.shared
            .lock()
            .is_ok_and(|s| s.rings.contains_key(tab_id))
    }

    pub fn state(&self, tab_id: &str) -> Option<TabHookState> {
        self.shared.lock().ok()?.states.get(tab_id).cloned()
    }

    pub fn states(&self) -> HashMap<String, TabHookState> {
        self.shared
            .lock()
            .map(|s| s.states.clone())
            .unwrap_or_default()
    }

    /// Takes one post when its token is the tab's. Returns the HTTP status.
    pub fn accept(&self, tab: &str, token: &str, body: &[u8]) -> u16 {
        let new_session = {
            let Ok(mut shared) = self.shared.lock() else {
                return 500;
            };
            let known = shared
                .tokens
                .get(tab)
                .is_some_and(|want| same_token(want, token));
            if !known {
                return 403;
            }
            let Ok(event) = serde_json::from_slice::<Value>(body) else {
                return 400;
            };
            let at = now_ms();
            shared
                .rings
                .entry(tab.to_string())
                .or_default()
                .push(&event, at);
            let state = shared.states.entry(tab.to_string()).or_default();
            let before = state.session_id.clone();
            state.apply(&event, at);
            let started = state.last_event.as_deref() == Some("SessionStart");
            if started && state.session_id != before {
                state.session_id.clone()
            } else {
                None
            }
        };
        // After the lock is released: the sink takes the state store's.
        if let (Some(session), Some(sink)) = (new_session, self.session_sink.get()) {
            sink(tab, &session);
        }
        204
    }

    fn handle(&self, stream: TcpStream) {
        let _ = stream.set_write_timeout(Some(REQUEST_DEADLINE));
        let Ok(read_half) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(Deadline {
            inner: read_half,
            until: Instant::now() + REQUEST_DEADLINE,
            set_timeout: |s: &TcpStream, left| {
                let _ = s.set_read_timeout(Some(left));
            },
        });
        let status = match parse_request(&mut reader) {
            Some((tab, token, body)) => self.accept(&tab, &token, &body),
            None => 400,
        };
        let text = match status {
            204 => "No Content",
            403 => "Forbidden",
            500 => "Internal Server Error",
            _ => "Bad Request",
        };
        let mut stream = stream;
        let _ = write!(
            stream,
            "HTTP/1.1 {status} {text}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
}

/// The hook events the app registers, each running the forwarder.
pub const EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "StopFailure",
    "Notification",
    "PermissionRequest",
    "SessionEnd",
    "PreCompact",
    "PostCompact",
    "PostToolBatch",
    "PostModelSwitch",
];

/// The `hooks` settings value: every event in [`EVENTS`] runs `command`.
pub fn hook_settings(command: &str) -> Value {
    let mut hooks = serde_json::Map::new();
    for event in EVENTS {
        hooks.insert(
            event.to_string(),
            serde_json::json!([{"hooks": [{"type": "command", "command": command, "timeout": 5}]}]),
        );
    }
    serde_json::json!({ "hooks": hooks })
}

/// The forwarder binary: `DCV2_HOOK_BIN`, else `dcv2-hook` beside the app
/// executable (the bundle's `Contents/MacOS`, or cargo's `target/<profile>`
/// in dev, once `cargo build` built it).
pub fn forwarder_path(
    env_override: Option<&str>,
    exe: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    if let Some(path) = env_override.map(str::trim).filter(|p| !p.is_empty()) {
        let path = std::path::PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    let name = if cfg!(windows) {
        "dcv2-hook.exe"
    } else {
        "dcv2-hook"
    };
    let path = exe?.parent()?.join(name);
    path.is_file().then_some(path)
}

pub fn quoted(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        format!("\"{}\"", text.replace('"', ""))
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::forward;
    use serde_json::json;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/fixtures/claude-2.1.287/hooks")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The main session's PermissionRequest of the real 2.1.326 capture (its last line; dcv2-015).
    fn real_permission_request() -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/fixtures/claude-2.1.326/hooks/PermissionRequest.real.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let payload: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(payload["hook_event_name"], "PermissionRequest");
        assert!(payload.get("agent_id").is_none(), "the main session's");
        payload
    }

    /// The backticked names of the doc bullet that starts with `lead`.
    fn doc_list(lead: &str) -> Vec<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/launch.md");
        let doc = std::fs::read_to_string(path).unwrap();
        let line = doc
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("- {lead}")))
            .unwrap_or_else(|| panic!("docs/launch.md has no list starting `{lead}`"));
        let after = &line[line.find(lead).unwrap() + lead.len()..];
        let list = after.split('`').enumerate();
        list.filter(|(i, _)| i % 2 == 1)
            .map(|(_, name)| name.to_string())
            .collect()
    }

    #[test]
    fn launch_doc_lists_exactly_the_registered_events_and_kept_fields() {
        let mut events = doc_list("The app registers hooks for:");
        assert_eq!(events.len(), EVENTS.len(), "event count: {events:?}");
        events.sort();
        let mut code: Vec<String> = EVENTS.iter().map(|e| e.to_string()).collect();
        code.sort();
        assert_eq!(events, code, "docs/launch.md events differ from EVENTS");

        // The bullet ends with the background count: `background_tasks` (`background_running`).
        let mut fields = doc_list("The forwarder keeps only:");
        assert_eq!(fields.pop().as_deref(), Some("background_running"));
        assert_eq!(fields.pop().as_deref(), Some("background_tasks"));
        // The derived (not copied) fields come right before them.
        assert_eq!(fields.pop().as_deref(), Some("batch_tool_ids"));
        assert_eq!(fields.pop().as_deref(), Some("is_interrupt"));
        assert_eq!(fields.len(), forward::KEPT_FIELDS.len(), "{fields:?}");
        fields.sort();
        let mut code: Vec<String> = forward::KEPT_FIELDS.iter().map(|e| e.to_string()).collect();
        code.sort();
        assert_eq!(
            fields, code,
            "docs/launch.md fields differ from KEPT_FIELDS"
        );
    }

    #[test]
    fn recorded_hook_payloads_still_have_the_fields_the_app_reads() {
        for (file, event) in [
            ("SessionStart.json", "SessionStart"),
            ("UserPromptSubmit.json", "UserPromptSubmit"),
            ("SubagentStart.json", "SubagentStart"),
            ("SubagentStop.json", "SubagentStop"),
            ("PostToolUse.json", "PostToolUse"),
            ("Stop.json", "Stop"),
            ("SessionEnd.json", "SessionEnd"),
            ("Notification.synthetic.json", "Notification"),
        ] {
            let payload = fixture(file);
            assert_eq!(payload["hook_event_name"], event, "{file}");
            assert!(payload["session_id"].is_string(), "{file}");
        }
        let start = fixture("SubagentStart.json");
        assert_eq!(start["agent_type"], "dcv2:plan-reviewer");
        assert!(start["agent_id"].is_string());
        assert!(fixture("Stop.json")["background_tasks"].is_array());
        assert!(fixture("SubagentStop.json")["background_tasks"].is_array());
    }

    #[test]
    fn the_forwarder_keeps_no_prompt_tool_input_or_answer() {
        let post = forward::reduce(&fixture("PostToolUse.json"));
        let text = post.to_string();
        assert_eq!(post["hook_event_name"], "PostToolUse");
        assert_eq!(post["tool_name"], "Agent");
        assert!(!text.contains("Self-test only"), "{text}");
        let prompt = forward::reduce(&fixture("UserPromptSubmit.json"));
        assert!(prompt.get("prompt").is_none());
        let stop = forward::reduce(&fixture("SubagentStop.json"));
        assert!(stop.get("last_assistant_message").is_none());
        assert_eq!(stop["background_running"], 0);
        let long = forward::reduce(
            &json!({"hook_event_name": "PreToolUse", "tool_use_id": "x".repeat(500)}),
        );
        assert_eq!(
            long["tool_use_id"].as_str().unwrap().len(),
            200,
            "truncated"
        );
    }

    #[test]
    fn the_recorded_session_walks_the_tab_through_its_states() {
        let mut state = TabHookState::default();
        let order = [
            ("SessionStart.json", TabActivity::Waiting),
            ("UserPromptSubmit.json", TabActivity::Working),
            ("SubagentStart.json", TabActivity::Working),
            ("SubagentStop.json", TabActivity::Working),
            ("PostToolUse.json", TabActivity::Working),
            ("Stop.json", TabActivity::Waiting),
        ];
        for (file, want) in order {
            state.apply(&forward::reduce(&fixture(file)), 1);
            assert_eq!(state.activity, want, "{file}");
        }
        assert_eq!(state.subagents_running, 0);
        state.apply(&forward::reduce(&real_permission_request()), 2);
        assert_eq!(state.activity, TabActivity::NeedsYou);
        state.apply(&json!({"hook_event_name": "PostToolUse"}), 3);
        assert_eq!(state.activity, TabActivity::Working);
        state.apply(
            &json!({"hook_event_name": "Stop", "background_running": 2}),
            4,
        );
        assert_eq!(
            (state.activity, state.subagents_running),
            (TabActivity::Working, 2),
            "background sub-agents keep the orchestrator working"
        );
        state.apply(
            &json!({"hook_event_name": "Notification", "notification_type": "idle_prompt"}),
            5,
        );
        assert_eq!(state.activity, TabActivity::Waiting);
        state.apply(
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash"}),
            6,
        );
        assert!(state.tool_running, "a long Bash is running");
        state.apply(&json!({"hook_event_name": "PostToolUseFailure"}), 6);
        assert!(!state.tool_running);
        assert_eq!(
            state.session_id.as_deref(),
            Some("de6a6329-de0f-49da-960b-f50fed9236e4")
        );
        state.apply(&json!({"hook_event_name": "SessionStart", "session_id": "11111111-2222-4333-8444-555555555555"}), 6);
        assert_eq!(
            state.session_id.as_deref(),
            Some("11111111-2222-4333-8444-555555555555"),
            "a /clear moves to the new session"
        );
        state.apply(&json!({"hook_event_name": "Unheard"}), 7);
        assert_eq!(state.updated_ms, Some(6), "unknown events change nothing");
    }

    #[test]
    fn overlapping_tools_stay_running_until_both_end() {
        let mut state = TabHookState::default();
        let pre = |id: &str| json!({"hook_event_name": "PreToolUse", "tool_use_id": id});
        let post = |id: &str| json!({"hook_event_name": "PostToolUse", "tool_use_id": id});
        state.apply(&pre("a"), 1);
        state.apply(&pre("b"), 2);
        assert!(state.tool_running);
        state.apply(&post("a"), 3);
        assert!(state.tool_running, "b still runs");
        state.apply(
            &json!({"hook_event_name": "PostToolUseFailure", "tool_use_id": "b"}),
            4,
        );
        assert!(!state.tool_running);
        // An end for an unknown id changes nothing.
        state.apply(&post("zzz"), 5);
        assert!(!state.tool_running);
    }

    #[test]
    fn failure_session_end_and_pty_exit_clear_every_running_tool() {
        let running = || {
            let mut state = TabHookState::default();
            for id in ["a", "b"] {
                state.apply(
                    &json!({"hook_event_name": "PreToolUse", "tool_use_id": id}),
                    1,
                );
            }
            state.apply(&json!({"hook_event_name": "PreToolUse"}), 1);
            assert!(state.tool_running);
            state
        };
        for event in ["Stop", "StopFailure", "SessionEnd", "SessionStart"] {
            let mut state = running();
            state.apply(&json!({"hook_event_name": event}), 2);
            assert!(!state.tool_running, "{event}");
            assert!(
                state.running_tools.is_empty() && !state.legacy_flag,
                "{event}"
            );
        }
        let mut state = running();
        state.exited();
        assert!(!state.tool_running);
        // Through the server: the PTY exit of the current launch.
        let server = HookServer::start().unwrap();
        let token = server.register_tab("tab-t");
        let pre = br#"{"hook_event_name":"PreToolUse","tool_use_id":"a"}"#;
        assert_eq!(server.accept("tab-t", &token, pre), 204);
        assert!(server.state("tab-t").unwrap().tool_running);
        server.launch_exited("tab-t", &token);
        assert!(!server.state("tab-t").unwrap().tool_running);
    }

    #[test]
    fn an_event_without_an_id_uses_the_one_flag_and_the_65th_id_clears() {
        let mut state = TabHookState::default();
        state.apply(&json!({"hook_event_name": "PreToolUse"}), 1);
        assert!(state.tool_running);
        state.apply(&json!({"hook_event_name": "PostToolUse"}), 2);
        assert!(!state.tool_running);
        for n in 0..MAX_RUNNING_TOOLS {
            state.apply(
                &json!({"hook_event_name": "PreToolUse", "tool_use_id": format!("t{n}")}),
                3,
            );
        }
        assert!(state.tool_running);
        assert_eq!(state.running_tools.len(), MAX_RUNNING_TOOLS);
        state.apply(
            &json!({"hook_event_name": "PreToolUse", "tool_use_id": "t-extra"}),
            4,
        );
        assert!(state.running_tools.is_empty(), "the 65th clears");
        assert!(!state.tool_running);
    }

    #[test]
    fn stop_failure_is_registered_and_the_old_fixtures_still_parse() {
        assert!(EVENTS.contains(&"StopFailure"));
        let settings = hook_settings("x");
        assert!(settings["hooks"]["StopFailure"].is_array());
        // The recorded 2.1.287 PostToolUse has an id the reducer keeps.
        let post = forward::reduce(&fixture("PostToolUse.json"));
        assert!(post["tool_use_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 200));
        let mut state = TabHookState::default();
        state.apply(&post, 1);
        assert!(!state.tool_running);
    }

    #[test]
    fn a_background_agent_ending_does_not_restart_the_needs_you_clock() {
        let mut state = TabHookState::default();
        let event = |name: &str| serde_json::json!({ "hook_event_name": name });
        state.apply(&event("UserPromptSubmit"), 1_000);
        state.apply(&event("PermissionRequest"), 2_000);
        assert_eq!(state.activity_since_ms, Some(2_000));
        state.apply(&event("SubagentStop"), 9_000);
        assert_eq!(state.updated_ms, Some(9_000), "any event moves updated_ms");
        assert_eq!(state.activity, TabActivity::NeedsYou);
        assert_eq!(
            state.activity_since_ms,
            Some(2_000),
            "the episode started at the permission request"
        );
        state.apply(&event("PostToolUse"), 10_000);
        assert_eq!(state.activity_since_ms, Some(10_000));
    }

    #[test]
    fn hook_ring_cleared_on_forget_tab() {
        let server = HookServer::start().expect("listener");
        let token = server.register_tab("t1");
        let other = server.register_tab("t2");
        for name in ["SessionStart", "UserPromptSubmit", "PostToolBatch"] {
            let body = format!(r#"{{"hook_event_name":"{name}"}}"#);
            assert_eq!(server.accept("t1", &token, body.as_bytes()), 204);
        }
        server.accept("t2", &other, br#"{"hook_event_name":"Stop"}"#);
        // PostToolBatch is folded into the state but not kept in the ring.
        let feed = server.events_since("t1", None);
        assert_eq!(feed.events.len(), 2);
        assert_eq!(feed.last_seq, 2);
        // A refused post (wrong token) adds nothing.
        server.accept("t1", "nope", br#"{"hook_event_name":"Stop"}"#);
        assert_eq!(server.events_since("t1", None).events.len(), 2);
        // A relaunch keeps the feed and its seq going.
        let token = server.register_tab("t1");
        server.accept("t1", &token, br#"{"hook_event_name":"SessionStart"}"#);
        assert_eq!(server.events_since("t1", Some(2)).events[0].seq, 3);

        server.forget_tab("t1");
        assert!(!server.has_ring("t1"));
        let gone = server.events_since("t1", None);
        assert!(gone.events.is_empty());
        assert_eq!(gone.last_seq, 0);
        // The other tab's ring is untouched.
        assert!(server.has_ring("t2"));
        assert_eq!(server.events_since("t2", None).events[0].event, "Stop");
    }

    #[test]
    fn events_since_unknown_tab_resets_the_cursor() {
        let server = HookServer::start().expect("listener");
        let unknown = server.events_since("nope", Some(42));
        assert_eq!((unknown.last_seq, unknown.gap), (0, true));
        assert!(unknown.events.is_empty());
        let unknown = server.events_since("nope", None);
        assert_eq!((unknown.last_seq, unknown.gap), (0, false));
        // A forgotten tab's id comes back with a new ring: the old cursor is stale.
        let token = server.register_tab("t1");
        for _ in 0..3 {
            server.accept("t1", &token, br#"{"hook_event_name":"Stop"}"#);
        }
        let old = server.events_since("t1", None).last_seq;
        server.forget_tab("t1");
        let token = server.register_tab("t1");
        server.accept("t1", &token, br#"{"hook_event_name":"SessionStart"}"#);
        let feed = server.events_since("t1", Some(old));
        assert!(feed.gap);
        assert_eq!(feed.last_seq, 1);
        assert_eq!(feed.events[0].event, "SessionStart");
    }

    #[test]
    fn events_since_survives_a_poisoned_lock() {
        let server = HookServer::start().expect("listener");
        let token = server.register_tab("t1");
        server.accept("t1", &token, br#"{"hook_event_name":"SessionStart"}"#);
        let shared = server.shared.clone();
        let _ = std::thread::spawn(move || {
            let _held = shared.lock().unwrap();
            panic!("poison the hook server's lock");
        })
        .join();
        assert!(server.shared.is_poisoned());
        let feed = server.events_since("t1", None);
        assert_eq!(feed.events.len(), 1);
        assert_eq!((feed.last_seq, feed.gap), (1, false));
    }

    #[test]
    fn subagent_stops_are_remembered_newest_last_and_bounded() {
        let mut state = TabHookState::default();
        state.apply(
            &json!({"hook_event_name": "SubagentStop", "agent_id": "a1"}),
            1,
        );
        state.apply(
            &json!({"hook_event_name": "SubagentStop", "agent_id": ""}),
            2,
        );
        state.apply(&json!({"hook_event_name": "SubagentStop"}), 3);
        state.apply(
            &json!({"hook_event_name": "SubagentStop", "agent_id": "a1"}),
            4,
        );
        assert_eq!(state.stopped_agents, [("a1".to_string(), 4)]);
        for i in 0..100u64 {
            let id = format!("b{i}");
            state.apply(
                &json!({"hook_event_name": "SubagentStop", "agent_id": id}),
                i,
            );
        }
        assert_eq!(state.stopped_agents.len(), MAX_STOPPED_AGENTS);
        assert_eq!(state.stopped_agents.last().unwrap().0, "b99");
        assert_eq!(state.stopped_agents[0].0, "b36");
        // Not serialized: the tab bar's shape is unchanged.
        assert!(serde_json::to_value(&state)
            .unwrap()
            .get("stoppedAgents")
            .is_none());
    }

    #[test]
    fn posts_with_a_wrong_or_old_token_are_refused() {
        let server = HookServer::start().unwrap();
        let token = server.register_tab("tab-a");
        let body = br#"{"hook_event_name":"UserPromptSubmit"}"#;
        assert_eq!(server.accept("tab-a", "nope", body), 403);
        assert_eq!(server.accept("tab-b", &token, body), 403, "another tab");
        assert_eq!(server.accept("tab-a", &token, b"not json"), 400);
        assert!(server.state("tab-a").is_none());
        assert_eq!(server.accept("tab-a", &token, body), 204);
        assert_eq!(
            server.state("tab-a").unwrap().activity,
            TabActivity::Working
        );
        let fresh = server.register_tab("tab-a");
        assert_eq!(
            server.accept("tab-a", &token, body),
            403,
            "relaunch drops the old token"
        );
        assert_eq!(server.accept("tab-a", &fresh, body), 204);
        server.forget_tab("tab-a");
        assert_eq!(server.accept("tab-a", &fresh, body), 403);
        assert!(same_token("abc", "abc") && !same_token("abc", "abd") && !same_token("ab", "abc"));
    }

    #[test]
    fn the_exit_of_the_current_launch_resets_the_tab_but_an_old_launch_does_not() {
        let server = HookServer::start().unwrap();
        let old = server.register_tab("tab-x");
        let work = br#"{"hook_event_name":"PreToolUse"}"#;
        assert_eq!(server.accept("tab-x", &old, work), 204);
        // A newer launch replaced the token: the old launch's exit is ignored.
        let current = server.register_tab("tab-x");
        assert_eq!(server.accept("tab-x", &current, work), 204);
        server.launch_exited("tab-x", &old);
        let state = server.state("tab-x").unwrap();
        assert_eq!(state.activity, TabActivity::Working);
        assert!(state.tool_running);
        server.launch_exited("tab-x", &current);
        let state = server.state("tab-x").unwrap();
        assert_eq!(state.activity, TabActivity::Unknown);
        assert!(!state.tool_running);
        assert_eq!(state.subagents_running, 0);
        assert_eq!(state.last_event.as_deref(), Some("PtyExit"));
        // A forgotten tab stays forgotten.
        server.forget_tab("tab-x");
        server.launch_exited("tab-x", &current);
        assert!(server.state("tab-x").is_none());
    }

    #[test]
    fn a_session_start_with_a_new_id_reaches_the_sink_once() {
        let server = HookServer::start().unwrap();
        let seen: Arc<Mutex<Vec<(String, String)>>> = Default::default();
        let into = Arc::clone(&seen);
        server.set_session_sink(Box::new(move |tab, session| {
            into.lock()
                .unwrap()
                .push((tab.to_string(), session.to_string()));
        }));
        let token = server.register_tab("tab-s");
        let a = "11111111-2222-4333-8444-555555555555";
        let b = "66666666-7777-4888-8999-000000000000";
        let start =
            |id: &str| format!(r#"{{"hook_event_name":"SessionStart","session_id":"{id}"}}"#);
        let other =
            |id: &str| format!(r#"{{"hook_event_name":"PostToolUse","session_id":"{id}"}}"#);
        // A wrong token calls nothing.
        assert_eq!(server.accept("tab-s", "nope", start(a).as_bytes()), 403);
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(server.accept("tab-s", &token, start(a).as_bytes()), 204);
        // The same id again, and other events with another id: nothing.
        assert_eq!(server.accept("tab-s", &token, start(a).as_bytes()), 204);
        assert_eq!(server.accept("tab-s", &token, other(b).as_bytes()), 204);
        assert_eq!(
            server.state("tab-s").unwrap().session_id.as_deref(),
            Some(a)
        );
        // A bad id is not a session.
        assert_eq!(
            server.accept("tab-s", &token, start("../x").as_bytes()),
            204
        );
        assert_eq!(server.accept("tab-s", &token, start(b).as_bytes()), 204);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                ("tab-s".to_string(), a.to_string()),
                ("tab-s".to_string(), b.to_string())
            ]
        );
    }

    #[test]
    fn the_forwarder_posts_over_http_and_fails_quietly() {
        let server = HookServer::start().unwrap();
        let token = server.register_tab("tab-h");
        let port = server.port.to_string();
        let payload = serde_json::to_vec(&real_permission_request()).unwrap();
        assert!(forward::forward(
            Some(&port),
            Some(&token),
            Some("tab-h"),
            &mut payload.as_slice()
        ));
        // The listener handles the post on its own thread.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while server.state("tab-h").is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            server.state("tab-h").unwrap().activity,
            TabActivity::NeedsYou
        );

        // No env, bad port, bad JSON, header injection, nobody listening:
        // all return quickly without an error.
        let started = std::time::Instant::now();
        assert!(!forward::forward(
            None,
            Some("t"),
            Some("x"),
            &mut &b"{}"[..]
        ));
        assert!(!forward::forward(
            Some("0"),
            Some("t"),
            Some("x"),
            &mut &b"{}"[..]
        ));
        assert!(!forward::forward(
            Some(&port),
            Some(&token),
            Some("tab-h"),
            &mut &b"{"[..]
        ));
        assert!(!forward::forward(
            Some(&port),
            Some("a\r\nX: y"),
            Some("tab-h"),
            &mut &b"{}"[..]
        ));
        let closed = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead = closed.local_addr().unwrap().port().to_string();
        drop(closed);
        assert!(!forward::forward(
            Some(&dead),
            Some("t"),
            Some("x"),
            &mut &b"{}"[..]
        ));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn requests_are_parsed_strictly() {
        let good = forward::request(9, "tok", "tab", "{}");
        let (tab, token, body) = parse_request(&mut good.as_bytes()).unwrap();
        assert_eq!(
            (tab.as_str(), token.as_str(), body.as_slice()),
            ("tab", "tok", &b"{}"[..])
        );
        assert!(parse_request(&mut &b"GET /hook HTTP/1.1\r\n\r\n"[..]).is_none());
        let many = format!("POST /hook HTTP/1.1\r\nX-Dcv2-Tab: t\r\nX-Dcv2-Token: k\r\nX-Pad: {}\r\nContent-Length: 2\r\n\r\n{{}}", "a".repeat(MAX_HEAD));
        assert!(
            parse_request(&mut many.as_bytes()).is_none(),
            "headers over 8 KiB"
        );
        let huge = format!(
            "POST /hook HTTP/1.1\r\nX-Dcv2-Tab: t\r\nX-Dcv2-Token: k\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert!(parse_request(&mut huge.as_bytes()).is_none());
        let settings = hook_settings("'/x/dcv2-hook'");
        assert_eq!(
            settings["hooks"]["Stop"][0]["hooks"][0]["command"],
            "'/x/dcv2-hook'"
        );
        assert_eq!(settings["hooks"].as_object().unwrap().len(), EVENTS.len());
    }
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn a_slow_request_is_cut_at_the_overall_deadline() {
        let server = HookServer::start().unwrap();
        let mut slow = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        let started = Instant::now();
        slow.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // A byte now and then never finishes the request line.
        while started.elapsed() < REQUEST_DEADLINE + Duration::from_millis(500) {
            if slow.write_all(b"P").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut answer = Vec::new();
        let _ = slow.read_to_end(&mut answer);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 400"),
            "{answer:?}"
        );
    }

    #[test]
    fn connections_over_the_cap_are_dropped() {
        let server = HookServer::start().unwrap();
        let held: Vec<TcpStream> = (0..MAX_CONNECTIONS)
            .map(|_| TcpStream::connect(("127.0.0.1", server.port)).unwrap())
            .collect();
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.live.load(Ordering::SeqCst) < MAX_CONNECTIONS && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.live.load(Ordering::SeqCst), MAX_CONNECTIONS);
        let mut extra = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        extra
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut buf = [0u8; 16];
        // Closed by the listener with no answer.
        assert!(matches!(extra.read(&mut buf), Ok(0) | Err(_)));
        assert!(server.live.load(Ordering::SeqCst) <= MAX_CONNECTIONS);
        drop(held);
    }
}

#[cfg(test)]
mod prefix_tests {
    use crate::observe::forward;

    #[test]
    fn a_payload_cut_at_the_input_cap_still_names_its_event() {
        let mut raw = br#"{"session_id":"de6a6329-de0f-49da-960b-f50fed9236e4","hook_event_name":"PostToolUse","tool_name":"Bash","tool_response":{"stdout":""#.to_vec();
        raw.resize(forward::MAX_INPUT as usize, b'x');
        let fields = forward::prefix_fields(&raw);
        assert_eq!(fields["hook_event_name"], "PostToolUse");
        assert_eq!(fields["tool_name"], "Bash");
        assert_eq!(fields["session_id"], "de6a6329-de0f-49da-960b-f50fed9236e4");
        assert!(fields.get("agent_id").is_none());
        let reduced = forward::reduce(&fields);
        assert_eq!(reduced["hook_event_name"], "PostToolUse");
    }
}

#[cfg(test)]
mod af11_tests {
    use super::*;
    use crate::observe::forward;
    use serde_json::json;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/fixtures/claude-2.1.287/hooks")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn apply(state: &mut TabHookState, file: &str) {
        state.apply(&forward::reduce(&fixture(file)), 10);
    }

    #[test]
    fn the_registered_events_are_the_old_twelve_plus_the_four_recorded() {
        assert_eq!(EVENTS.len(), 16);
        for name in [
            "PreCompact",
            "PostCompact",
            "PostToolBatch",
            "PostModelSwitch",
        ] {
            assert!(EVENTS.contains(&name), "{name}");
            assert!(fixture(&format!("{name}.json"))["hook_event_name"] == name);
        }
        for name in [
            "PreModelSwitch",
            "FileChanged",
            "CwdChanged",
            "PermissionDenied",
        ] {
            assert!(!EVENTS.contains(&name), "{name} is not registered");
        }
    }

    #[test]
    fn pre_and_post_compact_toggle_compacting() {
        let mut state = TabHookState::default();
        apply(&mut state, "PreCompact.json");
        assert!(state.compacting);
        assert_eq!(state.activity, TabActivity::Working);
        apply(&mut state, "PostCompact.json");
        assert!(!state.compacting);
    }

    #[test]
    fn post_model_switch_sets_the_model_and_a_new_session_clears_it() {
        let mut state = TabHookState::default();
        apply(&mut state, "PostModelSwitch.json");
        assert_eq!(state.model.as_deref(), Some("claude-haiku-4-5-20251001"));
        apply(&mut state, "SessionStart.json");
        assert_eq!(state.model, None);
    }

    #[test]
    fn post_tool_batch_ends_the_listed_tools() {
        let batch = forward::reduce(&fixture("PostToolBatch.json"));
        let ids: Vec<String> = batch["batch_tool_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(!ids.is_empty());
        let mut state = TabHookState::default();
        for id in &ids {
            state.apply(
                &json!({"hook_event_name": "PreToolUse", "tool_use_id": id}),
                1,
            );
        }
        state.apply(
            &json!({"hook_event_name": "PreToolUse", "tool_use_id": "other"}),
            1,
        );
        state.apply(&batch, 2);
        assert!(state.tool_running, "the unlisted tool still runs");
        assert_eq!(state.running_tools.len(), 1);
        state.apply(
            &json!({"hook_event_name": "PostToolUse", "tool_use_id": "other"}),
            3,
        );
        assert!(!state.tool_running);
    }

    #[test]
    fn a_post_tool_batch_cut_at_the_cap_forwards_no_ids_and_changes_nothing() {
        let cut = forward::prefix_fields(
            br#"{"session_id":"s","hook_event_name":"PostToolBatch","tool_calls":[{"tool_name":"Bash","tool_use_id":"t1","tool_inp"#,
        );
        assert!(cut.get("batch_tool_ids").is_none());
        let mut state = TabHookState::default();
        state.apply(
            &json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1"}),
            1,
        );
        state.apply(&cut, 2);
        assert!(state.tool_running, "nothing was removed");
    }

    #[test]
    fn every_recorded_fixture_reduces_to_kept_or_derived_keys_only() {
        for version in ["claude-2.1.287", "claude-2.1.326"] {
            every_fixture_reduces_to_kept_or_derived_keys_only(version);
        }
    }

    fn every_fixture_reduces_to_kept_or_derived_keys_only(version: &str) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/fixtures")
            .join(version)
            .join("hooks");
        let mut seen = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let raw = std::fs::read_to_string(&path).unwrap();
            // A `.jsonl` capture holds one payload per line (dcv2-009's real tool failures).
            let payloads: Vec<Value> = if path.extension().is_some_and(|e| e == "jsonl") {
                raw.lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect()
            } else {
                vec![serde_json::from_str(&raw).unwrap()]
            };
            for payload in payloads {
                let out = forward::reduce(&payload);
                for key in out.as_object().unwrap().keys() {
                    assert!(
                        forward::KEPT_FIELDS.contains(&key.as_str())
                            || key == "background_running"
                            || key == "batch_tool_ids"
                            || key == "is_interrupt",
                        "{path:?} forwards {key}"
                    );
                }
                let text = out.to_string();
                for banned in [
                    "compact_summary",
                    "custom_instructions",
                    "tool_input",
                    "tool_response",
                    "file_path",
                    "\"cwd\"",
                    "old_cwd",
                    "new_cwd",
                    "transcript_path",
                    "\"error\"",
                    "duration_ms",
                ] {
                    assert!(!text.contains(banned), "{path:?} forwards {banned}");
                }
            }
            seen += 1;
        }
        // 2.1.287 has 15 since its synthetic PermissionRequest gave way to the real 2.1.326 capture (dcv2-015).
        assert!(seen >= 15, "{version}: {seen} fixtures");
    }

    #[test]
    fn a_compaction_with_no_post_compact_is_cleared_by_the_next_turn_event() {
        for next in [
            json!({"hook_event_name": "Stop"}),
            json!({"hook_event_name": "StopFailure"}),
            json!({"hook_event_name": "UserPromptSubmit"}),
            json!({"hook_event_name": "PreToolUse", "tool_use_id": "t"}),
            json!({"hook_event_name": "SessionEnd"}),
            json!({"hook_event_name": "SessionStart"}),
        ] {
            let mut state = TabHookState::default();
            state.apply(&json!({"hook_event_name": "PreCompact"}), 1);
            assert!(state.compacting);
            state.apply(&next, 2);
            assert!(!state.compacting, "{next}");
        }
        let mut state = TabHookState::default();
        state.apply(&json!({"hook_event_name": "PreCompact"}), 1);
        state.exited();
        assert!(!state.compacting);
    }
}

/// Claude Code 2.1.326 (dcv2-001): the hook payloads recorded from one haiku
/// run whose sub-agent used a tool, a `/compact` of it and a `/model` switch.
#[cfg(test)]
mod claude_2_1_326_tests {
    use super::*;
    use crate::observe::forward;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/fixtures/claude-2.1.326/hooks")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{path:?}: {e}"))
    }

    fn apply(state: &mut TabHookState, file: &str) {
        state.apply(&forward::reduce(&fixture(file)), 10);
    }

    #[test]
    fn fixtures_2_1_326_hook_payloads() {
        // Each file is the event its name starts with, with the fields the app reads.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/fixtures/claude-2.1.326/hooks");
        let mut events = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            let event = name.split('.').next().unwrap().to_string();
            if name.ends_with(".jsonl") {
                // A live capture (dcv2-009): one payload per line, the named event among them.
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("src/fixtures/claude-2.1.326/hooks")
                    .join(&name);
                let mut found = false;
                for line in std::fs::read_to_string(path).unwrap().lines() {
                    let payload: Value = serde_json::from_str(line).unwrap();
                    assert!(payload["session_id"].is_string(), "{name}");
                    found |= payload["hook_event_name"] == event.as_str();
                }
                assert!(found, "{name} has no {event}");
                events.push(event);
                continue;
            }
            let payload = fixture(&name);
            assert_eq!(payload["hook_event_name"], event.as_str(), "{name}");
            assert!(payload["session_id"].is_string(), "{name}");
            events.push(event);
        }
        // Every registered event `-p` can fire was recorded (PostToolUseFailure from a failing `cat`, dcv2-009);
        // PermissionRequest is a live tab's capture (dcv2-015); Notification and StopFailure need one too.
        assert!(events.iter().any(|e| e == "PostToolUseFailure"));
        for event in EVENTS {
            let live_only = ["Notification", "PermissionRequest", "StopFailure"];
            if !live_only.contains(event) {
                assert!(events.iter().any(|e| e == event), "{event} not recorded");
            }
        }
        assert_eq!(
            fixture("SubagentStart.json")["agent_type"],
            "dcv2:plan-reviewer"
        );
        assert!(fixture("Stop.json")["background_tasks"].is_array());
        assert!(fixture("SubagentStop.json")["background_tasks"].is_array());
        let post = forward::reduce(&fixture("PostToolUse.json"));
        assert_eq!(post["tool_name"], "Agent");
        assert!(!post.to_string().contains("Self-test only"), "{post}");
        assert!(forward::reduce(&fixture("UserPromptSubmit.json"))
            .get("prompt")
            .is_none());

        // The recorded session, in the order Claude Code sent it. On 2.1.326
        // the sub-agent's report comes back as a second UserPromptSubmit.
        let mut state = TabHookState::default();
        for (file, want) in [
            ("SessionStart.json", TabActivity::Waiting),
            ("UserPromptSubmit.json", TabActivity::Working),
            ("PreToolUse.json", TabActivity::Working),
            ("SubagentStart.json", TabActivity::Working),
            ("PreToolUse.subagent.json", TabActivity::Working),
            ("PostToolUse.subagent.json", TabActivity::Working),
            ("PostToolBatch.subagent.json", TabActivity::Working),
            ("SubagentStop.json", TabActivity::Working),
            ("PostToolUse.json", TabActivity::Working),
            ("PostToolBatch.json", TabActivity::Working),
            ("UserPromptSubmit.handback.json", TabActivity::Working),
            ("Stop.json", TabActivity::Waiting),
        ] {
            apply(&mut state, file);
            assert_eq!(state.activity, want, "{file}");
        }
        assert!(!state.tool_running);
        assert_eq!(state.subagents_running, 0);

        // `/compact`: an internal sub-agent stops (it never started) and a
        // SessionStart (source `compact`) comes before PostCompact.
        let mut state = TabHookState::default();
        apply(&mut state, "PreCompact.json");
        assert!(state.compacting);
        apply(&mut state, "SubagentStop.compact.json");
        assert_eq!(state.subagents_running, 0);
        assert_eq!(fixture("SubagentStop.compact.json")["agent_type"], "");
        apply(&mut state, "SessionStart.compact.json");
        apply(&mut state, "PostCompact.json");
        assert!(!state.compacting);

        let mut state = TabHookState::default();
        apply(&mut state, "PostModelSwitch.json");
        assert_eq!(state.model.as_deref(), Some("claude-sonnet-5-5"));
    }

    /// dcv2-004 needs this: on 2.1.326 a tool hook fired inside a sub-agent
    /// names that sub-agent; one fired by the main agent names none.
    #[test]
    fn subagent_tool_hooks_carry_agent_id() {
        let start = fixture("SubagentStart.json");
        let id = start["agent_id"].as_str().unwrap();
        for file in [
            "PreToolUse.subagent.json",
            "PostToolUse.subagent.json",
            "PostToolBatch.subagent.json",
        ] {
            let payload = fixture(file);
            assert_eq!(payload["agent_id"], id, "{file}");
            assert_eq!(payload["agent_type"], "dcv2:plan-reviewer", "{file}");
            assert_eq!(
                forward::reduce(&payload)["agent_id"],
                id,
                "{file} is forwarded"
            );
        }
        assert_eq!(fixture("PreToolUse.subagent.json")["tool_name"], "Read");
        for file in ["PreToolUse.json", "PostToolUse.json", "PostToolBatch.json"] {
            let payload = fixture(file);
            assert!(payload.get("agent_id").is_none(), "{file}");
            assert!(payload.get("agent_type").is_none(), "{file}");
        }
    }
}
