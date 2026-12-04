/**
 * The Swarm graph (dcv2-006): which nodes a tab or a hub shows, and where they sit. A deterministic radial layout:
 * the main agent in the centre, its sub-agents on a ring grouped by role, nested agents on an outer ring near their
 * parent; no force simulation, so the same input always draws the same picture. In a hub, folder agents sit on the
 * left arc, role runs at the bottom and the hub trail on the right. Pure functions: src/components/SwarmGraph.tsx draws.
 */

import { folderLane, type HubView } from "./hub";
import type { FlightEvent } from "../flight/types";
import { agentModel, roleLabel, runHandoffs } from "./eagle";
import type { HookEvent, Severity, SubagentInfo } from "./observe";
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

/**
 * Each state's mark inside its node and in the legend: the state reads without colour, and without motion (under
 * reduced motion a working node does not pulse).
 */
export const GRAPH_STATUS_GLYPH: Record<GraphStatus, string> = {
  working: "▸",
  passed: "✓",
  warning: "!",
  critical: "✕",
  waiting: "…",
};

/**
 * `agent`: a circle; `run`: a dashed circle (a hub role run); `trail`: a rounded square (a journal entry or commit);
 * `more`: the "+N more" node standing for what a full ring or arc leaves out (the list below has them all).
 */
export type GraphShape = "agent" | "run" | "trail" | "more";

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
  /** A `more` node: how many nodes it stands for. */
  more?: number;
  /** The agent's model; `role` when it is its Eagle-Eye role's frontmatter default (no message read yet). */
  model?: string | null;
  modelSource?: "transcript" | "role";
};

/** A handoff between two nodes (dcv2-007, a run's orchestration events): drawn over the tree, never moving a node. */
export type GraphLink = { from: string; to: string; severity: Severity; kind: string };

export type GraphInput = {
  centre: { id: string; label: string; status: GraphStatus };
  nodes: readonly GraphNodeInput[];
  links?: readonly GraphLink[];
};

export type GraphRing = 0 | 1 | 2 | 3 | 4;

export type PlacedNode = GraphNodeInput & {
  x: number;
  y: number;
  /** Diameter, in the graph's units. */
  size: number;
  /** 0: the centre; 1: the first ring (or an arc of it); 2-4: one ring per nesting level, the last for any deeper. */
  ring: GraphRing;
};

export type GraphEdge = {
  id: string;
  from: string;
  to: string;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  /** A handoff edge (`GraphInput.links`) and its severity; absent on a tree edge. */
  severity?: Severity;
};

export type GraphLayout = { width: number; height: number; nodes: PlacedNode[]; edges: GraphEdge[] };

/** The graph's units (the SVG viewBox). */
export const GRAPH_SIZE = { width: 680, height: 600 } as const;

export const RING_RADIUS = [0, 140, 190, 235, 275] as const;

const NODE_SIZE = [64, 36, 26, 24, 22] as const;

/** The outermost ring: agents nested deeper than it sit on it too. */
const LAST_RING = 4;

/** The most nodes a ring or arc shows; a crowded one shows fewer, so no two nodes overlap. */
export const RING_CAP = 24;

/** The least distance between two neighbours on a ring, centre to centre. */
const minGap = (ring: GraphRing) => NODE_SIZE[ring] + 4;
const gapDegrees = (ring: GraphRing) => (minGap(ring) / RING_RADIUS[ring]) * (180 / Math.PI);

/** Each arc's angle span in degrees (0 is right, 90 is down) and its ring. */
const ARCS: Record<GraphArc, { from: number; to: number; ring: 1 | 2 }> = {
  ring: { from: -90, to: 270, ring: 1 },
  top: { from: 235, to: 305, ring: 1 },
  left: { from: 130, to: 230, ring: 1 },
  right: { from: -50, to: 50, ring: 1 },
  // The role runs: the second ring, so they keep clear of the left and right arcs.
  bottom: { from: 60, to: 120, ring: 2 },
};

const ARC_ORDER: readonly GraphArc[] = ["ring", "top", "left", "right", "bottom"];

/** The widest step between two neighbours of a partial arc, and between siblings on a nested ring. */
const ARC_STEP = 28;
const NESTED_STEP = 14;

/** The newest role runs and trail items a hub graph shows (the lanes list them all). */
export const HUB_GRAPH_MAX = 6;

const round = (n: number) => Math.round(n * 1000) / 1000;

function point(ring: GraphRing, degrees: number): { x: number; y: number } {
  const rad = (degrees * Math.PI) / 180;
  return {
    x: round(GRAPH_SIZE.width / 2 + RING_RADIUS[ring] * Math.cos(rad)),
    y: round(GRAPH_SIZE.height / 2 + RING_RADIUS[ring] * Math.sin(rad)),
  };
}

/** How many nodes fit on a whole ring, or on one arc, at the least gap (never more than `RING_CAP`). */
function capacity(ring: GraphRing, spanDegrees = 360): number {
  const fit = spanDegrees >= 360 ? Math.floor(360 / gapDegrees(ring)) : Math.floor(spanDegrees / gapDegrees(ring)) + 1;
  return Math.max(1, Math.min(RING_CAP, fit));
}

/** Angles for `n` nodes on an arc: evenly round a full ring, else centred on the arc, at most `ARC_STEP` apart. */
function arcAngles(arc: GraphArc, n: number): number[] {
  const { from, to } = ARCS[arc];
  if (arc === "ring") return Array.from({ length: n }, (_, i) => from + (i * 360) / n);
  const step = n > 1 ? Math.min((to - from) / (n - 1), ARC_STEP) : 0;
  const mid = (from + to) / 2;
  return Array.from({ length: n }, (_, i) => mid + (i - (n - 1) / 2) * step);
}

const collator = new Intl.Collator("en", { numeric: true });

/** Role, then id: never the input's order, so a poll listing the same agents in another order draws the same graph. */
const byGroupId = (a: GraphNodeInput, b: GraphNodeInput) =>
  a.group < b.group ? -1 : a.group > b.group ? 1 : collator.compare(a.id, b.id);

/** Which nodes stay in view when a ring is full: working ones first. */
const byPriority = (a: GraphNodeInput, b: GraphNodeInput) =>
  Number(a.status !== "working") - Number(b.status !== "working") || byGroupId(a, b);

type Placing = PlacedNode & { angle: number };

/** Moves a ring's nodes apart until neighbours are at least the least gap apart; evenly round when that cannot fit. */
function spread(nodes: Placing[], ring: GraphRing): void {
  if (nodes.length < 2) return;
  const gap = gapDegrees(ring);
  const sorted = nodes
    .map((node) => ({ node, angle: ((node.angle % 360) + 360) % 360 }))
    .sort((a, b) => a.angle - b.angle || collator.compare(a.node.id, b.node.id));
  const angles = sorted.map((s) => s.angle);
  for (let i = 1; i < angles.length; i++) angles[i] = Math.max(angles[i]!, angles[i - 1]! + gap);
  if (angles[angles.length - 1]! - angles[0]! > 360 - gap) {
    for (let i = 1; i < angles.length; i++) angles[i] = angles[0]! + (i * 360) / angles.length;
  }
  sorted.forEach(({ node }, i) => {
    node.angle = angles[i]!;
    Object.assign(node, point(ring, node.angle));
  });
}

/**
 * Lays the graph out. Pure: the same nodes (in any order) give the same coordinates, and the input is never changed.
 * The main agent sits in the centre; top-level nodes on the first ring (or their hub arc), grouped by role; each
 * nesting level on its own ring further out (the last ring takes any deeper), spread round the parent. A full ring
 * or arc keeps its working nodes in view and puts the rest, with their nested agents, behind one "+N more" node.
 */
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
  const children = new Map<string, GraphNodeInput[]>();
  for (const node of input.nodes) {
    const parent = parents.get(node.id);
    if (parent) children.set(parent, [...(children.get(parent) ?? []), node]);
  }
  const depths = new Map<string, number>();
  const depthOf = (node: GraphNodeInput): number => {
    const known = depths.get(node.id);
    if (known !== undefined) return known;
    const parent = parents.get(node.id);
    const depth = parent ? depthOf(ids.get(parent)!) + 1 : 1;
    depths.set(node.id, depth);
    return depth;
  };
  const ringOf = (node: GraphNodeInput): GraphRing => Math.min(depthOf(node), LAST_RING) as GraphRing;

  /** The nodes a cut hides, with every agent nested under them. */
  const behind = (hidden: readonly GraphNodeInput[]): number => {
    const all = new Set<string>();
    const walk = (node: GraphNodeInput) => {
      if (all.has(node.id)) return;
      all.add(node.id);
      for (const kid of children.get(node.id) ?? []) walk(kid);
    };
    hidden.forEach(walk);
    return all.size;
  };

  /** At most `cap` nodes: when there are more, the first `cap - 1` by `order` and a "+N more" node for the rest. */
  const cut = (nodes: readonly GraphNodeInput[], cap: number, order: (a: GraphNodeInput, b: GraphNodeInput) => number, moreId: string, arc?: GraphArc) => {
    if (nodes.length <= cap) return { kept: [...nodes], more: null };
    const sorted = [...nodes].sort(order);
    const n = behind(sorted.slice(cap - 1));
    const more: GraphNodeInput = { id: moreId, label: `+${n} more`, group: "~more", parent: null, status: "waiting", shape: "more", kind: "Show", agentKey: null, more: n, ...(arc ? { arc } : {}) };
    return { kept: sorted.slice(0, cap - 1), more };
  };

  const placed = new Map<string, Placing>();
  const put = (node: GraphNodeInput, ring: GraphRing, angle: number) =>
    placed.set(node.id, { ...node, ...point(ring, angle), size: NODE_SIZE[ring], ring, angle });
  const onRing = (ring: GraphRing) => [...placed.values()].filter((n) => n.ring === ring);

  const centre = { id: input.centre.id, label: input.centre.label, group: "", parent: null, status: input.centre.status, kind: "Main session" };
  put(centre, 0, 0);

  // Top-level nodes, arc by arc, grouped by role; a full arc ends with its "+N more" node.
  const top = input.nodes.filter((node) => parents.get(node.id) === null);
  for (const arc of ARC_ORDER) {
    const { from, to, ring } = ARCS[arc];
    const { kept, more } = cut(top.filter((node) => (node.arc ?? "ring") === arc), capacity(ring, to - from), byPriority, `more:${arc}`, arc);
    const shown = [...kept.sort(byGroupId), ...(more ? [more] : [])];
    const angles = arcAngles(arc, shown.length);
    shown.forEach((node, k) => put(node, ring, angles[k]!));
  }
  spread(onRing(1), 1);

  // Nested agents, ring by ring outwards; each ring is spread before the next is placed round it.
  for (let ring = 2 as GraphRing; ring <= LAST_RING; ring = (ring + 1) as GraphRing) {
    const r = ring;
    const candidates = input.nodes.filter((node) => {
      if (placed.has(node.id) || parents.get(node.id) === null || ringOf(node) !== r) return false;
      // Its chain must reach a node already in view (on an inner ring), through nodes of this ring only.
      let up = parents.get(node.id)!;
      while (!placed.has(up)) {
        const above = ids.get(up)!;
        if (ringOf(above) !== r) return false;
        up = parents.get(up)!;
      }
      return true;
    });
    if (candidates.length === 0) continue;
    const room = Math.max(1, capacity(r) - onRing(r).length);
    const byDepth = (a: GraphNodeInput, b: GraphNodeInput) => depthOf(a) - depthOf(b) || byPriority(a, b);
    const { kept, more } = cut(candidates, room, byDepth, `more:ring${r}`);
    const keep = new Set(kept.map((n) => n.id));
    const levels = [...new Set(kept.map(depthOf))].sort((a, b) => a - b);
    for (const depth of levels) {
      const level = kept.filter((n) => depthOf(n) === depth);
      const parentIds = [...new Set(level.map((n) => parents.get(n.id)!))];
      for (const parentId of parentIds) {
        const kids = level.filter((n) => parents.get(n.id) === parentId && keep.has(n.id)).sort(byGroupId);
        const base = placed.get(parentId)!.angle;
        kids.forEach((node, j) => put(node, r, base + (j - (kids.length - 1) / 2) * NESTED_STEP));
      }
    }
    if (more) put(more, r, 90);
    spread(onRing(r), r);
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
  // Handoffs between two nodes in view, sorted by id so the input's order never changes the picture.
  const handoffs: GraphEdge[] = (input.links ?? [])
    .filter((link) => link.from !== link.to && placed.has(link.from) && placed.has(link.to))
    .map((link) => {
      const a = at(link.from);
      const b = at(link.to);
      return { id: `h:${link.from}>${link.to}`, from: link.from, to: link.to, x1: a.x, y1: a.y, x2: b.x, y2: b.y, severity: link.severity };
    })
    .sort((x, y) => collator.compare(x.id, y.id));
  edges.push(...handoffs);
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
 * A run tab's graph (dcv2-007): the tab's graph with Eagle-Eye role names (and PR ids, from the run trace's agent
 * PRs) on the nodes, each node's model or its role's frontmatter default, and the run's handoff edges. No task text.
 */
export function runGraph(
  label: string,
  activity: string | null,
  subagents: readonly SubagentInfo[],
  prs: ReadonlyMap<string, string>,
  orchestration: readonly FlightEvent[] = [],
): GraphInput {
  const base = tabGraph(label, activity, subagents);
  const byKey = new Map(subagents.map((a) => [agentKeyOf(a), a]));
  const nodes = base.nodes.map((node) => {
    const a = byKey.get(node.id)!;
    const model = agentModel(a);
    return {
      ...node,
      label: roleLabel(a.agentType, a.agentId ? (prs.get(a.agentId) ?? null) : null),
      model: model?.model ?? null,
      ...(model ? { modelSource: model.source } : {}),
    };
  });
  return { ...base, nodes, links: runHandoffs(orchestration, subagents, prs, { centre: base.centre, nodes }) };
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

/** The id a handoff event names its agent by (agent id, or the spawn tool's use id); null for any other event. */
export function handoffRef(event: HookEvent): string | null {
  if (event.event === "SubagentStart" || event.event === "SubagentStop") return event.agentId;
  if ((event.event === "PreToolUse" || event.event === "PostToolUse") && event.toolName && SPAWN_TOOLS.has(event.toolName)) return event.toolUseId;
  return null;
}

/**
 * The node a hook event hands work to or from: a sub-agent's start or stop (by its agent id), or the spawn tool's
 * call or result (by its tool use id). Null for any other event, or one about no node of the graph.
 */
export function handoffNode(event: HookEvent, input: GraphInput): string | null {
  const ref = handoffRef(event);
  if (!ref) return null;
  return input.nodes.find((node) => node.aliases?.includes(ref))?.id ?? null;
}
