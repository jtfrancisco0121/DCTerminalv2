// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FlightEvent } from "../flight/types";
import { runGraph, tabGraph, type GraphInput } from "../run/graph";
import type { HookEvent, SubagentInfo } from "../run/observe";
import { HANDOFF_MS, SwarmGraph } from "./SwarmGraph";

const NOW = Date.UTC(2026, 11, 5, 12, 0, 0);

const agent = (over: Partial<SubagentInfo>): SubagentInfo => ({
  toolUseId: "t1",
  agentId: "a1",
  agentType: "dcv2:implementer",
  description: null,
  status: "running",
  background: false,
  startedMs: NOW - 10_000,
  finishedMs: null,
  parent: null,
  ...over,
});

const INPUT: GraphInput = tabGraph("Claude · app", "working", [
  agent({}),
  agent({ agentId: "a2", toolUseId: "t2", agentType: "dcv2:pr-reviewer", status: "completed" }),
  agent({ agentId: "a3", toolUseId: "t3", agentType: "Explore", status: "running", parent: "a1" }),
]);

const handoff = (seq: number, agentId: string, atMs: number): HookEvent => ({
  seq,
  atMs,
  event: "SubagentStart",
  agentId,
  agentType: null,
  toolName: null,
  toolUseId: null,
  severity: "info",
});

function graph(props: Partial<Parameters<typeof SwarmGraph>[0]> = {}) {
  const onSelect = vi.fn();
  const view = render(<SwarmGraph input={INPUT} events={[]} selected={null} onSelect={onSelect} {...props} />);
  return { ...view, onSelect };
}

const node = (name: RegExp) => within(screen.getByRole("group", { name: "Agent graph" })).getByRole("button", { name });
const edgeTo = (container: HTMLElement, id: string) => container.querySelector(`[data-edge$=">${id}"]`)!;

function reducedMotion(matches: boolean) {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: vi.fn((query: string) => ({
      matches: matches && query.includes("prefers-reduced-motion"),
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })),
  });
}

describe("SwarmGraph", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: NOW });
    reducedMotion(false);
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    delete (window as { matchMedia?: unknown }).matchMedia;
  });

  it("SwarmGraph.active_node_has_glow_class", () => {
    graph();
    expect(node(/^Agent implementer, Working/).className).toContain("swarm-node-glow");
    expect(node(/^Agent Explore, Working/).className).toContain("swarm-node-glow");
    expect(node(/^Main session Claude · app, Working/).className).toContain("swarm-node-glow");
    // A finished agent has no glow: it is green-ringed.
    const done = node(/^Agent pr-reviewer, Passed/);
    expect(done.className).not.toContain("swarm-node-glow");
    expect(done.className).toContain("swarm-node--passed");
  });

  it("SwarmGraph.recent_handoff_edge_animates", () => {
    const { container, rerender, onSelect } = graph();
    expect(container.querySelectorAll(".swarm-edge-flow")).toHaveLength(0);
    rerender(<SwarmGraph input={INPUT} events={[handoff(1, "a2", NOW)]} selected={null} onSelect={onSelect} />);
    expect(edgeTo(container, "a2").getAttribute("class")).toContain("swarm-edge-flow");
    expect(edgeTo(container, "a1").getAttribute("class")).not.toContain("swarm-edge-flow");
    act(() => vi.advanceTimersByTime(HANDOFF_MS - 100));
    expect(edgeTo(container, "a2").getAttribute("class")).toContain("swarm-edge-flow");
    act(() => vi.advanceTimersByTime(200));
    expect(edgeTo(container, "a2").getAttribute("class")).not.toContain("swarm-edge-flow");
    expect(HANDOFF_MS).toBeGreaterThanOrEqual(1200);
    expect(HANDOFF_MS).toBeLessThanOrEqual(1800);
  });

  it("does not animate a handoff read late, or one already there when the graph opened", () => {
    const old = [handoff(1, "a1", NOW - 60_000)];
    const { container, rerender, onSelect } = graph({ events: old });
    expect(container.querySelectorAll(".swarm-edge-flow")).toHaveLength(0);
    rerender(<SwarmGraph input={INPUT} events={[...old, handoff(2, "a2", NOW - 60_000)]} selected={null} onSelect={onSelect} />);
    expect(container.querySelectorAll(".swarm-edge-flow")).toHaveLength(0);
  });

  it("SwarmGraph.reduced_motion_no_animation_class", () => {
    reducedMotion(true);
    const { container, rerender, onSelect } = graph();
    rerender(<SwarmGraph input={INPUT} events={[handoff(1, "a2", NOW)]} selected={null} onSelect={onSelect} />);
    expect(container.querySelectorAll(".swarm-node-glow, .swarm-edge-flow")).toHaveLength(0);
    // The state still shows, without motion: the working node keeps its ring colour.
    expect(node(/^Agent implementer, Working/).className).toContain("swarm-node--working");
  });

  it("SwarmGraph.keyboard_focus_moves_between_nodes", () => {
    graph({ selected: "a2" });
    const buttons = within(screen.getByRole("group", { name: "Agent graph" })).getAllByRole("button");
    expect(buttons).toHaveLength(4);
    for (const b of buttons) {
      expect(b.tagName).toBe("BUTTON");
      expect(b.getAttribute("aria-label")).toMatch(/, (Working|Passed|Warning|Critical|Waiting)$/);
    }
    // A roving tab stop: one node (the selected one) is in the tab order, the rest are reached with the arrows.
    const stops = () => buttons.map((b) => b.tabIndex);
    expect(stops()).toEqual([-1, -1, 0, -1]);
    buttons[2]!.focus();
    fireEvent.keyDown(buttons[2]!, { key: "ArrowRight" });
    expect(document.activeElement).toBe(buttons[3]);
    expect(stops()).toEqual([-1, -1, -1, 0]);
    fireEvent.keyDown(buttons[3]!, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(buttons[2]);
    fireEvent.keyDown(buttons[2]!, { key: "ArrowUp" });
    expect(document.activeElement).toBe(buttons[1]);
    fireEvent.keyDown(buttons[1]!, { key: "ArrowDown" });
    expect(document.activeElement).toBe(buttons[2]);
    fireEvent.keyDown(buttons[2]!, { key: "End" });
    expect(document.activeElement).toBe(buttons[3]);
    // Wraps round at the ends.
    fireEvent.keyDown(buttons[3]!, { key: "ArrowRight" });
    expect(document.activeElement).toBe(buttons[0]);
    expect(stops()).toEqual([0, -1, -1, -1]);
    fireEvent.keyDown(buttons[0]!, { key: "ArrowUp" });
    expect(document.activeElement).toBe(buttons[3]);
    fireEvent.keyDown(buttons[3]!, { key: "Home" });
    expect(document.activeElement).toBe(buttons[0]);
  });

  it("with nothing selected, the main session is the tab stop", () => {
    graph();
    const buttons = within(screen.getByRole("group", { name: "Agent graph" })).getAllByRole("button");
    expect(buttons.map((b) => b.tabIndex)).toEqual([0, -1, -1, -1]);
  });

  it("SwarmGraph.status_has_non_colour_cue", () => {
    reducedMotion(true);
    const input: GraphInput = {
      centre: { id: "main", label: "m", status: "working" },
      nodes: (["passed", "warning", "critical", "waiting"] as const).map((status) => ({ id: status, label: status, group: status, parent: null, status })),
    };
    graph({ input });
    const glyph = (name: RegExp) => node(name).querySelector(".swarm-node-glyph")?.textContent ?? "";
    const glyphs = [glyph(/^Main session/), glyph(/^Agent passed/), glyph(/^Agent warning/), glyph(/^Agent critical/), glyph(/^Agent waiting/)];
    // Each state has its own mark, also under reduced motion (the working node has no glow there).
    expect(glyphs.every((g) => g.length > 0)).toBe(true);
    expect(new Set(glyphs).size).toBe(5);
    expect(node(/^Main session/).className).not.toContain("swarm-node-glow");
    // The legend shows the same marks.
    const legend = within(screen.getByRole("list", { name: "Graph legend" })).getAllByRole("listitem");
    expect(legend.map((li) => li.querySelector(".swarm-node-glyph")?.textContent)).toEqual(glyphs);
  });

  it("SwarmGraph.handoff_to_a_node_not_yet_drawn_animates_once_it_is", () => {
    const { container, rerender, onSelect } = graph();
    const late = [handoff(1, "a9", NOW)];
    rerender(<SwarmGraph input={INPUT} events={late} selected={null} onSelect={onSelect} />);
    expect(container.querySelectorAll(".swarm-edge-flow")).toHaveLength(0);
    // The next poll brings the agent itself: its edge runs now, then stops.
    const withAgent = tabGraph("Claude · app", "working", [agent({}), agent({ agentId: "a9", toolUseId: "t9", agentType: "Explore" })]);
    rerender(<SwarmGraph input={withAgent} events={late} selected={null} onSelect={onSelect} />);
    expect(edgeTo(container, "a9").getAttribute("class")).toContain("swarm-edge-flow");
    act(() => vi.advanceTimersByTime(HANDOFF_MS + 10));
    expect(edgeTo(container, "a9").getAttribute("class")).not.toContain("swarm-edge-flow");
  });

  it("a handoff kept waiting for its node is dropped once it is stale", () => {
    const { container, rerender, onSelect } = graph();
    const late = [handoff(1, "a9", NOW)];
    rerender(<SwarmGraph input={INPUT} events={late} selected={null} onSelect={onSelect} />);
    act(() => vi.advanceTimersByTime(10_000));
    const withAgent = tabGraph("Claude · app", "working", [agent({}), agent({ agentId: "a9", toolUseId: "t9", agentType: "Explore" })]);
    rerender(<SwarmGraph input={withAgent} events={late} selected={null} onSelect={onSelect} />);
    expect(container.querySelectorAll(".swarm-edge-flow")).toHaveLength(0);
  });

  it("a '+N more' node opens the list", () => {
    const onMore = vi.fn();
    const crowd = tabGraph("m", "working", Array.from({ length: 40 }, (_, i) => agent({ agentId: `x${i}`, toolUseId: `tx${i}`, status: "completed" })));
    graph({ input: crowd, onMore });
    const more = within(screen.getByRole("group", { name: "Agent graph" })).getByRole("button", { name: /^Show \d+ more agents in the list below$/ });
    fireEvent.click(more);
    expect(onMore).toHaveBeenCalledTimes(1);
  });

  it("selects an agent node's key on click; a node with no agent selects nothing", () => {
    const { onSelect } = graph({ selected: "a2" });
    fireEvent.click(node(/^Agent implementer/));
    expect(onSelect).toHaveBeenCalledWith("a1");
    expect(node(/^Agent pr-reviewer/).getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(node(/^Main session/));
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(node(/^Main session/).getAttribute("aria-disabled")).toBe("true");
  });

  it("SwarmGraph.role_labels_and_frontmatter_model_fallback", () => {
    const run = runGraph(
      "Eagle-Eye",
      "working",
      [
        agent({ description: "Build the login page" }),
        agent({ agentId: "a2", toolUseId: "t2", agentType: "dcv2:pr-reviewer", status: "completed", model: "claude-opus-5-5" }),
        agent({ agentId: "a3", toolUseId: "t3", agentType: "Explore", status: "running", parent: "a1" }),
      ],
      new Map([["a1", "PR2"]]),
    );
    const { container } = graph({ input: run });
    // Eagle-Eye role names (and the PR), never the task.
    const implementer = node(/^Agent Implementer PR2, Working/);
    expect(implementer.title).toBe("Agent Implementer PR2 · sonnet (role default)");
    expect(node(/^Agent PR reviewer, Passed/).title).toBe("Agent PR reviewer · claude-opus-5-5");
    // A non-plugin agent has no role default.
    expect(node(/^Agent Explore, Working/).title).toBe("Agent Explore");
    expect(container.textContent).not.toContain("login page");
  });

  it("draws a run's handoff edges with their severity", () => {
    const at = "2026-11-05T10:00:00.000Z";
    const check = { agent: { id: "orchestration" }, kind: "check.end", status: "fail", name: null, at, attrs: { pr: "PR2" } } as unknown as FlightEvent;
    const run = runGraph("Eagle-Eye", "working", [agent({})], new Map([["a1", "PR2"]]), [check]);
    const { container } = graph({ input: run });
    const edge = container.querySelector('[data-edge="h:a1>main"]')!;
    expect(edge.getAttribute("class")).toContain("swarm-edge--handoff");
    expect(edge.getAttribute("class")).toContain("swarm-edge--critical");
    // A plain tab's graph has no handoff edges.
    const plain = graph();
    expect(plain.container.querySelector(".swarm-edge--handoff")).toBeNull();
  });

  it("shows the legend", () => {
    graph();
    const legend = screen.getByRole("list", { name: "Graph legend" });
    expect(within(legend).getAllByRole("listitem").map((li) => li.lastElementChild?.textContent)).toEqual(["Working", "Passed", "Warning", "Critical", "Waiting"]);
  });
});
