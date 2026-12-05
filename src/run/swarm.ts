/**
 * The Swarm page's figures (Swarm S3): the tile row, an agent's status group and elapsed time, the severity tones,
 * the merge of a `swarm_tab` delta into the kept events, and what the capture policy lets the side card show.
 * Pure functions: the page (src/components/SwarmPage.tsx) reads, these decide.
 */

import type { CapturePolicy, FlightEvent } from "../flight/types";
import { KIND } from "../flight/types";
import type { HookEvent, Severity, SubagentInfo, SwarmFeed, TabObservation } from "./observe";
import type { Tone } from "./words";

/** As many events as the backend ring keeps (observe/swarm.rs): the page never holds more. */
export const KEPT_EVENTS = 200;

/** The agent type the dcv2 memory update runs as (plugin/agents/memory-updater.md). */
export const MEMORY_UPDATER = "dcv2:memory-updater";

/** `spawned`/`running` are running; `completed`/`failed`/`killed` (and anything else) are done. */
export function agentRunning(agent: SubagentInfo): boolean {
  return agent.status === "running" || agent.status === "spawned";
}

/** The role an agent card shows: its agent type without the `dcv2:` plugin prefix. */
export function roleOf(agentType: string): string {
  return agentType.startsWith("dcv2:") ? agentType.slice(5) : agentType;
}

/** "45 s", "3 min", "1 h 5 min"; "—" before the agent started. A running agent counts to `nowMs`. */
export function elapsedText(agent: SubagentInfo, nowMs: number): string {
  if (agent.startedMs == null) return "—";
  const end = agent.finishedMs ?? nowMs;
  const seconds = Math.max(0, Math.round((end - agent.startedMs) / 1000));
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  return `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

export type SwarmKpis = {
  running: number;
  done: number;
  /** The session's tokens (main and agents); the agents' sum when the usage is not read yet. */
  tokens: number;
  /** USD estimate; null when a model has no price or nothing is read. */
  costUsd: number | null;
  events: number;
  /** Warning and critical events among the kept ones. */
  alerts: number;
  /** Memory-updater runs of the session. */
  memoryUpdates: number;
};

export function swarmKpis(seen: TabObservation | null, events: readonly HookEvent[]): SwarmKpis {
  const agents = seen?.subagents ?? [];
  const running = agents.filter(agentRunning).length;
  const agentTokens = agents.reduce((sum, a) => sum + (a.totalTokens ?? 0), 0);
  return {
    running,
    done: agents.length - running,
    tokens: seen?.usage?.totalTokens ?? agentTokens,
    costUsd: seen?.usage?.totalCostUsd ?? null,
    events: events.length,
    alerts: events.filter((e) => e.severity === "warning" || e.severity === "critical").length,
    memoryUpdates: agents.filter((a) => a.agentType === MEMORY_UPDATER).length,
  };
}

export const SEVERITIES: readonly Severity[] = ["info", "passed", "warning", "critical"];

export const SEVERITY_LABEL: Record<Severity, string> = {
  info: "Info",
  passed: "Passed",
  warning: "Warning",
  critical: "Critical",
};

export function severityTone(severity: Severity): Tone {
  switch (severity) {
    case "critical":
      return "danger";
    case "warning":
      return "warn";
    case "passed":
      return "success";
    default:
      return "muted";
  }
}

/**
 * The kept events after a `swarm_tab` answer. `full`: the answer is the whole feed (no `sinceSeq` was passed, or a
 * gap made the page read it again), so it replaces what was kept; otherwise its events are appended. Never more than
 * `KEPT_EVENTS`, oldest dropped, and never an event twice.
 */
export function mergeFeed(kept: readonly HookEvent[], feed: SwarmFeed, full: boolean): HookEvent[] {
  if (full) return feed.events.slice(-KEPT_EVENTS);
  const last = kept.length > 0 ? kept[kept.length - 1]!.seq : 0;
  return [...kept, ...feed.events.filter((e) => e.seq > last)].slice(-KEPT_EVENTS);
}

/** What the side card does with an agent's last message under a capture policy. */
export type LastMessageMode = "show" | "redacted" | "hidden";

/** `full` shows it, `redacted` shows the redacted text (and says so), `metadata` and `off` never read it. */
export function lastMessageMode(policy: CapturePolicy | string): LastMessageMode {
  if (policy === "full") return "show";
  if (policy === "redacted") return "redacted";
  return "hidden";
}

/**
 * The agent's last model message among a page of its flight events (the newest `llm.call`), or null. With `atMs`
 * (replay, dcv2-015): the last one made by then.
 */
export function lastMessageEvent(events: readonly FlightEvent[], agentId: string, atMs: number | null = null): FlightEvent | null {
  for (let i = events.length - 1; i >= 0; i--) {
    const event = events[i]!;
    if (event.kind !== KIND.LLM_CALL || event.agent.id !== agentId) continue;
    if (atMs !== null && !(Date.parse(event.at) <= atMs)) continue;
    return event;
  }
  return null;
}
