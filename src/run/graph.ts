/**
 * The Swarm graph (dcv2-006): which nodes a tab or a hub shows, and where they sit. A deterministic radial layout:
 * the main agent in the centre, its sub-agents on a ring grouped by role, nested agents on an outer ring near their
 * parent; no force simulation, so the same input always draws the same picture. In a hub, folder agents sit on the
 * left arc, role runs at the bottom and the hub trail on the right. Pure functions: src/components/SwarmGraph.tsx draws.
 */

import { folderLane, type HubView } from "./hub";
import type { HookEvent, SubagentInfo } from "./observe";
import { roleOf } from "./swarm";

/** The legend's states, in its order. */
export type GraphStatus = "working" | "passed" | "warning" | "critical" | "waiting";

export const GRAPH_STATUSES: readonly GraphStatus[] = ["working", "passed", "warning", "critical", "waiting"];

export const GRAPH_STATUS_LABEL: Record<GraphStatus, string> = {
  working: "Working",
  passed: "Passed",
  warning: "Warning",
  critical: "Critical",
  waiting: "Waiting",
};

/** `agent`: a circle; `run`: a dashed circle (a hub role run); `trail`: a rounded square (a journal entry or commit). */
export type GraphShape = "agent" | "run" | "trail";

/** Where a first-ring node goes: around the whole ring (a plain tab), or one arc of a hub. */
export type GraphArc = "ring" | "top" | "left" | "right" | "bottom";

export type GraphNodeInput = {
  id: string;
  label: string;
  /** Nodes of one group sit next to each other on their arc (the agent's role). */
  group: string;
  /** The parent node's id; null (or an unknown id) hangs it off the centre. */
  parent: string | null;
  status: GraphStatus;
  shape?: GraphShape;
  arc?: GraphArc;
  /** What the node is, the start of its accessible name ("Agent", "Folder agent", …). */
  kind?: string;
  /** The Swarm page's agent key the node selects (its side card); null when it has none. */
  agentKey?: string | null;
  /** The agent ids and tool use ids a hook event may name this node by. */
  aliases?: readonly string[];
};

export type GraphInput = {
  centre: { id: string; label: string; status: GraphStatus };
  nodes: readonly GraphNodeInput[];
};

export type PlacedNode = GraphNodeInput & {
  x: number;
  y: number;
  /** Diameter, in the graph's units. */
  size: number;
  /** 0: the centre; 1: the first ring (or an arc of it); 2: the outer ring. */
  ring: 0 | 1 | 2;
};

export type GraphEdge = { id: string; from: string; to: string; x1: number; y1: number; x2: number; y2: number };

export type GraphLayout = { width: number; height: number; nodes: PlacedNode[]; edges: GraphEdge[] };

/** The graph's units (the SVG viewBox). */
export const GRAPH_SIZE = { width: 600, height: 420 } as const;

export const RING_RADIUS = [0, 140, 195] as const;

const NODE_SIZE = [64, 36, 26] as const;

/** Each arc's angle span in degrees (0 is right, 90 is down) and its ring. */
const ARCS: Record<GraphArc, { from: number; to: number; ring: 1 | 2 }> = {
  ring: { from: -90, to: 270, ring: 1 },
  top: { from: 235, to: 305, ring: 1 },
  left: { from: 130, to: 230, ring: 1 },
  right: { from: -50, to: 50, ring: 1 },
  // The role runs: the outer ring, so they keep clear of the left and right arcs.
  bottom: { from: 60, to: 120, ring: 2 },
};

const ARC_ORDER: readonly GraphArc[] = ["ring", "top", "left", "right", "bottom"];

/** The widest step between two neighbours of a partial arc, and between siblings on the outer ring. */
const ARC_STEP = 28;
const NESTED_STEP = 14;

/** The newest role runs and trail items a hub graph shows (the lanes list them all). */
export const HUB_GRAPH_MAX = 6;

const round = (n: number) => Math.round(n * 1000) / 1000;

function point(ring: 0 | 1 | 2, degrees: number): { x: number; y: number } {
  const rad = (degrees * Math.PI) / 180;
  return {
    x: round(GRAPH_SIZE.width / 2 + RING_RADIUS[ring] * Math.cos(rad)),
    y: round(GRAPH_SIZE.height / 2 + RING_RADIUS[ring] * Math.sin(rad)),
  };
}

/** Angles for `n` nodes on an arc: evenly round a full ring, else centred on the arc, at most `ARC_STEP` apart. */
function arcAngles(arc: GraphArc, n: number): number[] {
  const { from, to } = ARCS[arc];
  if (arc === "ring") return Array.from({ length: n }, (_, i) => from + (i * 360) / n);
  const step = n > 1 ? Math.min((to - from) / (n - 1), ARC_STEP) : 0;
  const mid = (from + to) / 2;
  return Array.from({ length: n }, (_, i) => mid + (i - (n - 1) / 2) * step);
}

const byGroup = (a: { node: GraphNodeInput; i: number }, b: { node: GraphNodeInput; i: number }) =>
  a.node.group < b.node.group ? -1 : a.node.group > b.node.group ? 1 : a.i - b.i;

/** Lays the graph out. Pure: the same input gives the same coordinates, and the input is never changed. */
export function layoutRadial(input: GraphInput): GraphLayout {
  const ids = new Map(input.nodes.map((node) => [node.id, node]));
  // A node's parent counts only when it is a known node and the chain above it ends at the centre (no cycle).
  const parentOf = (node: GraphNodeInput): string | null => {
    if (node.parent === null || !ids.has(node.parent) || node.parent === node.id) return null;
    const seen = new Set([node.id]);
    for (let up: string | null = node.parent; up !== null; up = ids.get(up)?.parent ?? null) {
      if (seen.has(up)) return null;
      if (!ids.has(up)) break;
      seen.add(up);
    }
    return node.parent;
  };
  const parents = new Map(input.nodes.map((node) => [node.id, parentOf(node)]));

  const placed = new Map<string, PlacedNode & { angle: number }>();
  const centre = point(0, 0);
  const centreNode = { id: input.centre.id, label: input.centre.label, group: "", parent: null, status: input.centre.status, kind: "Main session" };
  placed.set(centreNode.id, { ...centreNode, ...centre, size: NODE_SIZE[0], ring: 0, angle: 0 });

  // The first ring, arc by arc, grouped by role.
  const top = input.nodes.map((node, i) => ({ node, i })).filter(({ node }) => parents.get(node.id) === null);
  for (const arc of ARC_ORDER) {
    const onArc = top.filter(({ node }) => (node.arc ?? "ring") === arc).sort(byGroup);
    const angles = arcAngles(arc, onArc.length);
    const ring = ARCS[arc].ring;
    onArc.forEach(({ node }, k) => {
      placed.set(node.id, { ...node, ...point(ring, angles[k]!), size: NODE_SIZE[ring], ring, angle: angles[k]! });
    });
  }

  // Nested agents, parents first: the outer ring, spread round the parent's angle in input order.
  let pending = input.nodes.filter((node) => !placed.has(node.id));
  while (pending.length > 0) {
    const ready = pending.filter((node) => placed.has(parents.get(node.id)!));
    if (ready.length === 0) break;
    const siblings = new Map<string, GraphNodeInput[]>();
    for (const node of ready) siblings.set(parents.get(node.id)!, [...(siblings.get(parents.get(node.id)!) ?? []), node]);
    for (const [parentId, kids] of siblings) {
      const base = placed.get(parentId)!.angle;
      kids.forEach((node, j) => {
        const angle = base + (j - (kids.length - 1) / 2) * NESTED_STEP;
        placed.set(node.id, { ...node, ...point(2, angle), size: NODE_SIZE[2], ring: 2, angle });
      });
    }
    pending = pending.filter((node) => !placed.has(node.id));
  }

  const nodes: PlacedNode[] = [...placed.values()].map(({ angle: _angle, ...node }) => node);
  const at = (id: string) => placed.get(id)!;
  const edges: GraphEdge[] = input.nodes
    .filter((node) => placed.has(node.id))
    .map((node) => {
      const from = parents.get(node.id) ?? input.centre.id;
      const a = at(from);
      const b = at(node.id);
      return { id: `${from}>${node.id}`, from, to: node.id, x1: a.x, y1: a.y, x2: b.x, y2: b.y };
    });
  return { width: GRAPH_SIZE.width, height: GRAPH_SIZE.height, nodes, edges };
}

/** A sub-agent's state on the legend: running is working, completed passed, failed critical, killed a warning. */
export function agentStatus(status: string): GraphStatus {
  switch (status) {
    case "running":
    case "spawned":
      return "working";
    case "completed":
      return "passed";
    case "failed":
      return "critical";
    case "killed":
      return "warning";
    default:
      return "waiting";
  }
}

/** The main session's state from the tab's hook activity. */
export function sessionStatus(activity: string | null): GraphStatus {
  if (activity === "working") return "working";
  if (activity === "needs-you") return "warning";
  return "waiting";
}

const agentKeyOf = (a: SubagentInfo) => a.agentId ?? a.toolUseId;
const aliasesOf = (a: SubagentInfo) => [a.agentId, a.toolUseId].filter((id): id is string => !!id);

function agentNode(a: SubagentInfo, arc: GraphArc, parent: string | null): GraphNodeInput {
  const role = roleOf(a.agentType);
  return {
    id: agentKeyOf(a),
    label: role,
    group: role,
    parent,
    status: agentStatus(a.status),
    shape: "agent",
    arc,
    kind: "Agent",
    agentKey: agentKeyOf(a),
    aliases: aliasesOf(a),
  };
}

/** A tab's graph: the main session and every sub-agent, nested ones under their spawner. */
export function tabGraph(label: string, activity: string | null, subagents: readonly SubagentInfo[]): GraphInput {
  return {
    centre: { id: "main", label, status: sessionStatus(activity) },
    nodes: subagents.map((a) => agentNode(a, "ring", a.parent ?? null)),
  };
}

/**
 * A hub tab's graph: the folder agents on the left arc (a folder agent's run is its folder's node, not a node of its
 * own), other sub-agents at the top, the newest role runs at the bottom and the newest trail items on the right. No
 * free text: a trail node is named by its commit or folder only.
 */
export function hubGraph(
  view: Pick<HubView, "folders" | "roleRuns" | "trail">,
  subagents: readonly SubagentInfo[],
  label: string,
  activity: string | null,
): GraphInput {
  const lane = folderLane(view.folders, subagents);
  const folderOfType = new Map(view.folders.map((f) => [f.agentType, `folder:${f.folder}`]));
  // A folder agent's ids lead to its folder's node.
  const folderOfAgent = new Map<string, string>();
  for (const a of subagents) {
    const folder = folderOfType.get(a.agentType);
    if (folder && a.agentId) folderOfAgent.set(a.agentId, folder);
  }
  const folders: GraphNodeInput[] = lane.map((f) => {
    const mine = subagents.filter((a) => a.agentType === f.agentType);
    const pick = [...mine].reverse().find((a) => agentStatus(a.status) === "working") ?? mine[mine.length - 1] ?? null;
    return {
      id: `folder:${f.folder}`,
      label: f.name,
      group: "folder",
      parent: null,
      status: f.status === "working" ? "working" : f.status === "done" ? "passed" : "waiting",
      shape: "agent",
      arc: "left",
      kind: "Folder agent",
      agentKey: pick ? agentKeyOf(pick) : null,
      aliases: mine.flatMap(aliasesOf),
    };
  });
  const others = subagents
    .filter((a) => !folderOfType.has(a.agentType))
    .map((a) => agentNode(a, "top", a.parent ? (folderOfAgent.get(a.parent) ?? a.parent) : null));
  const first = (n: number) => Math.max(0, n - HUB_GRAPH_MAX);
  const runs: GraphNodeInput[] = view.roleRuns.slice(first(view.roleRuns.length)).map((run, k) => ({
    id: `run:${first(view.roleRuns.length) + k}`,
    label: run.role,
    group: "run",
    parent: null,
    status: run.severity === "critical" ? "critical" : run.severity === "warning" ? "warning" : "passed",
    shape: "run",
    arc: "bottom",
    kind: "Role run",
    agentKey: null,
  }));
  const trail: GraphNodeInput[] = view.trail.slice(first(view.trail.length)).map((item, k) => ({
    id: `trail:${first(view.trail.length) + k}`,
    label: item.kind === "commit" ? (item.sha ?? "") : (item.folder ?? ""),
    group: "trail",
    parent: null,
    status: "passed",
    shape: "trail",
    arc: "right",
    kind: item.kind === "commit" ? "Commit" : "Journal",
    agentKey: null,
  }));
  return { centre: { id: "main", label, status: sessionStatus(activity) }, nodes: [...folders, ...others, ...runs, ...trail] };
}

const SPAWN_TOOLS = new Set(["Agent", "Task"]);

/**
 * The node a hook event hands work to or from: a sub-agent's start or stop (by its agent id), or the spawn tool's
 * call or result (by its tool use id). Null for any other event, or one about no node of the graph.
 */
export function handoffNode(event: HookEvent, input: GraphInput): string | null {
  let ref: string | null = null;
  if (event.event === "SubagentStart" || event.event === "SubagentStop") ref = event.agentId;
  else if ((event.event === "PreToolUse" || event.event === "PostToolUse") && event.toolName && SPAWN_TOOLS.has(event.toolName)) ref = event.toolUseId;
  if (!ref) return null;
  return input.nodes.find((node) => node.aliases?.includes(ref))?.id ?? null;
}
