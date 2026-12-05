/**
 * Swarm replay (dcv2-008): a finished run's Swarm page as it stood at one of its events. Pure functions over what the
 * page already reads (`swarm_tab` events, `observe_tab` sub-agents, the run trace's orchestration lane): no new reader,
 * no write. An agent shows from its start, running until its finish, then with its own final status. The last event
 * is the page as it is now.
 */

import type { FlightEvent } from "../flight/types";
import type { HookEvent, SubagentInfo } from "./observe";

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
    // Before the run's last event, its main session was at work.
    activity: "working",
  };
}
