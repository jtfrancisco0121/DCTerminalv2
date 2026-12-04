import { describe, expect, it } from "vitest";
import { GRAPH_SIZE, handoffNode, hubGraph, layoutRadial, RING_RADIUS, tabGraph, type GraphInput } from "./graph";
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
  it("puts a nested agent (any depth) on the outer ring, near its parent", () => {
    const layout = layoutRadial(INPUT);
    const at = (id: string) => layout.nodes.find((n) => n.id === id)!;
    for (const id of ["a1", "a2", "a3"]) {
      expect(at(id).ring).toBe(1);
      expect(distance(at(id).x, at(id).y)).toBeCloseTo(RING_RADIUS[1], 2);
    }
    for (const id of ["a4", "a5"]) {
      expect(at(id).ring).toBe(2);
      expect(distance(at(id).x, at(id).y)).toBeCloseTo(RING_RADIUS[2], 2);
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
