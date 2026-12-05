//! Swarm S2 (dcv2-004): a bounded per-tab ring of the recent hook events that
//! matter for agents, read by the `swarm_tab` command with a `sinceSeq` delta.
//!
//! The ring lives in the hook server's shared state (no lock of its own) and
//! keeps a reduced copy of each event: its name, the agent and tool it names,
//! the time and a severity. Never the prompt, a tool's input or output, or
//! the last assistant message.

use super::transcript::SubagentInfo;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// Events kept per tab; older ones are dropped.
pub const RING_CAP: usize = 200;
/// A kept string field is cut to this many characters.
const MAX_FIELD: usize = 200;
/// dcv2-012: the consecutive failed tools of one agent that alert (the owner: a single failed tool never does).
pub const TOOL_FAILURE_STREAK: u32 = 3;
/// Agents whose streak or wait the ring follows; past it, the oldest is let go (a tab rarely has this many).
const MAX_TRACKED_AGENTS: usize = 256;

/// How an event or a status reads on the Swarm page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Critical,
    Warning,
    Passed,
    Info,
}

/// The severity of a status word: fail/error → critical, blocked/stall →
/// warning, pass/ok → passed, anything else → info.
pub fn severity(status: &str) -> Severity {
    match status.to_ascii_lowercase().as_str() {
        "fail" | "failed" | "error" => Severity::Critical,
        "blocked" | "tool.blocked" | "stall" => Severity::Warning,
        "pass" | "passed" | "ok" => Severity::Passed,
        _ => Severity::Info,
    }
}

/// The status word of a hook event, for [`severity`]. None: the ring does
/// not keep the event (not agent-relevant, or not one the app registers).
fn event_status(event: &Value) -> Option<&'static str> {
    let name = event.get("hook_event_name").and_then(Value::as_str)?;
    Some(match name {
        // An interrupted tool (the person pressed Esc) is their own doing, not a failure.
        "PostToolUseFailure"
            if event.get("is_interrupt").and_then(Value::as_bool) == Some(true) =>
        {
            "info"
        }
        "PostToolUseFailure" => "error",
        "StopFailure" => "fail",
        "PermissionRequest" => "blocked",
        "Notification" => match event.get("notification_type").and_then(Value::as_str) {
            Some("idle_prompt") | Some("auth_success") => "info",
            _ => "blocked",
        },
        // Tool ids already come one by one in PostToolUse.
        "PostToolBatch" => return None,
        _ if super::hooks::EVENTS.contains(&name) => "info",
        _ => return None,
    })
}

fn field(event: &Value, key: &str) -> Option<String> {
    event
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_FIELD).collect())
}

/// One reduced hook event, as the ring keeps it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookEvent {
    /// Increases by one per kept event of the tab (from 1).
    pub seq: u64,
    /// Unix milliseconds when the app received it.
    pub at_ms: u64,
    pub event: String,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub tool_name: Option<String>,
    pub tool_use_id: Option<String>,
    pub severity: Severity,
}

/// dcv2-009: the kind of finding of a critical event that alerts. Only a failed agent (`StopFailure` →
/// `agent-failed`) does, by the owner's decision; a failed tool stays critical in the log but never alerts, and a
/// warning, an info or a passed event never does.
pub fn critical_finding(event: &HookEvent) -> Option<&'static str> {
    if event.severity != Severity::Critical {
        return None;
    }
    (event.event == "StopFailure").then_some("agent-failed")
}

/// One event of a tab that may alert, as the attention detector sees it: no tool input, prompt or message.
/// `finding` is `agent-failed` (a `StopFailure`), `tool-failures` (the agent's [`TOOL_FAILURE_STREAK`]th
/// consecutive failed tool, dcv2-012) or `agent-waiting` (a `PermissionRequest` that starts a wait, dcv2-012).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CriticalFact {
    pub seq: u64,
    pub finding: &'static str,
    /// The sub-agent's type; None for the tab's main agent.
    pub agent_type: Option<String>,
}

/// What `swarm_tab` returns.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SwarmFeed {
    /// The kept events newer than `sinceSeq`, oldest first.
    pub events: Vec<HookEvent>,
    /// The newest seq the tab has (or `sinceSeq` when there is none): the
    /// next call's `sinceSeq`.
    pub last_seq: u64,
    /// Events after `sinceSeq` were dropped from the ring before this read.
    pub gap: bool,
}

impl SwarmFeed {
    /// The answer for a tab with no ring: `lastSeq` 0, and a gap when the
    /// caller had a cursor (its events are gone).
    pub fn unknown(since: Option<u64>) -> Self {
        Self {
            events: Vec::new(),
            last_seq: 0,
            gap: since.unwrap_or(0) > 0,
        }
    }
}

/// One tab's ring.
#[derive(Debug, Default)]
pub struct HookRing {
    events: VecDeque<HookEvent>,
    next_seq: u64,
    /// The highest seq dropped so far (0: none).
    dropped_through: u64,
    /// dcv2-012, decided when the event is kept (so a finding never moves as old events leave the ring): seq →
    /// `tool-failures` or `agent-waiting`.
    marked: BTreeMap<u64, &'static str>,
    /// Agent (its id; "" for the tab's main agent) → its consecutive failed tools.
    streaks: HashMap<String, u32>,
    /// Agents waiting on a permission the person has not answered yet.
    waiting: HashSet<String>,
}

impl HookRing {
    /// Keeps the agent-relevant part of one reduced hook event (`forward::reduce`).
    /// Returns false for an event the ring does not keep.
    pub fn push(&mut self, event: &Value, at_ms: u64) -> bool {
        let Some(status) = event_status(event) else {
            return false;
        };
        self.next_seq += 1;
        if self.events.len() >= RING_CAP {
            if let Some(old) = self.events.pop_front() {
                self.dropped_through = old.seq;
                self.marked.remove(&old.seq);
            }
        }
        if let Some(finding) = self.follow(event) {
            self.marked.insert(self.next_seq, finding);
        }
        self.events.push_back(HookEvent {
            seq: self.next_seq,
            at_ms,
            event: field(event, "hook_event_name").unwrap_or_default(),
            agent_id: field(event, "agent_id"),
            agent_type: field(event, "agent_type"),
            tool_name: field(event, "tool_name"),
            tool_use_id: field(event, "tool_use_id"),
            severity: severity(status),
        });
        true
    }

    /// dcv2-012: follows the agent's failed-tool streak and its permission wait; the finding this event starts.
    fn follow(&mut self, event: &Value) -> Option<&'static str> {
        let name = event.get("hook_event_name").and_then(Value::as_str)?;
        let agent = event
            .get("agent_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(MAX_FIELD)
            .collect::<String>();
        let interrupted = event.get("is_interrupt").and_then(Value::as_bool) == Some(true);
        if self.streaks.len() >= MAX_TRACKED_AGENTS && !self.streaks.contains_key(&agent) {
            self.streaks.clear();
        }
        if self.waiting.len() >= MAX_TRACKED_AGENTS && !self.waiting.contains(&agent) {
            self.waiting.clear();
        }
        match name {
            "PermissionRequest" => self.waiting.insert(agent).then_some("agent-waiting"),
            // An Esc-interrupted tool is the person's doing: it neither counts nor breaks a streak.
            "PostToolUseFailure" if interrupted => {
                self.waiting.remove(&agent);
                None
            }
            "PostToolUseFailure" => {
                self.waiting.remove(&agent);
                let count = self.streaks.entry(agent).or_insert(0);
                *count += 1;
                (*count == TOOL_FAILURE_STREAK).then_some("tool-failures")
            }
            "PostToolUse" => {
                self.waiting.remove(&agent);
                self.streaks.remove(&agent);
                None
            }
            // The agent ended, or the person answered with a new prompt: its wait is over.
            "Stop" | "StopFailure" | "SubagentStop" | "UserPromptSubmit" | "SessionEnd" => {
                self.waiting.remove(&agent);
                None
            }
            _ => None,
        }
    }

    /// The kept events newer than `since` (all of them for None).
    /// A cursor past the newest seq is stale (the tab's ring is new, or the
    /// cursor is from an earlier app run): every kept event comes back, with
    /// `gap` set and the real `lastSeq`.
    pub fn since(&self, since: Option<u64>) -> SwarmFeed {
        let newest = self.next_seq;
        let stale = since.is_some_and(|s| s > newest);
        let after = if stale { 0 } else { since.unwrap_or(0) };
        // Seqs are in order: skip to the first newer one.
        let start = self.events.partition_point(|e| e.seq <= after);
        SwarmFeed {
            events: self.events.range(start..).cloned().collect(),
            last_seq: newest,
            gap: stale || after < self.dropped_through,
        }
    }

    /// The kept events that may alert, oldest first (dcv2-009, dcv2-012).
    pub fn criticals(&self) -> Vec<CriticalFact> {
        self.events
            .iter()
            .filter_map(|e| {
                let marked = self.marked.get(&e.seq).copied();
                critical_finding(e).or(marked).map(|finding| CriticalFact {
                    seq: e.seq,
                    finding,
                    agent_type: e.agent_type.clone(),
                })
            })
            .collect()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.events.len()
    }
}

/// A sub-agent that is still `running` (a background one) but whose
/// `SubagentStop` hook came is done: its own completion notice may never be
/// read (a nested agent's arrives in its spawner's log as text).
pub fn end_stopped(subagents: &mut [SubagentInfo], stopped: &[(String, u64)]) {
    for info in subagents.iter_mut().filter(|s| s.status == "running") {
        let Some(id) = info.agent_id.as_deref() else {
            continue;
        };
        if let Some((_, at)) = stopped.iter().find(|(known, _)| known == id) {
            info.status = "completed".into();
            info.finished_ms = info.finished_ms.or(Some(*at as i64));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observe::forward;
    use serde_json::json;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/fixtures/claude-2.1.326/hooks")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{path:?}: {e}"))
    }

    #[test]
    fn hook_ring_keeps_last_n() {
        let mut ring = HookRing::default();
        for i in 0..250u64 {
            let event = json!({"hook_event_name": "PreToolUse", "tool_use_id": format!("t{i}")});
            assert!(ring.push(&event, 1000 + i));
        }
        assert_eq!(ring.len(), RING_CAP);
        let feed = ring.since(None);
        assert_eq!(feed.events.len(), 200);
        // The 50 oldest went; the newest is the last pushed.
        assert_eq!(feed.events[0].tool_use_id.as_deref(), Some("t50"));
        assert_eq!(feed.events[0].seq, 51);
        assert_eq!(feed.events[199].tool_use_id.as_deref(), Some("t249"));
        assert_eq!(feed.last_seq, 250);
        assert!(feed.events.windows(2).all(|w| w[1].seq == w[0].seq + 1));
        // A reader that saw nothing missed what was dropped.
        assert!(ring.since(Some(0)).gap);
        assert!(!ring.since(Some(50)).gap);
        // An event the ring does not keep takes no seq.
        assert!(!ring.push(&json!({"hook_event_name": "PostToolBatch"}), 1));
        assert!(!ring.push(&json!({"hook_event_name": "Nonsense"}), 1));
        assert!(!ring.push(&json!({}), 1));
        assert_eq!(ring.since(None).last_seq, 250);
    }

    #[test]
    fn hook_ring_keeps_agent_fields_only() {
        // The full SubagentStop payload, with the answer and a prompt added, as
        // a forwarder (or anything else posting) might send it.
        let mut raw = fixture("SubagentStop.json");
        raw["last_assistant_message"] = json!("SECRET ANSWER");
        raw["prompt"] = json!("SECRET PROMPT");
        raw["tool_input"] = json!({"command": "SECRET INPUT"});
        let mut ring = HookRing::default();
        // Through the forwarder, and straight in (the ring keeps its own list).
        assert!(ring.push(&forward::reduce(&raw), 5));
        assert!(ring.push(&raw, 6));
        for kept in ring.since(None).events {
            let text = serde_json::to_value(&kept).unwrap();
            let keys: Vec<&str> = text
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(
                keys,
                [
                    "agentId",
                    "agentType",
                    "atMs",
                    "event",
                    "seq",
                    "severity",
                    "toolName",
                    "toolUseId"
                ]
            );
            let dump = text.to_string();
            for secret in ["SECRET", "session_id", "e20f332a", "/config", "/work"] {
                assert!(!dump.contains(secret), "{secret} in {dump}");
            }
            assert_eq!(kept.event, "SubagentStop");
            assert_eq!(kept.agent_id.as_deref(), Some("a4a4dc8e92e279507"));
            assert_eq!(kept.agent_type.as_deref(), Some("dcv2:plan-reviewer"));
        }
        // A long field is cut.
        let long = "x".repeat(5000);
        ring.push(
            &json!({"hook_event_name": "PreToolUse", "tool_name": long}),
            7,
        );
        let last = ring.since(Some(2)).events;
        assert_eq!(last[0].tool_name.as_ref().unwrap().len(), 200);
        // A sub-agent's tool hook keeps its agent and tool.
        let mut ring = HookRing::default();
        ring.push(&forward::reduce(&fixture("PreToolUse.subagent.json")), 1);
        let kept = &ring.since(None).events[0];
        assert_eq!(kept.tool_name.as_deref(), Some("Read"));
        assert_eq!(kept.agent_id.as_deref(), Some("a4a4dc8e92e279507"));
        assert_eq!(kept.severity, Severity::Info);
    }

    #[test]
    fn swarm_tab_since_seq_returns_delta() {
        let mut ring = HookRing::default();
        for name in ["SessionStart", "UserPromptSubmit", "SubagentStart"] {
            ring.push(&json!({"hook_event_name": name}), 1);
        }
        let first = ring.since(None);
        assert_eq!(first.events.len(), 3);
        assert_eq!(first.last_seq, 3);
        // Nothing new: empty, and the same cursor back.
        let none = ring.since(Some(first.last_seq));
        assert!(none.events.is_empty());
        assert_eq!(none.last_seq, 3);
        assert!(!none.gap);
        ring.push(
            &json!({"hook_event_name": "SubagentStop", "agent_id": "a1"}),
            2,
        );
        ring.push(&json!({"hook_event_name": "Stop"}), 3);
        let delta = ring.since(Some(first.last_seq));
        let names: Vec<&str> = delta.events.iter().map(|e| e.event.as_str()).collect();
        assert_eq!(names, ["SubagentStop", "Stop"]);
        assert_eq!(delta.last_seq, 5);
    }

    /// A cursor past the ring's newest seq (a forgotten tab's new ring, or an
    /// earlier app run) is stale: never a silent empty answer.
    #[test]
    fn swarm_tab_stale_cursor_reports_a_gap() {
        let mut ring = HookRing::default();
        for name in ["SessionStart", "UserPromptSubmit"] {
            ring.push(&json!({"hook_event_name": name}), 1);
        }
        let stale = ring.since(Some(99));
        assert!(stale.gap);
        // Everything kept comes back, with the real cursor to resume from.
        assert_eq!(stale.events.len(), 2);
        assert_eq!(stale.last_seq, 2);
        // The cursor it gave is current again.
        let next = ring.since(Some(stale.last_seq));
        assert!(!next.gap && next.events.is_empty());
        // An empty ring with a cursor: gap, cursor reset to 0.
        let empty = HookRing::default().since(Some(7));
        assert_eq!(
            (empty.events.len(), empty.last_seq, empty.gap),
            (0, 0, true)
        );
        // An empty ring read from the start: no gap.
        let fresh = HookRing::default().since(None);
        assert_eq!((fresh.last_seq, fresh.gap), (0, false));
        let fresh = HookRing::default().since(Some(0));
        assert_eq!((fresh.last_seq, fresh.gap), (0, false));
    }

    #[test]
    fn severity_mapping_table() {
        for (word, want) in [
            ("fail", Severity::Critical),
            ("failed", Severity::Critical),
            ("error", Severity::Critical),
            ("FAIL", Severity::Critical),
            ("blocked", Severity::Warning),
            ("tool.blocked", Severity::Warning),
            ("stall", Severity::Warning),
            ("pass", Severity::Passed),
            ("passed", Severity::Passed),
            ("ok", Severity::Passed),
            ("completed", Severity::Info),
            ("running", Severity::Info),
            ("", Severity::Info),
            ("failure-ish", Severity::Info),
        ] {
            assert_eq!(severity(word), want, "{word}");
        }
        // Hook events map through the same table.
        let mut ring = HookRing::default();
        for name in [
            "PostToolUseFailure",
            "StopFailure",
            "PermissionRequest",
            "PostToolUse",
        ] {
            ring.push(&json!({"hook_event_name": name}), 1);
        }
        ring.push(
            &json!({"hook_event_name": "Notification", "notification_type": "permission_prompt"}),
            1,
        );
        ring.push(
            &json!({"hook_event_name": "Notification", "notification_type": "idle_prompt"}),
            1,
        );
        let got: Vec<Severity> = ring.since(None).events.iter().map(|e| e.severity).collect();
        assert_eq!(
            got,
            [
                Severity::Critical,
                Severity::Critical,
                Severity::Warning,
                Severity::Info,
                Severity::Warning,
                Severity::Info
            ]
        );
        assert_eq!(
            serde_json::to_value(Severity::Critical).unwrap(),
            "critical"
        );
    }

    fn sub(agent: &str, status: &str) -> SubagentInfo {
        SubagentInfo {
            tool_use_id: format!("toolu_{agent}"),
            agent_id: Some(agent.into()),
            agent_type: "general-purpose".into(),
            description: None,
            status: status.into(),
            background: status == "running",
            started_ms: Some(1),
            finished_ms: None,
            parent: None,
            model: None,
            total_tokens: 0,
            cost_usd: None,
        }
    }

    #[test]
    fn end_stopped_ends_only_running_agents_with_a_stop() {
        let mut list = vec![
            sub("a1", "running"),
            sub("a2", "running"),
            sub("a3", "failed"),
            sub("a4", "spawned"),
        ];
        end_stopped(
            &mut list,
            &[("a1".into(), 50), ("a3".into(), 60), ("a4".into(), 70)],
        );
        assert_eq!(
            (list[0].status.as_str(), list[0].finished_ms),
            ("completed", Some(50))
        );
        assert_eq!(
            (list[1].status.as_str(), list[1].finished_ms),
            ("running", None)
        );
        assert_eq!(list[2].status, "failed");
        // A foreground agent's own result line says how it ended.
        assert_eq!(list[3].status, "spawned");
    }

    #[test]
    fn warning_does_not_alert() {
        let mut ring = HookRing::default();
        let events = [
            json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash"}),
            json!({"hook_event_name": "Notification", "notification_type": "permission_prompt"}),
            json!({"hook_event_name": "Notification", "notification_type": "idle_prompt"}),
            json!({"hook_event_name": "PreToolUse", "tool_name": "Bash"}),
            json!({"hook_event_name": "SubagentStop", "agent_id": "a1"}),
            json!({"hook_event_name": "PostToolUseFailure", "agent_id": "a1", "agent_type": "dcv2:implementer", "tool_name": "Bash"}),
            json!({"hook_event_name": "StopFailure"}),
        ];
        for (i, event) in events.iter().enumerate() {
            assert!(ring.push(event, i as u64));
        }
        let feed = ring.since(None);
        // Warning, info and passed events have no finding; nor has a failed tool, critical as it is (dcv2-009).
        assert_eq!(feed.events[5].severity, Severity::Critical);
        assert_eq!(critical_finding(&feed.events[5]), None);
        for e in &feed.events[..5] {
            assert_ne!(e.severity, Severity::Critical, "{}", e.event);
            assert_eq!(critical_finding(e), None, "{}", e.event);
        }
        for severity in [Severity::Warning, Severity::Info, Severity::Passed] {
            let e = HookEvent {
                severity,
                ..feed.events[6].clone()
            };
            assert_eq!(critical_finding(&e), None, "{severity:?}");
        }
        // dcv2-012: the blocked tool is a wait (its own opt-in kind), not a critical finding.
        assert_eq!(
            ring.criticals(),
            vec![
                CriticalFact {
                    seq: 1,
                    finding: "agent-waiting",
                    agent_type: None
                },
                CriticalFact {
                    seq: 7,
                    finding: "agent-failed",
                    agent_type: None
                },
            ]
        );
    }

    fn findings(ring: &HookRing) -> Vec<(u64, &'static str, Option<String>)> {
        ring.criticals()
            .into_iter()
            .map(|c| (c.seq, c.finding, c.agent_type))
            .collect()
    }

    fn fail(agent: Option<&str>) -> Value {
        match agent {
            Some(id) => {
                json!({"hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "agent_id": id, "agent_type": "dcv2:implementer"})
            }
            None => json!({"hook_event_name": "PostToolUseFailure", "tool_name": "Bash"}),
        }
    }

    fn ok(agent: Option<&str>) -> Value {
        match agent {
            Some(id) => {
                json!({"hook_event_name": "PostToolUse", "tool_name": "Bash", "agent_id": id, "agent_type": "dcv2:implementer"})
            }
            None => json!({"hook_event_name": "PostToolUse", "tool_name": "Bash"}),
        }
    }

    /// dcv2-012: the same agent's 3rd consecutive failed tool is one finding; a 4th adds none; a success resets.
    #[test]
    fn repeated_tool_failures_alert() {
        let mut ring = HookRing::default();
        for event in [fail(None), fail(None)] {
            ring.push(&event, 0);
        }
        assert!(findings(&ring).is_empty(), "two failures are not a streak");
        ring.push(&fail(None), 0); // seq 3
        ring.push(&fail(None), 0); // seq 4: the same streak
        assert_eq!(findings(&ring), [(3, "tool-failures", None)]);

        // Another agent's failures and an interrupted tool do not count toward the main agent's streak, nor break it.
        let mut ring = HookRing::default();
        ring.push(&fail(None), 0);
        ring.push(&fail(Some("a1")), 0);
        ring.push(&fail(Some("a1")), 0);
        let mut esc = fail(None);
        esc["is_interrupt"] = json!(true);
        ring.push(&esc, 0);
        ring.push(&fail(None), 0); // seq 5: main's 2nd
        assert!(findings(&ring).is_empty());
        ring.push(&fail(Some("a1")), 0); // seq 6: a1's 3rd
        assert_eq!(
            findings(&ring),
            [(6, "tool-failures", Some("dcv2:implementer".into()))]
        );

        // A success resets the count: 2 + ok + 2 is no streak, a 3rd after the reset is a new one.
        let mut ring = HookRing::default();
        for event in [fail(None), fail(None), ok(None), fail(None), fail(None)] {
            ring.push(&event, 0);
        }
        assert!(findings(&ring).is_empty());
        ring.push(&fail(None), 0); // seq 6
        ring.push(&ok(None), 0);
        for _ in 0..3 {
            ring.push(&fail(None), 0); // seqs 8, 9, 10
        }
        assert_eq!(
            findings(&ring),
            [(6, "tool-failures", None), (10, "tool-failures", None)]
        );

        // The finding does not move when the streak's first failures leave the ring.
        let mut ring = HookRing::default();
        for _ in 0..3 {
            ring.push(&fail(None), 0);
        }
        for _ in 0..RING_CAP {
            ring.push(
                &json!({"hook_event_name": "PreToolUse", "tool_name": "Read", "agent_id": "x"}),
                0,
            );
        }
        assert!(
            findings(&ring).is_empty(),
            "the finding left with its event"
        );
        for _ in 0..3 {
            ring.push(&fail(None), 0);
        }
        assert!(
            findings(&ring).is_empty(),
            "still the same streak: no new finding"
        );
    }

    /// dcv2-012: one failed tool (a grep with no match, a red test-first test) is never a finding.
    #[test]
    fn single_tool_failure_does_not_alert() {
        let mut ring = HookRing::default();
        for event in [
            fail(None),
            ok(None),
            fail(None),
            ok(None),
            fail(Some("a1")),
            ok(Some("a1")),
        ] {
            ring.push(&event, 0);
        }
        assert!(findings(&ring).is_empty());
        let mut esc = fail(None);
        esc["is_interrupt"] = json!(true);
        for _ in 0..5 {
            ring.push(&esc, 0);
        }
        assert!(
            findings(&ring).is_empty(),
            "Esc-interrupted tools never alert"
        );
    }

    /// dcv2-012: a PermissionRequest starts a wait (one finding); more requests of the same agent before it moves on
    /// are the same wait; the tool's end, a stop or a new prompt ends it.
    #[test]
    fn waiting_alert_once_per_wait() {
        let ask = |agent: Option<&str>| match agent {
            Some(id) => {
                json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "agent_id": id, "agent_type": "dcv2:implementer"})
            }
            None => json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash"}),
        };
        let mut ring = HookRing::default();
        ring.push(
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash"}),
            0,
        );
        ring.push(&ask(None), 0); // seq 2
        ring.push(&ask(None), 0); // the same wait
        ring.push(
            &json!({"hook_event_name": "Notification", "notification_type": "permission_prompt"}),
            0,
        );
        ring.push(&ask(Some("a1")), 0); // seq 5: a1's own wait
        assert_eq!(
            findings(&ring),
            [
                (2, "agent-waiting", None),
                (5, "agent-waiting", Some("dcv2:implementer".into()))
            ]
        );
        ring.push(&ok(None), 0);
        ring.push(&ask(None), 0); // seq 7: a new wait
        assert_eq!(findings(&ring).last().unwrap().0, 7);
        for end in [
            "PostToolUseFailure",
            "Stop",
            "StopFailure",
            "UserPromptSubmit",
        ] {
            let mut ring = HookRing::default();
            ring.push(&ask(None), 0);
            ring.push(&json!({"hook_event_name": end}), 0);
            ring.push(&ask(None), 0);
            let waits: Vec<_> = findings(&ring)
                .into_iter()
                .filter(|f| f.1 == "agent-waiting")
                .collect();
            assert_eq!(waits.len(), 2, "{end} ends the wait");
        }
    }
}
