//! P3b: watching a dcv2 run from Claude Code's own signals.
//!
//! - A2: the session log tailer (`tail`, `transcript`) and the hook
//!   forwarder (`forward` in the `dcv2-hook` binary, `hooks` in the app).
//! - R9: tokens, $ estimate and minutes per stage (`price`, `transcript`).
//! - R2: the watchdog (`watchdog`) with Nudge and Resume.
//! - A4: the context meter (`transcript`) and check-output trimming (`trim`).
//! - R3: the pinned Claude Code range and the haiku self-test (`version`).
//!
//! Nothing here writes under the account's config folder.

// The `dcv2-hook` binary's code; the app uses its constants and its tests.
pub mod attention;
#[allow(dead_code)]
pub mod forward;
pub mod hooks;
pub mod notify;
pub mod price;
pub mod push;
pub mod swarm;
// The tailer moved to `flight::tail`; the old path keeps working.
pub use crate::flight::tail;
pub mod transcript;
pub mod trim;
pub mod version;
pub mod watchdog;

use crate::store::{SettingsStore, StateStore};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

/// The hook listener (None when it could not bind) and one session tracker
/// per tab.
pub struct ObserveState {
    pub hooks: Option<hooks::HookServer>,
    trackers: Mutex<HashMap<String, (String, transcript::SessionTracker)>>,
}

impl ObserveState {
    pub fn start() -> Self {
        let hooks = match hooks::HookServer::start() {
            Ok(server) => Some(server),
            Err(err) => {
                eprintln!("DCTerminalv2: hook listener not started: {err}");
                None
            }
        };
        Self {
            hooks,
            trackers: Mutex::new(HashMap::new()),
        }
    }
}

/// The sink for new session ids (`HookServer::set_session_sink`): saves a
/// tab's new session (a `/clear`) so a restart resumes it. Holds the state
/// store's lock only, never the hook server's.
pub fn session_sink(app: &AppHandle) -> hooks::SessionSink {
    let app = app.clone();
    Box::new(move |tab_id, session_id| {
        let Some(store) = app.try_state::<Mutex<StateStore>>() else {
            return;
        };
        if let Err(err) = save_session(&store, tab_id, session_id) {
            eprintln!("DCTerminalv2: could not save the new session of a tab: {err}");
            return;
        }
        // A run tab's new session also goes in the run's record (no store
        // lock held while the file is written).
        let tab = store
            .lock()
            .ok()
            .and_then(|state| state.tab_by_id(tab_id).cloned());
        if let Some(tab) = tab {
            if let Some(config_dir) = tab.claude_config_dir.clone() {
                crate::run::record::note_session(&data_dir(&app), &tab, session_id, &config_dir);
            }
        }
    })
}

/// Saves `session_id` as the tab's session, under the account folder the
/// tab already has. A tab that is gone or has no folder (it never ran
/// Claude) is left alone.
fn save_session(store: &Mutex<StateStore>, tab_id: &str, session_id: &str) -> Result<(), String> {
    let mut state = store.lock().map_err(|err| err.to_string())?;
    let Some(config_dir) = state
        .tab_by_id(tab_id)
        .and_then(|tab| tab.claude_config_dir.clone())
    else {
        return Ok(());
    };
    state.remember_claude_session(tab_id, session_id, &config_dir)
}

/// The `hooks` settings value, the env, and the token of one dcv2 tab launch
/// (for `HookServer::launch_exited`).
pub type LaunchHooks = (Value, Vec<(String, String)>, String);

/// The hooks for one dcv2 tab launch. None
/// when the listener or the `dcv2-hook` binary is missing (the tab then
/// runs without per-tab state; nothing else changes).
pub fn launch_hooks(app: &AppHandle, tab_id: &str) -> Option<LaunchHooks> {
    let state = app.try_state::<ObserveState>()?;
    let server = state.hooks.as_ref()?;
    let exe = std::env::current_exe().ok();
    let bin = hooks::forwarder_path(
        std::env::var("DCV2_HOOK_BIN").ok().as_deref(),
        exe.as_deref(),
    )?;
    let token = server.register_tab(tab_id);
    let env = vec![
        (forward::TAB_ENV.to_string(), tab_id.to_string()),
        (forward::PORT_ENV.to_string(), server.port.to_string()),
        (forward::TOKEN_ENV.to_string(), token.clone()),
    ];
    Some((hooks::hook_settings(&hooks::quoted(&bin)), env, token))
}

/// The app's `--settings` keys: the status line (when any) plus `hooks`.
pub fn with_hooks(usage: Option<Value>, hooks: Option<&Value>) -> Option<Value> {
    match (usage, hooks) {
        (usage, None) => usage,
        (Some(Value::Object(mut map)), Some(Value::Object(extra))) => {
            map.extend(extra.clone());
            Some(Value::Object(map))
        }
        (_, Some(hooks)) => Some(hooks.clone()),
    }
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TabObservation {
    /// From hook events; None before the first one (or with no forwarder).
    pub hook: Option<hooks::TabHookState>,
    pub hooks_active: bool,
    /// The tab's launch got the hook forwarder (false: `dcv2-hook` missing).
    pub hooks_installed: bool,
    pub transcript_found: bool,
    pub context: Option<transcript::ContextMeter>,
    pub subagents: Vec<transcript::SubagentInfo>,
    pub usage: Option<transcript::UsageSummary>,
    pub stall: Option<watchdog::Stall>,
    /// The run (or tab) has waited for you longer than the watchdog minutes.
    pub waiting: Option<watchdog::Waiting>,
}

/// status.json's `stage` and `waitingFor`, and when it last changed.
fn status_signals(run_dir: &Path) -> (Option<String>, bool, Option<std::time::SystemTime>) {
    let file = run_dir.join("status.json");
    let changed = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    let value = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let stage = value
        .as_ref()
        .and_then(|v| v["stage"].as_str().map(str::to_string));
    let waiting = value
        .as_ref()
        .is_some_and(|v| v["waitingFor"].as_str().is_some_and(|w| !w.is_empty()));
    (stage, waiting, changed)
}

fn timeline(run_dir: &Path) -> Vec<(i64, String)> {
    let text = std::fs::read_to_string(run_dir.join("log.md")).unwrap_or_default();
    crate::run::status::parse_log(&text)
        .into_iter()
        .filter_map(|line| {
            let at = transcript::parse_time_ms(line.time.as_deref()?)?;
            Some((at, line.stage?))
        })
        .collect()
}

/// Everything the panel shows for one tab (and its run, when it has one).
pub fn observe(
    tracker: &mut transcript::SessionTracker,
    run_dir: Option<&Path>,
    hook: Option<&hooks::TabHookState>,
    watchdog_minutes: u32,
    now: std::time::SystemTime,
) -> TabObservation {
    tracker.poll();
    let mut out = TabObservation {
        transcript_found: tracker.session_file.is_some(),
        context: tracker.context(),
        subagents: tracker.subagents(),
        ..Default::default()
    };
    if let Some(hook) = hook {
        swarm::end_stopped(&mut out.subagents, &hook.stopped_agents);
    }
    let at = |ms: u64| std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms);
    let mut input = watchdog::WatchInput {
        transcript_written: tracker.last_write,
        activity: hook.map(|h| h.activity),
        tool_running: hook.is_some_and(|h| h.tool_running),
        compacting: hook.is_some_and(|h| h.compacting),
        hook_updated: hook.and_then(|h| h.updated_ms).map(at),
        activity_since: hook.and_then(|h| h.activity_since_ms).map(at),
        ..Default::default()
    };
    if let Some(dir) = run_dir {
        let (stage, waiting_for, changed) = status_signals(dir);
        input.status_changed = changed;
        input.waiting_for = waiting_for;
        input.finished = matches!(stage.as_deref(), None | Some("done") | Some("failed"));
        out.usage = Some(tracker.summary(&timeline(dir), stage.as_deref().unwrap_or("start")));
        out.stall = watchdog::check(now, &input, watchdog_minutes);
    } else {
        out.usage = Some(tracker.summary(&[], "session"));
    }
    out.waiting = watchdog::waiting(now, &input, watchdog_minutes);
    out
}

fn data_dir(app: &AppHandle) -> PathBuf {
    crate::data_dir::app_data_dir(app).path
}

#[tauri::command]
pub async fn observe_tab(app: AppHandle, tab_id: String) -> Result<TabObservation, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let tab = {
            let state = app.state::<Mutex<StateStore>>();
            let state = state.lock().map_err(|e| e.to_string())?;
            state.tab_by_id(&tab_id).cloned()
        }
        .ok_or_else(|| format!("unknown tab: {tab_id}"))?;
        let minutes = {
            let settings = app.state::<Mutex<SettingsStore>>();
            let settings = settings.lock().map_err(|e| e.to_string())?;
            settings.run().watchdog_minutes
        };
        observe_tab_now(&app, &tab, minutes)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Everything `observe_tab` shows for `tab`, read now (blocking: it follows
/// the session log). No store lock is held by the caller. The attention
/// detector (`attention.rs`) calls this too, so the panel and the detector
/// share one verdict and one set of trackers.
pub fn observe_tab_now(
    app: &AppHandle,
    tab: &crate::store::TabRecord,
    minutes: u32,
) -> Result<TabObservation, String> {
    let tab_id = tab.id.clone();
    let observe_state = app.state::<ObserveState>();
    let hook = observe_state.hooks.as_ref().and_then(|h| h.state(&tab_id));
    let installed = observe_state
        .hooks
        .as_ref()
        .is_some_and(|h| h.has_tab(&tab_id));
    let run_dir = tab
        .launch
        .as_ref()
        .and_then(|l| l.run_dir.as_deref())
        .and_then(|d| crate::run::checked_run_dir(&data_dir(app), d).ok());
    // A `/clear` (or a resume that forks) moves Claude to a new session;
    // SessionStart's session id says which log to follow.
    let session = hook
        .as_ref()
        .and_then(|h| h.session_id.clone())
        .or_else(|| tab.claude_session_id.clone())
        .unwrap_or_default();
    let mut trackers = observe_state.trackers.lock().map_err(|e| e.to_string())?;
    let fresh = trackers
        .get(&tab_id)
        .is_none_or(|(id, t)| id != &session || t.session_file.is_none());
    if fresh {
        let file = tab.claude_config_dir.as_deref().and_then(|config| {
            crate::claude_session_log::find_session_log(Path::new(config), &session)
        });
        let tracker = file
            .map(transcript::SessionTracker::for_file)
            .unwrap_or_default();
        trackers.insert(tab_id.clone(), (session, tracker));
    }
    let (_, tracker) = trackers.get_mut(&tab_id).expect("inserted");
    let mut out = observe(
        tracker,
        run_dir.as_deref(),
        hook.as_ref(),
        minutes,
        std::time::SystemTime::now(),
    );
    out.hooks_active = hook.is_some();
    out.hooks_installed = installed;
    out.hook = hook;
    Ok(out)
}

/// A closed tab's token and session tracker go.
pub fn forget_tab(app: &AppHandle, tab_id: &str) {
    forget_tabs(app, &[tab_id.to_string()]);
}

/// The tabs' hook tokens, hook states and session trackers go (a closed
/// tab, or every tab of a destroyed window). Takes no store lock.
pub fn forget_tabs(app: &AppHandle, tab_ids: &[String]) {
    if let Some(state) = app.try_state::<ObserveState>() {
        state.forget(tab_ids);
    }
}

impl ObserveState {
    /// Forgets each tab's hook token, hook state and tracker, and those of
    /// its second pane (`<tab id>:p2`). One tab's id never reaches another's.
    fn forget(&self, tab_ids: &[String]) {
        for tab_id in tab_ids {
            for id in [tab_id.clone(), crate::store::second_pane_id(tab_id)] {
                if let Some(hooks) = &self.hooks {
                    hooks.forget_tab(&id);
                }
                if let Ok(mut trackers) = self.trackers.lock() {
                    trackers.remove(&id);
                }
            }
        }
    }
}

/// The tab's recent agent-relevant hook events newer than `since_seq`
/// (Swarm S2): the live feed of the Swarm page. Pass the answer's
/// `lastSeq` back as the next `sinceSeq`; `gap` says events were dropped
/// in between. An unknown tab (or no listener) answers an empty feed.
#[tauri::command]
pub fn swarm_tab(
    state: tauri::State<ObserveState>,
    tab_id: String,
    since_seq: Option<u64>,
) -> swarm::SwarmFeed {
    match &state.hooks {
        Some(hooks) => hooks.events_since(&tab_id, since_seq),
        None => swarm::SwarmFeed {
            last_seq: since_seq.unwrap_or(0),
            ..Default::default()
        },
    }
}

/// Every tab's hook state, for the tab bar.
#[tauri::command]
pub fn observe_tabs(state: tauri::State<ObserveState>) -> HashMap<String, hooks::TabHookState> {
    state.hooks.as_ref().map(|h| h.states()).unwrap_or_default()
}

/// R2 Nudge: types `continue from status.json`, then Enter, into the tab.
/// Only ever called from your click.
#[tauri::command]
pub async fn nudge_tab(app: AppHandle, tab_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let activity = app
            .state::<ObserveState>()
            .hooks
            .as_ref()
            .and_then(|h| h.state(&tab_id))
            .map(|s| s.activity);
        if let Some(why) = watchdog::nudge_refusal(activity) {
            return Err(why.to_string());
        }
        let registry = app.state::<Mutex<crate::pty::PtyRegistry>>();
        crate::pty::write_to_tab(&registry, &tab_id, watchdog::NUDGE_TEXT.as_bytes())?;
        // Apart, so Claude's input box takes the Enter as a submit, not as
        // part of a paste.
        std::thread::sleep(std::time::Duration::from_millis(150));
        crate::pty::write_to_tab(&registry, &tab_id, b"\r")
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeVersionStatus {
    pub version: Option<String>,
    /// `ok`, `below`, `above` or `unknown`.
    pub range: String,
    pub min: String,
    pub max_tested: String,
    pub selftest: Option<version::SelfTest>,
    pub selftest_wanted: bool,
}

fn window_provider(
    app: &AppHandle,
    window_id: Option<&str>,
) -> Result<crate::provider::ClaudeProvider, String> {
    let account = {
        let state = app.state::<Mutex<StateStore>>();
        let state = state.lock().map_err(|e| e.to_string())?;
        let window = window_id
            .map(str::to_string)
            .unwrap_or_else(|| state.focus_window().to_string());
        state.account_for_window(&window)
    };
    let settings = app.state::<Mutex<SettingsStore>>();
    let settings = settings.lock().map_err(|e| e.to_string())?;
    Ok(crate::provider::ClaudeProvider::for_account(
        settings.claude(),
        &account,
    ))
}

#[tauri::command]
pub async fn claude_version_status(
    app: AppHandle,
    window_id: Option<String>,
) -> Result<ClaudeVersionStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let provider = window_provider(&app, window_id.as_deref())?;
        let detected = provider.detect().version;
        let last = version::read_selftest(&data_dir(&app));
        Ok(ClaudeVersionStatus {
            range: version::range_state(detected.as_deref()).to_string(),
            selftest_wanted: version::selftest_wanted(detected.as_deref(), last.as_ref()),
            version: detected,
            min: version::version_text(version::CLAUDE_MIN),
            max_tested: version::version_text(version::CLAUDE_MAX_TESTED),
            selftest: last,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

static SELFTEST_RUNNING: Mutex<bool> = Mutex::new(false);

/// R3: one click runs the haiku self-test; the result is kept in app data.
#[tauri::command]
pub async fn run_claude_selftest(
    app: AppHandle,
    window_id: Option<String>,
) -> Result<version::SelfTest, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let provider = window_provider(&app, window_id.as_deref())?;
        selftest_with(&app, provider)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// R3 with one account's Claude (the banner's window account, or a run's
/// account for a typed request), at most one at a time.
pub fn selftest_with(
    app: &AppHandle,
    provider: crate::provider::ClaudeProvider,
) -> Result<version::SelfTest, String> {
    {
        let mut running = SELFTEST_RUNNING.lock().map_err(|e| e.to_string())?;
        if *running {
            return Err("The self-test is already running.".into());
        }
        *running = true;
    }
    let result = (|| {
        let program =
            crate::provider::claude_detect::resolve_claude(provider.claude_path.as_deref())
                .ok_or_else(|| provider.missing_message())?;
        let cli = crate::provider::claude_detect::unwrap_windows_shim(&program);
        let plugin =
            crate::run::plugin_dir_for(app).ok_or("The dcv2 plugin folder was not found.")?;
        let data = data_dir(app);
        let work = std::env::temp_dir().join(format!("dcv2-selftest-{}", uuid::Uuid::new_v4()));
        let mut result = version::run_selftest(
            &cli.program,
            &cli.prefix_args,
            &provider.env(),
            &plugin,
            &work,
            version::SELFTEST_TIMEOUT,
        );
        if result.version.is_none() {
            result.version = provider.detect().version;
        }
        version::write_selftest(&data, &result)?;
        Ok(result)
    })();
    if let Ok(mut running) = SELFTEST_RUNNING.lock() {
        *running = false;
    }
    result
}

/// The app's check output of one PR, trimmed (A4).
#[tauri::command]
pub async fn read_check_log(
    app: AppHandle,
    run_dir: String,
    pr_id: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = crate::run::checked_run_dir(&data_dir(&app), &run_dir)?;
        if !crate::run::status::valid_pr_id(&pr_id) {
            return Err("not a PR id".into());
        }
        let file = dir.join("logs").join(format!("{pr_id}-app-check.txt"));
        let bytes = std::fs::read(&file).map_err(|_| "No check output yet.".to_string())?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(trim::trim_output(&text, trim::HEAD, trim::TAIL))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use serde_json::json;
    use std::time::{Duration, SystemTime};

    /// dcv2-003 gap: a background agent spawned by a sub-agent gets its
    /// completion notice as text in its spawner's log, which is never read
    /// as a notification. Its SubagentStop hook ends it instead.
    #[test]
    fn nested_background_subagent_stops_on_subagentstop() {
        let mut tracker = transcript::SessionTracker::default();
        let spawn = |id: &str, background: bool| {
            json!({"type": "assistant", "timestamp": "2026-12-05T10:00:00Z",
                "message": {"content": [{"type": "tool_use", "name": "Agent", "id": id,
                    "input": {"subagent_type": "general-purpose", "description": "d",
                        "run_in_background": background}}]}})
        };
        let result = |id: &str, agent: &str, status: &str| {
            json!({"type": "user", "timestamp": "2026-12-05T10:00:01Z",
                "toolUseResult": {"agentId": agent, "status": status},
                "message": {"content": [{"type": "tool_result", "tool_use_id": id}]}})
        };
        // The main session runs a1 in the foreground; a1 starts a2 in the background.
        tracker.take_line(&spawn("toolu_a1", false), None);
        tracker.take_line(&result("toolu_a1", "a1", "async_launched"), None);
        tracker.take_line(&spawn("toolu_a2", true), Some("a1"));
        tracker.take_line(&result("toolu_a2", "a2", "async_launched"), Some("a1"));
        // a2's notice arrives in a1's log as text: not read.
        tracker.take_line(
            &json!({"type": "user", "message": {"content":
                "<task-notification>\n<tool-use-id>toolu_a2</tool-use-id>\n<status>completed</status>\n</task-notification>"}}),
            Some("a1"),
        );
        let status = |out: &TabObservation, agent: &str| {
            let sub = out
                .subagents
                .iter()
                .find(|s| s.agent_id.as_deref() == Some(agent))
                .expect(agent)
                .clone();
            (sub.status, sub.finished_ms)
        };
        let now = SystemTime::now();
        let mut hook = hooks::TabHookState::default();
        hook.apply(
            &json!({"hook_event_name": "SubagentStart", "agent_id": "a2"}),
            10,
        );
        let out = observe(&mut tracker, None, Some(&hook), 10, now);
        assert_eq!(status(&out, "a2"), ("running".into(), None));
        // Another agent's stop leaves a2 running.
        hook.apply(
            &json!({"hook_event_name": "SubagentStop", "agent_id": "zz"}),
            20,
        );
        let out = observe(&mut tracker, None, Some(&hook), 10, now);
        assert_eq!(status(&out, "a2"), ("running".into(), None));
        // Its own stop: done, at the stop's time.
        let stop = forward::reduce(&json!({"hook_event_name": "SubagentStop",
            "session_id": "s", "agent_id": "a2", "agent_type": "general-purpose",
            "last_assistant_message": "x", "background_tasks": []}));
        hook.apply(&stop, 1_764_928_830_000);
        let out = observe(&mut tracker, None, Some(&hook), 10, now);
        assert_eq!(
            status(&out, "a2"),
            ("completed".into(), Some(1_764_928_830_000))
        );
        // The tracker itself is unchanged: a later real notice still wins.
        assert_eq!(
            tracker
                .subagents()
                .iter()
                .find(|s| s.agent_id.as_deref() == Some("a2"))
                .unwrap()
                .status,
            "running"
        );
        // Without hook state nothing changes.
        let out = observe(&mut tracker, None, None, 10, now);
        assert_eq!(status(&out, "a2").0, "running");
    }

    #[test]
    fn forgetting_tabs_drops_their_token_state_and_tracker() {
        let state = ObserveState::start();
        let hooks = state.hooks.as_ref().expect("listener");
        let mut tokens = Vec::new();
        for tab in ["a", "b", "keep"] {
            let token = hooks.register_tab(tab);
            assert_eq!(
                hooks.accept(tab, &token, br#"{"hook_event_name":"UserPromptSubmit"}"#),
                204
            );
            state
                .trackers
                .lock()
                .unwrap()
                .insert(tab.to_string(), ("s".into(), Default::default()));
            tokens.push(token);
        }
        state.forget(&["a".to_string(), "b".to_string()]);
        for tab in ["a", "b"] {
            assert!(!hooks.has_tab(tab));
            assert!(hooks.state(tab).is_none());
            assert!(!state.trackers.lock().unwrap().contains_key(tab));
        }
        assert_eq!(hooks.accept("a", &tokens[0], b"{}"), 403);
        assert!(hooks.has_tab("keep") && hooks.state("keep").is_some());
        assert!(state.trackers.lock().unwrap().contains_key("keep"));
    }

    #[test]
    fn forgetting_a_tab_forgets_both_panes_and_a_pane_never_touches_the_other() {
        let state = ObserveState::start();
        let hooks = state.hooks.as_ref().expect("listener").clone();
        // The tab's own terminal and its second pane have separate tokens,
        // hook states and trackers.
        let first = hooks.register_tab("tab_1");
        let second = hooks.register_tab("tab_1:p2");
        assert_eq!(
            hooks.accept(
                "tab_1",
                &first,
                br#"{"hook_event_name":"PermissionRequest"}"#
            ),
            204
        );
        assert_eq!(
            hooks.accept(
                "tab_1:p2",
                &second,
                br#"{"hook_event_name":"UserPromptSubmit"}"#
            ),
            204
        );
        assert_eq!(
            hooks.state("tab_1").unwrap().activity,
            hooks::TabActivity::NeedsYou
        );
        assert_eq!(
            hooks.state("tab_1:p2").unwrap().activity,
            hooks::TabActivity::Working
        );
        // The second pane's token is not the first pane's.
        assert_eq!(hooks.accept("tab_1", &second, b"{}"), 403);
        // Opening the second pane again (a new token) leaves the first alone.
        let again = hooks.register_tab("tab_1:p2");
        assert_ne!(again, second);
        assert_eq!(
            hooks.state("tab_1").unwrap().activity,
            hooks::TabActivity::NeedsYou
        );
        assert!(hooks.has_tab("tab_1"));
        for id in ["tab_1", "tab_1:p2", "tab_2"] {
            state
                .trackers
                .lock()
                .unwrap()
                .insert(id.to_string(), ("s".into(), Default::default()));
        }
        hooks.register_tab("tab_2");
        state.forget(&["tab_1".to_string()]);
        assert!(!hooks.has_tab("tab_1") && !hooks.has_tab("tab_1:p2"));
        assert!(hooks.state("tab_1").is_none() && hooks.state("tab_1:p2").is_none());
        let trackers = state.trackers.lock().unwrap();
        assert!(!trackers.contains_key("tab_1") && !trackers.contains_key("tab_1:p2"));
        assert!(trackers.contains_key("tab_2"), "another tab is untouched");
        assert!(hooks.has_tab("tab_2"));
    }

    #[test]
    fn a_new_session_is_saved_under_the_tabs_account_folder() {
        use crate::store::TabKind;
        let dir = TempDir::new("observe_session_sink");
        let mut state = StateStore::open_path(dir.join("state.json")).unwrap();
        let tab = state
            .create_tab(&dir.path().display().to_string(), TabKind::Claude)
            .unwrap();
        let old = "11111111-2222-4333-8444-555555555555";
        let new = "66666666-7777-4888-8999-000000000000";
        state.remember_claude_session(&tab, old, "/cfg/a").unwrap();
        let store = Mutex::new(state);
        save_session(&store, &tab, new).unwrap();
        let state = store.lock().unwrap();
        let record = state.tab_by_id(&tab).unwrap();
        assert_eq!(record.claude_session_id.as_deref(), Some(new));
        assert_eq!(record.claude_config_dir.as_deref(), Some("/cfg/a"));
        drop(state);
        // A tab that is gone, or never had a folder, is left alone.
        save_session(&store, "gone", new).unwrap();
        let mut state = store.lock().unwrap();
        let bare = state
            .create_tab(&dir.path().display().to_string(), TabKind::Claude)
            .unwrap();
        drop(state);
        save_session(&store, &bare, new).unwrap();
        let state = store.lock().unwrap();
        assert_eq!(state.tab_by_id(&bare).unwrap().claude_session_id, None);
    }

    #[test]
    fn hooks_are_laid_over_the_status_line_settings() {
        let hooks = hooks::hook_settings("'/x/dcv2-hook'");
        let usage = json!({"statusLine": {"type": "command"}});
        let merged = with_hooks(Some(usage.clone()), Some(&hooks)).unwrap();
        assert_eq!(merged["statusLine"]["type"], "command");
        assert!(merged["hooks"]["Stop"].is_array());
        assert_eq!(with_hooks(None, Some(&hooks)), Some(hooks.clone()));
        assert_eq!(with_hooks(Some(usage.clone()), None), Some(usage));
        // And the plugin's own hooks survive the launch merge.
        let dir = TempDir::new("observe_merge");
        let file = dir.join("settings.json");
        std::fs::write(
            &file,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"plugin"}]}]}}"#,
        )
        .unwrap();
        let all = crate::run::launch::merged_settings(file.to_str(), Some(hooks)).unwrap();
        assert_eq!(all["hooks"]["Stop"].as_array().unwrap().len(), 2);
    }

    /// dcv2-003 (S1): a plain Claude tab (no Eagle-Eye run folder) still lists
    /// its sub-agents with their numbers, and its usage has one "session" stage.
    #[test]
    fn observe_tab_without_run_dir_lists_subagents() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "src/fixtures/claude-2.1.326/projects/-work-toy/e20f332a-71c8-464c-ab47-da521d623152.jsonl",
        );
        let mut tracker = transcript::SessionTracker::for_file(file);
        let seen = observe(&mut tracker, None, None, 10, SystemTime::now());
        assert!(seen.transcript_found);
        assert_eq!(seen.subagents.len(), 1, "{:?}", seen.subagents);
        let sub = &seen.subagents[0];
        assert_eq!(sub.agent_type, "dcv2:plan-reviewer");
        assert_eq!(sub.model.as_deref(), Some("claude-haiku-5-5"));
        assert!(sub.total_tokens > 0 && sub.cost_usd.is_some());
        let usage = seen.usage.as_ref().unwrap();
        let stages: Vec<&str> = usage.stages.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(stages, ["session"]);
        assert!(seen.stall.is_none(), "no run, no stall check");
        let json = serde_json::to_value(&seen).unwrap();
        assert_eq!(json["subagents"][0]["model"], json!("claude-haiku-5-5"));
    }

    #[test]
    fn a_quiet_run_shows_a_stall_and_a_waiting_one_does_not() {
        let dir = TempDir::new("observe_run");
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(
            run.join("status.json"),
            r#"{"stage":"building","waitingFor":null}"#,
        )
        .unwrap();
        std::fs::write(
            run.join("log.md"),
            "2026-10-22T10:00:00Z building PR1 started\n",
        )
        .unwrap();
        let mut tracker = transcript::SessionTracker::default();
        let later = SystemTime::now() + Duration::from_secs(11 * 60);
        let seen = observe(&mut tracker, Some(&run), None, 10, later);
        assert_eq!(seen.stall.unwrap().threshold, 10);
        assert!(!seen.transcript_found);
        assert!(
            observe(&mut tracker, Some(&run), None, 10, SystemTime::now())
                .stall
                .is_none()
        );
        std::fs::write(
            run.join("status.json"),
            r#"{"stage":"plan-approval","waitingFor":"plan-approval"}"#,
        )
        .unwrap();
        assert!(observe(&mut tracker, Some(&run), None, 10, later)
            .stall
            .is_none());
        let asking = hooks::TabHookState {
            activity: hooks::TabActivity::NeedsYou,
            ..Default::default()
        };
        std::fs::write(
            run.join("status.json"),
            r#"{"stage":"building","waitingFor":null}"#,
        )
        .unwrap();
        assert!(observe(&mut tracker, Some(&run), Some(&asking), 10, later)
            .stall
            .is_none());
        assert!(watchdog::nudge_refusal(Some(hooks::TabActivity::NeedsYou)).is_some());
        assert!(watchdog::nudge_refusal(None).is_none());
        std::fs::write(run.join("status.json"), r#"{"stage":"done"}"#).unwrap();
        assert!(observe(&mut tracker, Some(&run), None, 10, later)
            .stall
            .is_none());
    }

    #[test]
    fn a_compacting_tab_is_held_off_until_twice_the_threshold() {
        let dir = TempDir::new("observe_compacting");
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(
            run.join("status.json"),
            r#"{"stage":"building","waitingFor":null}"#,
        )
        .unwrap();
        std::fs::write(
            run.join("log.md"),
            "2026-10-22T10:00:00Z building PR1 started\n",
        )
        .unwrap();
        let now = SystemTime::now();
        let ms = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut state = hooks::TabHookState::default();
        state.apply(&json!({"hook_event_name": "PreCompact"}), ms);
        assert!(state.compacting);
        let mut tracker = transcript::SessionTracker::default();
        let min = |m: u64| now + Duration::from_secs(m * 60);
        assert!(observe(&mut tracker, Some(&run), Some(&state), 10, min(11))
            .stall
            .is_none());
        assert!(observe(&mut tracker, Some(&run), Some(&state), 10, min(19))
            .stall
            .is_none());
        assert!(observe(&mut tracker, Some(&run), Some(&state), 10, min(21))
            .stall
            .is_some());
        // A Stop with no PostCompact clears it: the hold-off is gone.
        state.apply(&json!({"hook_event_name": "Stop"}), ms);
        assert!(!state.compacting);
        let seen = observe(&mut tracker, Some(&run), Some(&state), 10, min(11));
        assert!(seen.stall.is_some(), "no longer held off");
    }
}
