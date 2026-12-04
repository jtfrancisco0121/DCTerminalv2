/**
 * Typed wrappers for the P3b observe commands (src-tauri/src/observe/):
 * hook state per tab, the session log (sub-agents, cost, context), the
 * watchdog, Nudge, the Claude Code version range and its self-test.
 */

import { invoke } from "@tauri-apps/api/core";

/** `unknown`, `working`, `waiting`, `needs-you`. */
export type TabActivity = "unknown" | "working" | "waiting" | "needs-you";

export type TabHookState = {
  activity: TabActivity;
  lastEvent: string | null;
  updatedMs: number | null;
  subagentsRunning: number;
  toolRunning: boolean;
  sessionId: string | null;
  /** Unix ms when `activity` last changed. */
  activitySinceMs?: number | null;
  /** Between PreCompact and PostCompact. */
  compacting?: boolean;
  /** The model a PostModelSwitch named. */
  model?: string | null;
};

export type Tokens = { input: number; output: number; cacheWrite5m: number; cacheWrite1h: number; cacheRead: number };

export type CostLine = { name: string; tokens: Tokens; totalTokens: number; costUsd: number | null; minutes: number };

export type UsageSummary = {
  stages: CostLine[];
  agents: CostLine[];
  totalTokens: number;
  totalCostUsd: number | null;
  minutes: number;
  messages: number;
};

export type ContextMeter = {
  model: string;
  used: number;
  window: number;
  percent: number;
  warn: boolean;
  /** The percent the backend warns from; missing from an older backend (no marker then). */
  warnPercent?: number;
};

export type SubagentInfo = {
  toolUseId: string;
  agentId: string | null;
  agentType: string;
  description: string | null;
  status: string;
  background: boolean;
  startedMs: number | null;
  finishedMs: number | null;
  /** The spawner's agent id; null when the main session spawned it. Missing from an older backend. */
  parent?: string | null;
  /** The model of the agent's latest message; null before its first one. Missing from an older backend. */
  model?: string | null;
  /** All tokens of the agent's messages. Missing from an older backend. */
  totalTokens?: number;
  /** USD estimate; null when a model has no price. Missing from an older backend. */
  costUsd?: number | null;
};

export type Stall = { minutes: number; threshold: number };

export type Waiting = { minutes: number; threshold: number; sinceMs: number };

export type TabObservation = {
  hook: TabHookState | null;
  hooksActive: boolean;
  /** The launch got the hook forwarder (false: `dcv2-hook` not found). */
  hooksInstalled: boolean;
  transcriptFound: boolean;
  context: ContextMeter | null;
  subagents: SubagentInfo[];
  usage: UsageSummary | null;
  stall: Stall | null;
  /** The run (or tab) has waited for you longer than the watchdog minutes. */
  waiting?: Waiting | null;
};

export type SelfTest = {
  version: string | null;
  ok: boolean;
  pluginLoaded: boolean;
  agentSpawned: boolean;
  agentCompleted: boolean;
  finished: boolean;
  at: string;
  detail: string | null;
  seconds: number;
};

export type ClaudeVersionStatus = {
  version: string | null;
  /** `ok`, `below`, `above` or `unknown`. */
  range: string;
  min: string;
  maxTested: string;
  selftest: SelfTest | null;
  selftestWanted: boolean;
};

/** How a Swarm event reads: fail/error → critical, blocked/stall → warning, pass/ok → passed, the rest → info. */
export type Severity = "critical" | "warning" | "passed" | "info";

/** One kept hook event of a tab (Swarm S2): no prompt, tool input or output, or answer. */
export type HookEvent = {
  /** Increases by one per kept event of the tab. */
  seq: number;
  atMs: number;
  event: string;
  agentId: string | null;
  agentType: string | null;
  toolName: string | null;
  toolUseId: string | null;
  severity: Severity;
};

/** `swarm_tab`: the events after `sinceSeq`; pass `lastSeq` back next time. `gap`: some were dropped in between, or `sinceSeq` was stale (then every kept event comes back). An unknown tab answers `lastSeq` 0. */
export type SwarmFeed = { events: HookEvent[]; lastSeq: number; gap: boolean };

export const observeTab = (tabId: string) => invoke<TabObservation>("observe_tab", { tabId });
export const observeTabs = () => invoke<Record<string, TabHookState>>("observe_tabs");
export const swarmTab = (tabId: string, sinceSeq?: number) =>
  invoke<SwarmFeed>("swarm_tab", { tabId, sinceSeq: sinceSeq ?? null });
/** Types `continue from status.json` + Enter into the tab. Only on a click. */
export const nudgeTab = (tabId: string) => invoke<void>("nudge_tab", { tabId });
export const claudeVersionStatus = (windowId: string) => invoke<ClaudeVersionStatus>("claude_version_status", { windowId });
export const runClaudeSelftest = (windowId: string) => invoke<SelfTest>("run_claude_selftest", { windowId });
export const readCheckLog = (runDir: string, prId: string) => invoke<string>("read_check_log", { runDir, prId });

/** The tab bar reads hook state while any Claude tab (or run tab) exists. */
export function pollsActivity(tabs: ReadonlyArray<{ kind: string; role?: string | null }>): boolean {
  return tabs.some((tab) => tab.kind === "claude" || Boolean(tab.role));
}

/** The self-test's three steps, in order, each pass or fail. */
export function selftestSteps(test: SelfTest): { label: string; ok: boolean }[] {
  return [
    { label: "Plugin loaded", ok: test.pluginLoaded },
    { label: "Agent spawned", ok: test.agentSpawned },
    { label: "Agent completed", ok: test.agentCompleted },
  ];
}

/** The most urgent of several panes' activities: needs-you, then working, then waiting. */
export function urgentActivity(values: ReadonlyArray<string | undefined | null>): string | undefined {
  for (const wanted of ["needs-you", "working", "waiting"]) {
    if (values.includes(wanted)) return wanted;
  }
  return undefined;
}

export function activityText(activity: TabActivity | undefined | null): string | null {
  switch (activity) {
    case "working":
      return "working";
    case "waiting":
      return "waiting for you";
    case "needs-you":
      return "needs you";
    default:
      return null;
  }
}

export function tokensText(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
  return String(n);
}

export function costText(usd: number | null): string {
  if (usd === null) return "$ ?";
  if (usd < 0.01) return "<$0.01";
  return `$${usd.toFixed(2)}`;
}

/** Whether every stage has a cost: only then is the bar drawn by cost (a mix would draw a misleading partial bar). */
const allCosted = (stages: CostLine[]) => stages.length > 0 && stages.every((line) => line.costUsd !== null);

/**
 * The stacked cost bar: one segment per stage, `share` in percent of the
 * total by cost, or by tokens when some stage has no cost. Empty with a zero
 * total. `text` is the segment's hover: stage, tokens and cost.
 */
export function costSegments(stages: CostLine[]): { name: string; share: number; text: string }[] {
  const byCost = allCosted(stages);
  const weight = (line: CostLine) => (byCost ? (line.costUsd ?? 0) : line.totalTokens);
  const total = stages.reduce((sum, line) => sum + weight(line), 0);
  if (!(total > 0)) return [];
  return stages.map((line) => ({
    name: line.name,
    share: (weight(line) / total) * 100,
    text: `${line.name} · ${tokensText(line.totalTokens)} tokens · ${costText(line.costUsd)}`,
  }));
}

/** The bar's accessible name: "Cost by stage: planning $0.20, building $1.03" (tokens when a cost is missing). */
export function costBarLabel(stages: CostLine[]): string {
  const byCost = allCosted(stages);
  const parts = stages.map((line) => `${line.name} ${byCost ? costText(line.costUsd) : `${tokensText(line.totalTokens)} tokens`}`);
  return `${byCost ? "Cost" : "Tokens"} by stage: ${parts.join(", ")}`;
}

/** `logs/<PR>-app-check.txt` → `<PR>`, else null. */
export function checkLogPr(path: string): string | null {
  const match = /^logs\/(.+)-app-check\.txt$/.exec(path);
  return match ? match[1] : null;
}

/** A self-test passed on exactly the detected version ("2.1.287 (Claude Code)" matches "2.1.287"). */
function selftestPassedHere(status: ClaudeVersionStatus): boolean {
  const test = status.selftest;
  const detected = status.version?.trim().split(/\s+/)[0];
  return Boolean(test && test.ok && test.version && detected && test.version === detected);
}

/** The quiet note for a newer-than-tested version whose self-test passed on it; else null. */
export function versionNote(status: ClaudeVersionStatus): string | null {
  if (status.range !== "above" || !selftestPassedHere(status)) return null;
  return `Claude Code ${status.selftest?.version ?? ""} is newer than tested · self-test passed.`;
}

/** The version banner's text, or null when no banner is needed. */
export function versionWarning(status: ClaudeVersionStatus): string | null {
  if (status.range === "below")
    return `Claude Code ${status.version ?? ""} is older than ${status.min}, the oldest this app supports. Update Claude Code.`;
  if (status.range === "above" && !selftestPassedHere(status))
    return `Claude Code ${status.version ?? ""} is newer than ${status.maxTested}, the newest this app was tested with. Runs may misbehave; the self-test checks the basics.`;
  return null;
}
