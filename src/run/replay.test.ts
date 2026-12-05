import { describe, expect, it } from "vitest";
import type { FlightEvent } from "../flight/types";
import type { HookEvent, SubagentInfo } from "./observe";
import { replayAt, replayTimeline } from "./replay";

const T0 = Date.UTC(2026, 11, 5, 12, 0, 0);

const agent = (id: string, startedMs: number | null, finishedMs: number | null, status: string): SubagentInfo => ({
  toolUseId: `t-${id}`,
  agentId: id,
  agentType: "dcv2:implementer",
  description: null,
  status,
  background: true,
  startedMs,
  finishedMs,
});

const ev = (seq: number, atMs: number): HookEvent => ({
  seq,
  atMs,
  event: "PreToolUse",
  agentId: null,
  agentType: null,
  toolName: null,
  toolUseId: null,
  severity: "info",
});

const lane = (at: number) => ({ at: new Date(at).toISOString() }) as unknown as FlightEvent;

describe("replay", () => {
  const agents = [agent("a1", T0 + 1000, T0 + 5000, "completed"), agent("a2", T0 + 3000, T0 + 7000, "failed"), agent("a3", null, null, "spawned")];
  const timeline = replayTimeline([ev(3, T0 + 6000), ev(1, T0), ev(2, T0 + 4000)]);

  it("orders the events by seq", () => {
    expect(timeline.map((e) => e.seq)).toEqual([1, 2, 3]);
  });

  it("shows an agent from its start, running until its finish, then its own status", () => {
    const mid = replayAt(timeline, 1, { subagents: agents, orchestration: [], activity: "waiting" });
    expect(mid.atMs).toBe(T0 + 4000);
    expect(mid.events.map((e) => e.seq)).toEqual([1, 2]);
    expect(mid.subagents.map((a) => [a.agentId, a.status, a.finishedMs])).toEqual([
      ["a1", "running", null],
      ["a2", "running", null],
    ]);
    expect(mid.activity).toBe("working");
    const atSix = replayAt([...timeline, ev(4, T0 + 6500)], 2, { subagents: agents, orchestration: [], activity: "waiting" });
    expect(atSix.subagents.find((a) => a.agentId === "a1")?.status).toBe("completed");
  });

  it("the last event is the page as it is: every agent, the lane and the activity unchanged", () => {
    const end = replayAt(timeline, 2, { subagents: agents, orchestration: [lane(T0 + 9999)], activity: "waiting" });
    expect(end.subagents).toBe(agents);
    expect(end.orchestration).toHaveLength(1);
    expect(end.activity).toBe("waiting");
    expect(end.events).toHaveLength(3);
  });

  it("keeps the orchestration lane up to the cursor's time", () => {
    const at = replayAt(timeline, 1, { subagents: agents, orchestration: [lane(T0 + 100), lane(T0 + 4000), lane(T0 + 4001)], activity: null });
    expect(at.orchestration).toHaveLength(2);
  });

  it("a cursor past either end is held inside the timeline", () => {
    expect(replayAt(timeline, -3, { subagents: agents, orchestration: [], activity: null }).events).toHaveLength(1);
    expect(replayAt(timeline, 99, { subagents: agents, orchestration: [], activity: null }).events).toHaveLength(3);
  });
});
