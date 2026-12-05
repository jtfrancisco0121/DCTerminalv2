//! The sinks of the attention detector (`attention.rs`): the in-app notice
//! (an app-wide `attention` event every window shows), the system
//! notification, the dock badge and the dock bounce, and the run's log.
//!
//! macOS shows no banner while DCTerminalv2 is the frontmost app and
//! ignores the bounce then, so the in-app notice is always sent; the system
//! notification is also always sent (hidden by macOS when the app is in
//! front, which is harmless); the bounce only when the app is in the
//! background.

use super::attention::{Event, Kind, Notifier, RunLogNotifier, Snapshot, TabSnap};
use crate::store::settings_store::NotifySettings;
use crate::store::SettingsStore;
use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

/// The app-wide event every window listens to.
pub const ATTENTION_EVENT: &str = "attention";
/// A tab's hook state changed (activity, tool running, sub-agents): the page reads again.
pub const TAB_STATE_EVENT: &str = "tab-state";
/// A run's state changed (stage, approval stop, PR progress, checks).
pub const RUN_STATE_EVENT: &str = "run-state";
/// A tab's stall flag flipped.
pub const STALL_EVENT: &str = "stall";
/// dcv2-009: open the Swarm page of a tab on one of its events (a critical finding's notification was followed).
/// dcv2-012: also a wait's, and a failed hub gate's (no event).
pub const SWARM_FOCUS_EVENT: &str = "swarm-focus";

/// What [`SWARM_FOCUS_EVENT`] carries.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmFocus {
    pub tab_id: String,
    /// The event to bring into view; None (a failed hub gate, dcv2-012) opens the page only.
    pub seq: Option<u64>,
}

/// Which sinks get an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sinks {
    pub in_app: bool,
    pub system: bool,
    pub bounce: bool,
}

/// The sinks for an event of `kind`: none when the master switch or the
/// event's own switch is off; else the in-app notice and the system
/// notification always, the bounce only while the app is not active.
pub fn route(kind: Kind, settings: &NotifySettings, app_active: bool) -> Sinks {
    let on = settings.enabled(kind.key());
    Sinks {
        in_app: on,
        system: on,
        bounce: on && !app_active,
    }
}

/// The badge: tabs that need the person, counting only the kinds whose
/// switch is on; 0 when the master switch is off.
pub fn badge_count(snapshot: &Snapshot, settings: &NotifySettings) -> usize {
    snapshot
        .tabs
        .iter()
        .filter(|tab| counts(tab, settings))
        .count()
}

fn counts(tab: &TabSnap, settings: &NotifySettings) -> bool {
    (tab.activity == super::hooks::TabActivity::NeedsYou && settings.enabled(Kind::NeedsYou.key()))
        || (tab.waiting_for.is_some() && settings.enabled(Kind::ApprovalWait.key()))
}

/// What the page receives.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttentionPayload {
    pub kind: String,
    pub tab_id: Option<String>,
    pub window_label: Option<String>,
    pub run_id: Option<String>,
    pub text: String,
    /// A critical finding's Swarm event (its seq in the tab's ring), for "Show in Swarm".
    pub seq: Option<u64>,
}

impl AttentionPayload {
    pub fn of(event: &Event) -> Self {
        Self {
            kind: event.kind.key().to_string(),
            tab_id: event.tab_id.clone(),
            window_label: event.window_label.clone(),
            run_id: event.run_id.clone(),
            text: event.text(),
            seq: event.critical_seq(),
        }
    }
}

/// The phone push queue, shared with the "Send test" command.
pub struct PushHandle(pub std::sync::Arc<super::push::PushClient>);

pub struct AppNotifier {
    app: AppHandle,
    push: std::sync::Arc<super::push::PushClient>,
    /// The last badge set, so the main thread is bothered only on a change.
    badge: Mutex<Option<usize>>,
}

impl AppNotifier {
    pub fn new(app: &AppHandle, push: std::sync::Arc<super::push::PushClient>) -> Self {
        Self {
            app: app.clone(),
            push,
            badge: Mutex::new(None),
        }
    }

    fn settings(&self) -> NotifySettings {
        self.app
            .state::<Mutex<SettingsStore>>()
            .lock()
            .map(|s| s.notify().clone())
            .unwrap_or_default()
    }
}

impl Notifier for AppNotifier {
    fn notify(&self, event: &Event, app_active: bool) {
        // An opt-in kind that is off leaves no trace at all: no log line, no push, no notice.
        if event.kind.is_opt_in() && !self.settings().enabled(event.kind.key()) {
            return;
        }
        RunLogNotifier.notify(event, app_active);
        // The phone gets the app-only kinds, whatever the Mac's switches say.
        if let Ok(settings) = self.app.state::<Mutex<SettingsStore>>().lock() {
            // `run.batchPushes` turns only the batch and wave milestone pushes off: the desktop notification
            // below and every approval notification are unchanged.
            let milestone = matches!(
                event.kind,
                Kind::BatchPlanned | Kind::BatchReady | Kind::WaveReady
            );
            if !(milestone && !settings.run().batch_pushes) {
                self.push.push(event, settings.push());
            }
        }
        let sinks = route(event.kind, &self.settings(), app_active);
        if sinks.in_app {
            let _ = self.app.emit(ATTENTION_EVENT, AttentionPayload::of(event));
        }
        if sinks.system {
            let shown = self
                .app
                .notification()
                .builder()
                .title("DCTerminalv2")
                .body(event.text())
                .show();
            if let Err(err) = shown {
                eprintln!("DCTerminalv2: could not show a notification: {err}");
            }
        }
        if sinks.bounce {
            bounce(&self.app, event.kind.is_urgent());
        }
    }

    fn is_shown(&self, event: &Event) -> bool {
        let sinks = route(event.kind, &self.settings(), false);
        sinks.in_app || sinks.system
    }

    fn badge(&self, snapshot: &Snapshot) {
        let count = badge_count(snapshot, &self.settings());
        let Ok(mut last) = self.badge.lock() else {
            return;
        };
        if *last == Some(count) {
            return;
        }
        *last = Some(count);
        set_badge(&self.app, count);
    }
}

/// The window that asks for attention: an account window (the first by
/// label, so always the same one), never a Swarm pop-out (dcv2-015), whose
/// taskbar entry is not the app's.
fn attention_window<'a>(labels: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    labels
        .into_iter()
        .filter(|label| !crate::swarm_window::is_swarm_window(label))
        .min()
}

/// Bounces the dock icon (macOS) or flashes the taskbar entry (Windows).
fn bounce(app: &AppHandle, critical: bool) {
    use tauri::UserAttentionType::{Critical, Informational};
    let kind = if critical { Critical } else { Informational };
    let windows = app.webview_windows();
    if let Some(window) =
        attention_window(windows.keys().map(String::as_str)).and_then(|label| windows.get(label))
    {
        let _ = window.request_user_attention(Some(kind));
    }
}

/// The app-wide badge, set on one existing window on the main thread; 0
/// clears it. macOS only (Windows has no badge count).
#[cfg(target_os = "macos")]
fn set_badge(app: &AppHandle, count: usize) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(window) = handle.webview_windows().into_values().next() {
            let value = (count > 0).then_some(count as i64);
            let _ = window.set_badge_count(value);
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn set_badge(_app: &AppHandle, _count: usize) {}

/// "Send a test notification": one system notification and one in-app
/// notice. Errors from the system side come back so Settings can say so.
#[tauri::command]
pub fn send_test_notification(app: AppHandle) -> Result<(), String> {
    let text = "dcv2: this is a test notification";
    let _ = app.emit(
        ATTENTION_EVENT,
        AttentionPayload {
            kind: "test".into(),
            tab_id: None,
            window_label: None,
            run_id: None,
            text: text.into(),
            seq: None,
        },
    );
    app.notification()
        .builder()
        .title("DCTerminalv2")
        .body(text)
        .show()
        .map_err(|err| format!("The system refused the notification: {err}"))
}

/// `granted`, `denied` or `prompt`. (Desktop builds of the plugin always
/// report `granted`; macOS decides when the banner is shown.)
#[tauri::command]
pub fn notification_permission(app: AppHandle) -> Result<String, String> {
    use tauri_plugin_notification::PermissionState;
    let state = app
        .notification()
        .permission_state()
        .map_err(|err| err.to_string())?;
    Ok(match state {
        PermissionState::Granted => "granted",
        PermissionState::Denied => "denied",
        _ => "prompt",
    }
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::attention::TabSnap;
    use crate::observe::hooks::TabActivity;

    fn off(kind: Kind) -> NotifySettings {
        let mut s = NotifySettings::default();
        s.events.insert(kind.key().into(), false);
        s
    }

    #[test]
    fn the_in_app_notice_is_sent_with_the_app_active_or_not_and_the_bounce_only_when_inactive() {
        let s = NotifySettings::default();
        let active = route(Kind::NeedsYou, &s, true);
        assert_eq!(
            active,
            Sinks {
                in_app: true,
                system: true,
                bounce: false
            }
        );
        let background = route(Kind::NeedsYou, &s, false);
        assert!(background.in_app && background.system && background.bounce);
    }

    #[test]
    fn nothing_is_produced_when_the_master_or_the_event_switch_is_off() {
        let none = Sinks {
            in_app: false,
            system: false,
            bounce: false,
        };
        let master = NotifySettings {
            master: false,
            ..Default::default()
        };
        for kind in Kind::ALL {
            assert_eq!(
                route(kind, &master, false),
                none,
                "{kind:?} with master off"
            );
        }
        assert_eq!(route(Kind::Stall, &off(Kind::Stall), false), none);
        assert!(route(Kind::NeedsYou, &off(Kind::Stall), false).in_app);
    }

    fn snap(activity: TabActivity, waiting_for: Option<&str>) -> TabSnap {
        TabSnap {
            window_label: "main".into(),
            tab_id: "t".into(),
            label: "t".into(),
            activity,
            run_id: None,
            run_dir: None,
            stage: None,
            waiting_for: waiting_for.map(str::to_string),
            waiting_since: None,
            run_mode: None,
            eval: None,
            stalled: false,
            prs_done: 0,
            prs_total: 0,
            prs: Vec::new(),
        }
    }

    #[test]
    fn the_badge_counts_tabs_needing_you_and_follows_the_switches() {
        let snapshot = Snapshot {
            tabs: vec![
                snap(TabActivity::NeedsYou, None),
                snap(TabActivity::Waiting, Some("plan-approval")),
                snap(TabActivity::Working, None),
                snap(TabActivity::Waiting, None),
            ],
        };
        let on = NotifySettings::default();
        assert_eq!(badge_count(&snapshot, &on), 2);
        assert_eq!(badge_count(&snapshot, &off(Kind::NeedsYou)), 1);
        assert_eq!(badge_count(&snapshot, &off(Kind::ApprovalWait)), 1);
        let mut master = on.clone();
        master.master = false;
        assert_eq!(
            badge_count(&snapshot, &master),
            0,
            "cleared with the master off"
        );
        assert_eq!(badge_count(&Snapshot::default(), &on), 0);
    }

    /// dcv2-015: the dock bounce or taskbar flash goes to an account window, never a Swarm pop-out.
    #[test]
    fn attention_flash_targets_an_account_window() {
        assert_eq!(
            attention_window(["swarm-tab_1", "win-2", "swarm-tab_2", "main"]),
            Some("main")
        );
        assert_eq!(attention_window(["swarm-tab_1", "win-2"]), Some("win-2"));
        // Every order of the same windows gives the same one.
        assert_eq!(attention_window(["win-2", "swarm-tab_1"]), Some("win-2"));
        // Only Swarm windows open (cannot happen: they close with their tab's window): no flash.
        assert_eq!(attention_window(["swarm-tab_1"]), None);
        assert_eq!(attention_window([]), None);
    }

    #[test]
    fn critical_alert_toggle_default_off() {
        let none = Sinks {
            in_app: false,
            system: false,
            bounce: false,
        };
        let defaults = NotifySettings::default();
        assert!(!defaults.enabled(Kind::CriticalFinding.key()));
        assert_eq!(route(Kind::CriticalFinding, &defaults, false), none);
        // Only the opt-in kind is off by default.
        for kind in Kind::ALL.into_iter().filter(|k| !k.is_opt_in()) {
            assert!(defaults.enabled(kind.key()), "{kind:?}");
        }
        let mut on = defaults.clone();
        on.events.insert(Kind::CriticalFinding.key().into(), true);
        let sinks = route(Kind::CriticalFinding, &on, false);
        assert!(sinks.in_app && sinks.system && sinks.bounce);
        // Saved as off, or with the master switch off: nothing fires.
        on.events.insert(Kind::CriticalFinding.key().into(), false);
        assert_eq!(route(Kind::CriticalFinding, &on, false), none);
        on.events.insert(Kind::CriticalFinding.key().into(), true);
        on.master = false;
        assert_eq!(route(Kind::CriticalFinding, &on, false), none);
    }

    /// dcv2-012: the waiting alert has its own switch, off by default (an old settings file has no key for it), and
    /// turning critical findings on does not turn it on.
    #[test]
    fn waiting_alert_separate_toggle_default_off() {
        let none = Sinks {
            in_app: false,
            system: false,
            bounce: false,
        };
        let old: NotifySettings = serde_json::from_str(
            r#"{"master": true, "events": {"critical-finding": true, "stall": true}}"#,
        )
        .unwrap();
        assert!(!old.enabled(Kind::AgentWaiting.key()));
        assert_eq!(route(Kind::AgentWaiting, &old, false), none);
        assert!(route(Kind::CriticalFinding, &old, false).system);
        let mut on = old.clone();
        on.events.insert(Kind::AgentWaiting.key().into(), true);
        on.events.insert(Kind::CriticalFinding.key().into(), false);
        assert!(route(Kind::AgentWaiting, &on, false).system);
        assert_eq!(route(Kind::CriticalFinding, &on, false), none);
        // Not a phone push either.
        assert!(!crate::observe::push::PUSH_KINDS.contains(&Kind::AgentWaiting.key()));
    }
}
