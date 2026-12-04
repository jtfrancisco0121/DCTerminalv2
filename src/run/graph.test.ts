import { describe, expect, it } from "vitest";
import { GRAPH_SIZE, handoffNode, hubGraph, layoutRadial, RING_CAP, RING_RADIUS, tabGraph, type GraphInput } from "./graph";
import type { HubView } from "./hub";
import type { HookEvent, SubagentInfo } from "./observe";

const agent = (over: Partial<SubagentInfo>): SubagentInfo => ({
  toolUseId: "t1",
  agentId: "a1",
  agentType: "dcv2:implementer",
  description: null,
  status: "running",
  background: false,
  startedMs: 1,
  finishedMs: null,
  parent: null,
  ...over,
});

const INPUT: GraphInput = {
  centre: { id: "main", label: "Claude · app", status: "working" },
  nodes: [
    { id: "a1", label: "implementer", group: "implementer", parent: null, status: "working" },
    { id: "a2", label: "pr-reviewer", group: "pr-reviewer", parent: null, status: "passed" },
    { id: "a3", label: "implementer", group: "implementer", parent: null, status: "waiting" },
    { id: "a4", label: "explorer", group: "explorer", parent: "a1", status: "working" },
    { id: "a5", label: "explorer", group: "explorer", parent: "a4", status: "passed" },
  ],
};

const distance = (x: number, y: number) => Math.hypot(x - GRAPH_SIZE.width / 2, y - GRAPH_SIZE.height / 2);

describe("layoutRadial.deterministic", () => {
  it("gives the same coordinates for the same input, every time", () => {
    const first = layoutRadial(INPUT);
    const again = layoutRadial(JSON.parse(JSON.stringify(INPUT)) as GraphInput);
    expect(again).toEqual(first);
    expect(first.nodes.every((n) => Number.isFinite(n.x) && Number.isFinite(n.y))).toBe(true);
  });

  it("puts the main agent in the centre as the largest node, and does not change its input", () => {
    const copy = JSON.parse(JSON.stringify(INPUT)) as GraphInput;
    const layout = layoutRadial(copy);
    expect(copy).toEqual(INPUT);
    const centre = layout.nodes.find((n) => n.id === "main")!;
    expect([centre.x, centre.y]).toEqual([GRAPH_SIZE.width / 2, GRAPH_SIZE.height / 2]);
    expect(centre.ring).toBe(0);
    expect(Math.max(...layout.nodes.filter((n) => n.id !== "main").map((n) => n.size))).toBeLessThan(centre.size);
  });

  it("groups the first ring by role: nodes of one role sit next to each other", () => {
    const ring = layoutRadial(INPUT).nodes.filter((n) => n.ring === 1);
    expect(ring.map((n) => n.group)).toEqual(["implementer", "implementer", "pr-reviewer"]);
  });

  it("draws one edge per node, from its parent (the centre when it has none or the parent is unknown)", () => {
    const layout = layoutRadial({ ...INPUT, nodes: [...INPUT.nodes, { id: "x", label: "x", group: "x", parent: "gone", status: "waiting" }] });
    expect(layout.edges.map((e) => `${e.from}>${e.to}`)).toEqual(["main>a1", "main>a2", "main>a3", "a1>a4", "a4>a5", "main>x"]);
  });

  it("survives a parent cycle without looping", () => {
    const layout = layoutRadial({
      centre: INPUT.centre,
      nodes: [
        { id: "p", label: "p", group: "g", parent: "q", status: "waiting" },
        { id: "q", label: "q", group: "g", parent: "p", status: "waiting" },
      ],
    });
    expect(layout.nodes).toHaveLength(3);
    expect(layout.nodes.filter((n) => n.ring === 1)).toHaveLength(2);
  });
});

describe("layoutRadial.nested_on_outer_ring", () => {
  it("puts a nested agent on an outer ring, near its parent", () => {
    const layout = layoutRadial(INPUT);
    const at = (id: string) => layout.nodes.find((n) => n.id === id)!;
    for (const id of ["a1", "a2", "a3"]) {
      expect(at(id).ring).toBe(1);
      expect(distance(at(id).x, at(id).y)).toBeCloseTo(RING_RADIUS[1], 2);
    }
    // One ring further out per nesting level.
    for (const [id, ring] of [["a4", 2], ["a5", 3]] as const) {
      expect(at(id).ring).toBe(ring);
      expect(distance(at(id).x, at(id).y)).toBeCloseTo(RING_RADIUS[ring], 2);
    }
    // Near its parent: closer to it than to any other first-ring node.
    const nested = at("a4");
    const gap = (id: string) => Math.hypot(at(id).x - nested.x, at(id).y - nested.y);
    expect(gap("a1")).toBeLessThan(gap("a2"));
    expect(gap("a1")).toBeLessThan(gap("a3"));
  });

  it("keeps a top-level node off the outer ring", () => {
    const layout = layoutRadial({ centre: INPUT.centre, nodes: INPUT.nodes.slice(0, 3) });
    expect(layout.nodes.some((n) => n.ring === 2)).toBe(false);
  });
});

describe("tab and hub graphs", () => {
  it("maps a tab's sub-agents to nodes: role, status and parent", () => {
    const input = tabGraph("Claude · app", "working", [
      agent({ agentId: "a1", status: "running" }),
      agent({ agentId: "a2", toolUseId: "t2", agentType: "dcv2:pr-reviewer", status: "completed" }),
      agent({ agentId: "a3", toolUseId: "t3", agentType: "Explore", status: "failed", parent: "a1" }),
      agent({ agentId: null, toolUseId: "t4", status: "killed" }),
    ]);
    expect(input.centre).toEqual({ id: "main", label: "Claude · app", status: "working" });
    expect(input.nodes.map((n) => [n.id, n.label, n.status, n.parent])).toEqual([
      ["a1", "implementer", "working", null],
      ["a2", "pr-reviewer", "passed", null],
      ["a3", "Explore", "critical", "a1"],
      ["t4", "implementer", "warning", null],
    ]);
    expect(input.nodes[0]!.agentKey).toBe("a1");
  });

  it("lays the hub out: folder agents left, role runs dashed at the bottom, the trail right", () => {
    const view: Pick<HubView, "folders" | "roleRuns" | "trail"> = {
      folders: [
        { folder: "projects/alpha", name: "alpha", agentType: "alpha" },
        { folder: "projects/beta", name: "beta", agentType: "beta" },
      ],
      roleRuns: [{ time: null, atMs: 1, role: "reviewer", folder: null, provider: null, model: null, exit: 1, secs: null, severity: "critical" }],
      trail: [{ kind: "commit", atMs: 2, folder: null, sha: "1a2b3c4", text: null }],
    };
    const input = hubGraph(view, [agent({ agentId: "f1", agentType: "alpha" }), agent({ agentId: "n1", toolUseId: "t9", agentType: "Explore", parent: "f1" })], "Hub", null);
    const byId = new Map(input.nodes.map((n) => [n.id, n]));
    expect(byId.get("folder:projects/alpha")).toMatchObject({ arc: "left", status: "working", agentKey: "f1" });
    expect(byId.get("folder:projects/beta")).toMatchObject({ arc: "left", status: "waiting", agentKey: null });
    expect(byId.get("run:0")).toMatchObject({ arc: "bottom", shape: "run", status: "critical" });
    expect(byId.get("trail:0")).toMatchObject({ arc: "right", shape: "trail", status: "passed" });
    // A folder agent's own sub-agent hangs off the folder node; the folder agent is not drawn twice.
    expect(byId.get("n1")).toMatchObject({ parent: "folder:projects/alpha" });
    expect(byId.has("f1")).toBe(false);

    const layout = layoutRadial(input);
    const at = (id: string) => layout.nodes.find((n) => n.id === id)!;
    const mid = GRAPH_SIZE.width / 2;
    expect(at("folder:projects/alpha").x).toBeLessThan(mid);
    expect(at("trail:0").x).toBeGreaterThan(mid);
    expect(at("run:0").y).toBeGreaterThan(GRAPH_SIZE.height / 2);
  });

  it("finds the node a handoff event is about, and ignores other events", () => {
    const input = tabGraph("t", null, [agent({ agentId: "a1", toolUseId: "t1" })]);
    const ev = (over: Partial<HookEvent>): HookEvent => ({
      seq: 1,
      atMs: 1,
      event: "SubagentStart",
      agentId: "a1",
      agentType: "dcv2:implementer",
      toolName: null,
      toolUseId: null,
      severity: "info",
      ...over,
    });
    expect(handoffNode(ev({}), input)).toBe("a1");
    expect(handoffNode(ev({ event: "SubagentStop" }), input)).toBe("a1");
    expect(handoffNode(ev({ event: "PostToolUse", agentId: null, toolName: "Agent", toolUseId: "t1" }), input)).toBe("a1");
    expect(handoffNode(ev({ event: "PreToolUse", toolName: "Read" }), input)).toBeNull();
    expect(handoffNode(ev({ agentId: "unknown" }), input)).toBeNull();
  });
});

/** Every placed node pair: no two share coordinates, and none overlap (centres at least their mean size apart). */
function expectNoOverlap(layout: ReturnType<typeof layoutRadial>) {
  const nodes = layout.nodes;
  for (let i = 0; i < nodes.length; i++) {
    for (let j = i + 1; j < nodes.length; j++) {
      const a = nodes[i]!;
      const b = nodes[j]!;
      const gap = Math.hypot(a.x - b.x, a.y - b.y);
      expect(gap, `${a.id} and ${b.id}`).toBeGreaterThanOrEqual((a.size + b.size) / 2);
    }
  }
}

const chain = (depth: number, siblings = 1): GraphInput => {
  const nodes: GraphInput["nodes"][number][] = [];
  let parent: string | null = null;
  for (let d = 1; d <= depth; d++) {
    for (let s = 0; s < siblings; s++) nodes.push({ id: `d${d}s${s}`, label: "x", group: "x", parent, status: "working" });
    parent = `d${d}s0`;
  }
  return { centre: INPUT.centre, nodes };
};

describe("layoutRadial.deep_nesting_steps_out", () => {
  it("puts a 3-level chain on three rings, no two nodes on one spot", () => {
    const layout = layoutRadial(chain(3, 2));
    expect(layout.nodes.find((n) => n.id === "d3s0")!.ring).toBe(3);
    expectNoOverlap(layout);
    expect(layout.edges.every((e) => e.x1 !== e.x2 || e.y1 !== e.y2)).toBe(true);
  });

  it("puts a 4-level chain on four rings, and deeper levels on the last ring, apart", () => {
    const four = layoutRadial(chain(4, 2));
    expect(four.nodes.find((n) => n.id === "d4s0")!.ring).toBe(4);
    expectNoOverlap(four);
    const six = layoutRadial(chain(6, 2));
    expect(six.nodes.find((n) => n.id === "d6s0")!.ring).toBe(4);
    expectNoOverlap(six);
    expect(six.edges.every((e) => e.x1 !== e.x2 || e.y1 !== e.y2)).toBe(true);
  });
});

describe("layoutRadial.many_nodes_keep_spacing", () => {
  const many = (n: number, over: Partial<GraphInput["nodes"][number]> = {}): GraphInput => ({
    centre: INPUT.centre,
    nodes: Array.from({ length: n }, (_, i) => ({ id: `n${String(i).padStart(3, "0")}`, label: "x", group: `g${i % 4}`, parent: null, status: "waiting" as const, ...over })),
  });

  it("shows at most RING_CAP nodes on a ring, the rest behind a '+N more' node, with no overlap", () => {
    const layout = layoutRadial(many(60));
    const ring = layout.nodes.filter((n) => n.ring === 1);
    expect(ring.length).toBeLessThanOrEqual(RING_CAP);
    const more = layout.nodes.find((n) => n.shape === "more")!;
    expect(more.label).toBe(`+${60 - (ring.length - 1)} more`);
    expect(more.more).toBe(60 - (ring.length - 1));
    expectNoOverlap(layout);
  });

  it("keeps a working node in view when others go behind '+N more'", () => {
    const input = many(60);
    const nodes = input.nodes.map((n) => (n.id === "n059" ? { ...n, status: "working" as const } : n));
    expect(layoutRadial({ ...input, nodes }).nodes.some((n) => n.id === "n059")).toBe(true);
  });

  it("caps a crowded hub arc and a crowded nested ring too", () => {
    const folders = many(30, { arc: "left" });
    expectNoOverlap(layoutRadial(folders));
    expect(layoutRadial(folders).nodes.filter((n) => n.shape === "more")).toHaveLength(1);
    const nested: GraphInput = { centre: INPUT.centre, nodes: [{ id: "p", label: "p", group: "p", parent: null, status: "working" }, ...many(80, { parent: "p" }).nodes] };
    const layout = layoutRadial(nested);
    expectNoOverlap(layout);
    const more = layout.nodes.find((n) => n.shape === "more")!;
    expect(more.ring).toBe(2);
    expect(layout.nodes.filter((n) => n.ring === 2).length).toBeLessThanOrEqual(RING_CAP);
  });

  it("draws no '+N more' node when everything fits", () => {
    expect(layoutRadial(many(12)).nodes.some((n) => n.shape === "more")).toBe(false);
  });
});

describe("layoutRadial.order_independent", () => {
  it("gives the same coordinates when the poll lists the same nodes in another order", () => {
    const shuffled: GraphInput = { centre: INPUT.centre, nodes: [...INPUT.nodes].reverse() };
    const byId = (layout: ReturnType<typeof layoutRadial>) =>
      Object.fromEntries(layout.nodes.map((n) => [n.id, [n.x, n.y, n.ring]]));
    expect(byId(layoutRadial(shuffled))).toEqual(byId(layoutRadial(INPUT)));
  });
});
