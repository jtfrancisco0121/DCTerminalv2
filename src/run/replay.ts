/**
 * Swarm replay (dcv2-008): a finished run's Swarm page as it stood at one of its events. Pure functions over what the
 * page already reads (`swarm_tab` events, `observe_tab` sub-agents, the run trace's orchestration lane): no new reader,
 * no write. An agent shows from its start, running until its finish, then with its own final status; the main
 * session's activity is derived from the events up to the cursor. The last event is the page as it is now.
 */

import type { FlightEvent } from "../flight/types";
import type { HookEvent, SubagentInfo, TabActivity } from "./observe";

/** The replay's steps: the kept events, oldest first. */
export function replayTimeline(events: readonly HookEvent[]): HookEvent[] {
  return [...events].sort((a, b) => a.seq - b.seq);
}

export type ReplaySource = {
  subagents: readonly SubagentInfo[];
  orchestration: readonly FlightEvent[];
  /** The tab's hook activity now: the main session's state at the last event. */
  activity: string | null;
};

export type ReplayFrame = {
  /** The cursor held inside the timeline. */
  cursor: number;
  /** When the event at the cursor happened; null on an empty timeline. */
  atMs: number | null;
  /** The events up to and including the cursor's. */
  events: HookEvent[];
  subagents: readonly SubagentInfo[];
  orchestration: readonly FlightEvent[];
  activity: string | null;
};

function agentAt(agent: SubagentInfo, atMs: number): SubagentInfo | null {
  if (agent.startedMs == null || agent.startedMs > atMs) return null;
  if (agent.finishedMs != null && agent.finishedMs <= atMs) return agent;
  return { ...agent, status: "running", finishedMs: null };
}

/**
 * The main session's activity after `events` (dcv2-015), as the backend derives it from the same hook events
 * (src-tauri/src/observe/hooks.rs `TabHookState::apply`). What the kept events lack is stood in for: a Notification's
 * type by its severity (warning: a prompt waits on you; info: idle), and a Stop's `background_running` by the
 * sub-agents started and not yet stopped.
 */
export function activityAfter(events: readonly HookEvent[]): TabActivity {
  let activity: TabActivity = "unknown";
  let running = 0;
  for (const e of events) {
    switch (e.event) {
      case "SessionStart":
        activity = "waiting";
        break;
      case "UserPromptSubmit":
      case "PreCompact":
      case "PreToolUse":
      case "PostToolUse":
      case "PostToolUseFailure":
        activity = "working";
        break;
      case "SubagentStart":
        running += 1;
        activity = "working";
        break;
      case "SubagentStop":
        running = Math.max(0, running - 1);
        break;
      case "PermissionRequest":
        activity = "needs-you";
        break;
      case "Notification":
        activity = e.severity === "info" ? "waiting" : "needs-you";
        break;
      case "Stop":
      case "StopFailure":
        activity = running > 0 ? "working" : "waiting";
        break;
      case "SessionEnd":
        activity = "unknown";
        running = 0;
        break;
    }
  }
  return activity;
}

/** The page's inputs at event `cursor` (0-based) of `timeline` (from `replayTimeline`). */
export function replayAt(timeline: readonly HookEvent[], cursor: number, source: ReplaySource): ReplayFrame {
  const last = timeline.length - 1;
  const at = Math.max(0, Math.min(cursor, last));
  if (at >= last) {
    return { cursor: Math.max(0, last), atMs: timeline[last]?.atMs ?? null, events: [...timeline], ...source };
  }
  const atMs = timeline[at]!.atMs;
  return {
    cursor: at,
    atMs,
    events: timeline.slice(0, at + 1),
    subagents: source.subagents.map((a) => agentAt(a, atMs)).filter((a): a is SubagentInfo => a !== null),
    orchestration: source.orchestration.filter((e) => Date.parse(e.at) <= atMs),
    activity: activityAfter(timeline.slice(0, at + 1)),
  };
}
