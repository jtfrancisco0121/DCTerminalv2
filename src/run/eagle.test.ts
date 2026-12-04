import { describe, expect, it } from "vitest";
import type { AgentNode, FlightEvent } from "../flight/types";
import { agentModel, agentPrs, EAGLE_EYE_ROLES, roleLabel, runHandoffs } from "./eagle";
import { layoutRadial, runGraph, tabGraph } from "./graph";
import type { SubagentInfo } from "./observe";

// node's fs through a variable: the repo has no @types/node (as in src/readSource.ts).
type Fs = { readdirSync: (path: string) => string[]; readFileSync: (path: string, encoding: "utf8") => string };
const fsName = "node:fs";
const fs = (await import(/* @vite-ignore */ fsName)) as Fs;

const agent = (over: Partial<SubagentInfo>): SubagentInfo => ({
  toolUseId: "t1",
  agentId: "a1",
  agentType: "dcv2:implementer",
  description: "Build the secret plan for PR2",
  status: "running",
  background: false,
  startedMs: 1,
  finishedMs: null,
  parent: null,
  model: null,
  ...over,
});

const AGENTS = [
  agent({ toolUseId: "t0", agentId: "p0", agentType: "dcv2:planner", status: "completed", model: "claude-opus-5-5" }),
  agent({ toolUseId: "t1", agentId: "i1", agentType: "dcv2:implementer", status: "completed" }),
  agent({ toolUseId: "t2", agentId: "i2", agentType: "dcv2:implementer" }),
  agent({ toolUseId: "t3", agentId: "r2", agentType: "dcv2:pr-reviewer", status: "completed" }),
  agent({ toolUseId: "t4", agentId: "x1", agentType: "Explore" }),
];

const node = (id: string, pr: string | null): AgentNode => ({
  id,
  session: "s",
  kind: "subagent",
  type: null,
  role: null,
  pr,
  prDerived: null,
  description: null,
  spawnSpan: null,
  files: [],
  children: [],
  derived: { label: "exact", evidence: [] },
});

const TREE: AgentNode[] = [{ ...node("main", null), kind: "main", children: [node("i1", "PR1"), node("i2", "PR2"), node("r2", "PR2")] }];

let n = 0;
const orch = (kind: string, attrs: Record<string, unknown>, status: string | null = null, name: string | null = null): FlightEvent =>
  ({
    schema: 1,
    id: `ev${++n}`,
    trace: "r",
    session: "r",
    agent: { id: "orchestration", kind: "orchestration", parent: null, type: null, role: null, pr: null },
    provider: { name: "dcv2", version: null, native: "log.md" },
    kind,
    at: `2026-11-05T10:${String(n).padStart(2, "0")}:00.000Z`,
    span: null,
    status,
    name,
    attrs,
    usage: null,
    content: { ref: { file: "/r/log.md", offset: 0, len: 1, sha256: "h" }, policy: "metadata", redactions: 0 },
    derived: null,
  }) as FlightEvent;

const prs = agentPrs(TREE);
const input = tabGraph("Eagle-Eye", "working", AGENTS);
const severityOf = (links: ReturnType<typeof runHandoffs>, id: string) => links.find((l) => `${l.from}>${l.to}` === id)?.severity;

describe("swarm_run_handoffs_from_orchestration_events", () => {
  it("turns stage changes, review rounds, checks and PR states into edges with their severity", () => {
    const links = runHandoffs(
      [
        orch("stage.change", { from: "plan-approval", to: "planning" }, null, "planning"),
        orch("stage.change", { from: "planning", to: "building" }, null, "building"),
        orch("review.round", { pr: "PR2", round: 1, verdict: "REQUEST CHANGES" }),
        orch("x.dcv2.pr-state", { pr: "PR2", from: "reviewing", to: "fixing" }, null, "fixing"),
        orch("check.end", { pr: "PR2", source: "app" }, "fail"),
        orch("check.end", { pr: "PR1", source: "skill" }, "pass"),
        orch("x.dcv2.pr-state", { pr: "PR1", from: "reviewing", to: "reviewed" }, null, "reviewed"),
      ],
      AGENTS,
      prs,
      input,
    );
    expect(severityOf(links, "main>p0")).toBe("info");
    // The stage hands to the newest implementer when the event names no PR; the later failed check on the same pair wins.
    expect(severityOf(links, "main>i2")).toBeUndefined();
    expect(severityOf(links, "i2>main")).toBe("critical");
    // Review round then fixing: one edge for the pair, the newest way round.
    expect(severityOf(links, "i2>r2")).toBeUndefined();
    expect(severityOf(links, "r2>i2")).toBe("warning");
    // PR1's implementer is found by the trace's agent PRs, not by being the newest.
    expect(severityOf(links, "i1>main")).toBe("passed");
    // PR1 has no reviewer of its own: the newest one stands in.
    expect(severityOf(links, "r2>main")).toBe("passed");    expect(links).toHaveLength(5);
  });

  it("keeps the newest event's severity for a pair, and draws nothing it cannot place", () => {
    const links = runHandoffs(
      [
        orch("review.round", { pr: "PR2", round: 1, verdict: "REQUEST CHANGES" }),
        orch("review.round", { pr: "PR2", round: 2, verdict: "APPROVED" }),
        orch("check.end", { source: "stop-check" }, "skip"),
        orch("stage.change", { to: "ship-approval" }, null, "ship-approval"),
        orch("x.dcv2.pr-state", { pr: "PR3", to: "qa" }, null, "qa"),
        orch("x.dcv2.log", {}),
        { ...orch("check.end", { pr: "PR2" }, "fail"), agent: { id: "i2", kind: "subagent", parent: null, type: null, role: null, pr: null } } as FlightEvent,
      ],
      AGENTS,
      prs,
      input,
    );
    expect(links).toEqual([{ from: "i2", to: "r2", severity: "passed", kind: "review.round" }]);
  });

  it("a run's handoff edges are drawn between placed nodes and never move a node", () => {
    const events = [orch("check.end", { pr: "PR2" }, "fail"), orch("x.dcv2.pr-state", { pr: "PR2", to: "needs-attention" })];
    const run = runGraph("Eagle-Eye", "working", AGENTS, prs, events);
    const withLinks = layoutRadial(run);
    const without = layoutRadial({ ...run, links: [] });
    expect(withLinks.nodes).toEqual(without.nodes);
    const handoff = withLinks.edges.filter((e) => e.severity);
    expect(handoff).toEqual([expect.objectContaining({ id: "h:i2>main", from: "i2", to: "main", severity: "critical" })]);
    // Order independence: the same agents in another order draw the same edges.
    const byId = (edges: typeof withLinks.edges) => [...edges].sort((a, b) => a.id.localeCompare(b.id));
    expect(byId(layoutRadial(runGraph("Eagle-Eye", "working", [...AGENTS].reverse(), prs, events)).edges)).toEqual(byId(withLinks.edges));
  });
});

describe("Eagle-Eye role names and models", () => {
  it("names a run node by its role and PR, never by its task", () => {
    const run = runGraph("Eagle-Eye", "working", AGENTS, prs);
    const label = (id: string) => run.nodes.find((x) => x.id === id)!.label;
    expect(label("p0")).toBe("Planner");
    expect(label("i1")).toBe("Implementer PR1");
    expect(label("r2")).toBe("PR reviewer PR2");
    expect(label("x1")).toBe("Explore");
    expect(JSON.stringify(run)).not.toContain("secret plan");
    expect(roleLabel("dcv2:unknown-role")).toBe("unknown-role");
  });

  it("falls back to the role's frontmatter model only when the transcript has none", () => {
    expect(agentModel({ agentType: "dcv2:implementer", model: null })).toEqual({ model: "sonnet", source: "role" });
    expect(agentModel({ agentType: "dcv2:planner", model: "claude-opus-5-5" })).toEqual({ model: "claude-opus-5-5", source: "transcript" });
    expect(agentModel({ agentType: "Explore", model: null })).toBeNull();
    // A non-plugin agent of the same name is not an Eagle-Eye role.
    expect(agentModel({ agentType: "implementer", model: null })).toBeNull();
  });

  it("the role list matches plugin/agents frontmatter", () => {
    const dir = decodeURIComponent(new URL("../../plugin/agents/", import.meta.url).pathname);
    const fromFiles: Record<string, string> = {};
    for (const file of fs.readdirSync(dir).filter((f) => f.endsWith(".md"))) {
      const head = fs.readFileSync(dir + file, "utf8").split("---")[1] ?? "";
      const name = /^name:\s*(\S+)/m.exec(head)?.[1];
      const model = /^model:\s*(\S+)/m.exec(head)?.[1];
      if (name && model) fromFiles[name] = model;
    }
    expect(Object.fromEntries(Object.entries(EAGLE_EYE_ROLES).map(([k, v]) => [k, v.model]))).toEqual(fromFiles);
  });
});
