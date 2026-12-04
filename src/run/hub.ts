/**
 * ADE hub support for the Swarm page (dcv2-010): the `hub_tab` answer (src-tauri/src/observe/hub.rs) and the pure
 * figures the hub view shows. When a Claude tab's folder is an ADE hub root, the page shows the hub's folder agents,
 * its role runs, where work landed today, and its event log.
 */

import { invoke } from "@tauri-apps/api/core";
import type { CapturePolicy } from "../flight/types";
import { agentRunning } from "./swarm";
import type { Severity, SubagentInfo } from "./observe";

export type HubFolder = { folder: string; name: string; agentType: string };

/** Metadata fields are null when the hub's value did not look like what it names (free text never rides along). */
export type RoleRun = {
  time: string | null;
  atMs: number | null;
  role: string;
  folder: string | null;
  provider: string | null;
  model: string | null;
  exit: number;
  secs: number | null;
  /** `critical` when the run exited non-zero. */
  severity: Severity;
};

export type TrailItem = {
  kind: "journal" | "commit" | string;
  atMs: number;
  folder: string | null;
  sha: string | null;
  /** Null when the capture policy hides it. */
  text: string | null;
};

/** `you`: from the main session; `writes`: a push or a contract; `agents`: anything else. */
export type HubLane = "you" | "writes" | "agents";

export type HubEvent = {
  seq: number;
  time: string | null;
  atMs: number | null;
  /** `main`, `all` or a hub folder. */
  from: string | null;
  to: string | null;
  /** A known ADE hub kind; null for any other. */
  kind: string | null;
  severity: Severity;
  lane: HubLane | string;
  /** Null when the capture policy hides it. */
  text: string | null;
  repo: string | null;
  branch: string | null;
};

export type HubView = {
  name: string;
  release: string | null;
  tested: boolean;
  /** "hub version not tested" when the release is not the tested one. */
  versionNote: string | null;
  policy: CapturePolicy;
  folders: HubFolder[];
  roleRuns: RoleRun[];
  trail: TrailItem[];
  events: HubEvent[];
  eventsFound: boolean;
};

export type HubTab = { hub: HubView | null };

/** `hub_tab`: the tab's hub view, or `hub: null` when its folder is not an ADE hub root. Reads only. */
export const hubTab = (tabId: string) => invoke<HubTab>("hub_tab", { tabId });

export type FolderStatus = "idle" | "working" | "done";

export type FolderLaneItem = HubFolder & { status: FolderStatus; runs: number };

/** Each folder's agent: working while a sub-agent of its agent type runs, done once one has finished, else idle. */
export function folderLane(folders: readonly HubFolder[], subagents: readonly SubagentInfo[]): FolderLaneItem[] {
  return folders.map((folder) => {
    const mine = subagents.filter((a) => a.agentType === folder.agentType);
    const status: FolderStatus = mine.some(agentRunning) ? "working" : mine.length > 0 ? "done" : "idle";
    return { ...folder, status, runs: mine.length };
  });
}

/** What a journal, commit or event text shows under the capture policy: the text, and a note to say why not. */
export function hubText(text: string | null, policy: CapturePolicy | string): { text: string | null; note: string | null } {
  if (policy === "full") return { text, note: null };
  if (policy === "redacted") return { text, note: "redacted" };
  return { text: null, note: `Hidden by the capture policy (${policy})` };
}

export type HubFilter = "all" | "agents" | "you" | "writes";

export const HUB_FILTERS: readonly { id: HubFilter; label: string }[] = [
  { id: "all", label: "All" },
  { id: "agents", label: "Agents" },
  { id: "you", label: "You" },
  { id: "writes", label: "Writes out" },
];

export type HubLogRow =
  | { key: string; atMs: number | null; lane: string; source: "event"; event: HubEvent }
  | { key: string; atMs: number | null; lane: "writes"; source: "trail"; item: TrailItem };

/** The hub log: its events and today's trail (journal entries and commits, both writes out), newest first. */
export function hubLog(view: Pick<HubView, "events" | "trail">, filter: HubFilter): HubLogRow[] {
  const rows: HubLogRow[] = [
    ...view.events.map((event) => ({ key: `e${event.seq}`, atMs: event.atMs, lane: event.lane, source: "event" as const, event })),
    ...view.trail.map((item, i) => ({ key: `t${i}`, atMs: item.atMs, lane: "writes" as const, source: "trail" as const, item })),
  ];
  const shown = filter === "all" ? rows : rows.filter((r) => r.lane === filter);
  // Newest first; a row without a time goes last, in its own order.
  return shown
    .map((row, i) => ({ row, i }))
    .sort((a, b) => (b.row.atMs ?? Number.NEGATIVE_INFINITY) - (a.row.atMs ?? Number.NEGATIVE_INFINITY) || a.i - b.i)
    .map(({ row }) => row);
}
