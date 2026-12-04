/**
 * The Swarm page's Eagle-Eye overlay (dcv2-007): on a run tab, graph nodes are named by their Eagle-Eye role (and PR),
 * a node without a model yet shows its role's default from the plugin's agent frontmatter, and the run folder's own
 * orchestration events (`stage.change`, `review.round`, `check.end`, `x.dcv2.pr-state`) become handoff edges between
 * role nodes. Pure functions over what the existing readers give: `read_run` and the run trace (`flight_session`).
 */

import type { AgentNode, FlightEvent } from "../flight/types";
import { ATTR, KIND, ORCHESTRATION, STATUS } from "../flight/types";
import type { GraphInput, GraphLink } from "./graph";
import type { Severity, SubagentInfo } from "./observe";
import { roleOf } from "./swarm";

/**
 * The Eagle-Eye roles: their names on the graph and the `model:` of `plugin/agents/<role>.md`'s frontmatter (a test
 * reads the files and keeps this list in step with them).
 */
export const EAGLE_EYE_ROLES: Readonly<Record<string, { label: string; model: string }>> = {
  planner: { label: "Planner", model: "opus" },
  "plan-reviewer": { label: "Plan reviewer", model: "opus" },
  "risk-reviewer": { label: "Risk reviewer", model: "opus" },
  implementer: { label: "Implementer", model: "sonnet" },
  "pr-reviewer": { label: "PR reviewer", model: "opus" },
  qa: { label: "QA", model: "sonnet" },
  "web-qa": { label: "Web QA", model: "sonnet" },
  "memory-updater": { label: "Memory updater", model: "haiku" },
};

const eagleRole = (agentType: string) => (agentType.startsWith("dcv2:") ? EAGLE_EYE_ROLES[roleOf(agentType)] : undefined);

/** A run node's name: the Eagle-Eye role and its PR id ("Implementer PR2"); any other agent keeps its type. */
export function roleLabel(agentType: string, pr: string | null = null): string {
  const role = eagleRole(agentType);
  if (!role) return roleOf(agentType);
  return pr ? `${role.label} ${pr}` : role.label;
}

/** The model to show: the agent's own (from its transcript), else its Eagle-Eye role's frontmatter default. */
export function agentModel(agent: Pick<SubagentInfo, "agentType" | "model">): { model: string; source: "transcript" | "role" } | null {
  if (agent.model) return { model: agent.model, source: "transcript" };
  const role = eagleRole(agent.agentType);
  return role ? { model: role.model, source: "role" } : null;
}

/** Each agent id's PR, from the run trace's agent tree (`AgentNode.pr`). */
export function agentPrs(tree: readonly AgentNode[]): Map<string, string> {
  const out = new Map<string, string>();
  const walk = (node: AgentNode) => {
    if (node.pr) out.set(node.id, node.pr);
    node.children.forEach(walk);
  };
  tree.forEach(walk);
  return out;
}

/** Which role a stage hands work to. Stages with no role of their own (approvals, shipping, the end) draw no edge. */
const STAGE_ROLE: Readonly<Record<string, string>> = { planning: "planner", building: "implementer" };

const str = (v: unknown): string | null => (typeof v === "string" && v ? v : null);

/** A review round's verdict: approved is passed, changes asked a warning, anything else info. */
function verdictSeverity(verdict: string | null): Severity {
  const v = (verdict ?? "").toUpperCase();
  if (v.startsWith("APPROVED") || v === "PASS") return "passed";
  if (v.includes("REQUEST") || v.includes("FAIL") || v.includes("REVISION") || v.includes("CHANGES")) return "warning";
  return "info";
}

type Hop = { from: string; to: string; pr: string | null; severity: Severity };

/** The two ends (as roles, `main` for the orchestrator) and severity of one orchestration event; null for none. */
function hopOf(e: FlightEvent): Hop | null {
  const pr = str(e.attrs[ATTR.PR]);
  switch (e.kind) {
    case KIND.STAGE_CHANGE: {
      const role = STAGE_ROLE[str(e.attrs[ATTR.TO]) ?? e.name ?? ""];
      return role ? { from: "main", to: role, pr: null, severity: "info" } : null;
    }
    case KIND.REVIEW_ROUND:
      return pr ? { from: "implementer", to: "pr-reviewer", pr, severity: verdictSeverity(str(e.attrs[ATTR.VERDICT])) } : null;
    case KIND.CHECK_END: {
      if (!pr) return null;
      const severity: Severity = e.status === STATUS.PASS ? "passed" : e.status === STATUS.FAIL || e.status === "error" ? "critical" : "info";
      return { from: "implementer", to: "main", pr, severity };
    }
    case KIND.PR_STATE: {
      if (!pr) return null;
      switch (str(e.attrs[ATTR.TO]) ?? e.name) {
        case "reviewing":
          return { from: "implementer", to: "pr-reviewer", pr, severity: "info" };
        case "fixing":
          return { from: "pr-reviewer", to: "implementer", pr, severity: "warning" };
        case "qa":
          return { from: "pr-reviewer", to: "qa", pr, severity: "info" };
        case "reviewed":
          return { from: "pr-reviewer", to: "main", pr, severity: "passed" };
        case "needs-attention":
          return { from: "implementer", to: "main", pr, severity: "critical" };
        default:
          return { from: "main", to: "implementer", pr, severity: "info" };
      }
    }
    default:
      return null;
  }
}

/**
 * The handoff edges of a run: one per pair of nodes (either direction), drawn the way and with the severity of the
 * newest event between them. A role
 * resolves to its agent for that PR (by the trace's agent PRs), else the newest agent of the role; an event whose ends
 * are not on the graph draws nothing. Only the run's own lane counts; no event text is read.
 */
export function runHandoffs(
  events: readonly FlightEvent[],
  subagents: readonly SubagentInfo[],
  prs: ReadonlyMap<string, string>,
  input: Pick<GraphInput, "centre" | "nodes">,
): GraphLink[] {
  const onGraph = new Set(input.nodes.map((n) => n.id));
  const keyOf = (a: SubagentInfo) => a.agentId ?? a.toolUseId;
  const nodeOf = (role: string, pr: string | null): string | null => {
    if (role === "main") return input.centre.id;
    const mine = subagents.filter((a) => roleOf(a.agentType) === role && a.agentType.startsWith("dcv2:") && onGraph.has(keyOf(a)));
    const forPr = pr ? mine.filter((a) => a.agentId !== null && prs.get(a.agentId) === pr) : [];
    const from = forPr.length > 0 ? forPr : mine;
    const pick = from[from.length - 1];
    return pick ? keyOf(pick) : null;
  };
  const links = new Map<string, GraphLink & { at: string }>();
  for (const e of events) {
    if (e.agent.id !== ORCHESTRATION) continue;
    const hop = hopOf(e);
    if (!hop) continue;
    const from = nodeOf(hop.from, hop.pr);
    const to = nodeOf(hop.to, hop.pr);
    if (!from || !to || from === to) continue;
    // One edge per pair, either way round: the lines have no arrowheads, so two would only hide each other.
    const id = from < to ? `${from}|${to}` : `${to}|${from}`;
    const had = links.get(id);
    if (had && had.at > e.at) continue;
    links.set(id, { from, to, severity: hop.severity, kind: e.kind, at: e.at });
  }
  return [...links.values()].map(({ at: _at, ...link }) => link);
}
