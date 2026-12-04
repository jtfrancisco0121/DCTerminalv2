// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tabGraph, type GraphInput } from "../run/graph";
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
    graph();
    const buttons = within(screen.getByRole("group", { name: "Agent graph" })).getAllByRole("button");
    expect(buttons).toHaveLength(4);
    for (const b of buttons) {
      expect(b.tagName).toBe("BUTTON");
      expect(b.getAttribute("aria-label")).toMatch(/, (Working|Passed|Warning|Critical|Waiting)$/);
      // In the tab order: Tab moves between them.
      expect(b.tabIndex).toBe(0);
    }
    buttons[0]!.focus();
    fireEvent.keyDown(buttons[0]!, { key: "ArrowRight" });
    expect(document.activeElement).toBe(buttons[1]);
    fireEvent.keyDown(buttons[1]!, { key: "ArrowDown" });
    expect(document.activeElement).toBe(buttons[2]);
    fireEvent.keyDown(buttons[2]!, { key: "ArrowLeft" });
    expect(document.activeElement).toBe(buttons[1]);
    fireEvent.keyDown(buttons[1]!, { key: "End" });
    expect(document.activeElement).toBe(buttons[3]);
    // Wraps round at the ends.
    fireEvent.keyDown(buttons[3]!, { key: "ArrowRight" });
    expect(document.activeElement).toBe(buttons[0]);
    fireEvent.keyDown(buttons[0]!, { key: "ArrowUp" });
    expect(document.activeElement).toBe(buttons[3]);
    fireEvent.keyDown(buttons[3]!, { key: "Home" });
    expect(document.activeElement).toBe(buttons[0]);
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

  it("shows the legend", () => {
    graph();
    const legend = screen.getByRole("list", { name: "Graph legend" });
    expect(within(legend).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["Working", "Passed", "Warning", "Critical", "Waiting"]);
  });
});
