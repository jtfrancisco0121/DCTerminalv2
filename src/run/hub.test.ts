import { describe, expect, it } from "vitest";
import { folderLane, hubLog, hubText, type HubView } from "./hub";
import type { SubagentInfo } from "./observe";

const agent = (agentType: string, status: string): SubagentInfo => ({
  toolUseId: `t-${agentType}-${status}`,
  agentId: `a-${agentType}-${status}`,
  agentType,
  description: null,
  status,
  background: false,
  startedMs: 1,
  finishedMs: null,
});

const FOLDERS: HubView["folders"] = [
  { folder: "projects/alpha", name: "alpha", agentType: "alpha" },
  { folder: "projects/beta", name: "beta", agentType: "beta" },
  { folder: "ops/gamma", name: "gamma", agentType: "ops-gamma" },
];

describe("hub_folder_lane_lists_folders", () => {
  it("lists every folder, idle by default", () => {
    expect(folderLane(FOLDERS, []).map((f) => [f.folder, f.status])).toEqual([
      ["projects/alpha", "idle"],
      ["projects/beta", "idle"],
      ["ops/gamma", "idle"],
    ]);
  });

  it("is working while a sub-agent of its agent type runs, and done after", () => {
    const lane = folderLane(FOLDERS, [agent("alpha", "running"), agent("ops-gamma", "completed"), agent("dcv2:implementer", "running")]);
    expect(lane.map((f) => f.status)).toEqual(["working", "idle", "done"]);
    // A second, running agent of a folder that finished before: working again.
    const again = folderLane(FOLDERS, [agent("ops-gamma", "completed"), agent("ops-gamma", "spawned")]);
    expect(again[2]!.status).toBe("working");
    expect(again[2]!.runs).toBe(2);
    // A failed run is done too.
    expect(folderLane(FOLDERS, [agent("beta", "failed")])[1]!.status).toBe("done");
  });
});

describe("hub_text_follows_capture_policy", () => {
  it("shows the text under full, says redacted under redacted, hides it under metadata and off", () => {
    expect(hubText("Pushed the branch.", "full")).toEqual({ text: "Pushed the branch.", note: null });
    expect(hubText("Pushed [redacted: a GitHub token]", "redacted")).toEqual({ text: "Pushed [redacted: a GitHub token]", note: "redacted" });
    expect(hubText(null, "metadata")).toEqual({ text: null, note: "Hidden by the capture policy (metadata)" });
    expect(hubText(null, "off")).toEqual({ text: null, note: "Hidden by the capture policy (off)" });
    // Text that slipped through under a hiding policy is never shown.
    expect(hubText("leak", "metadata").text).toBeNull();
  });
});

describe("hub log", () => {
  const view: Pick<HubView, "events" | "trail"> = {
    events: [
      { seq: 1, time: "t", atMs: 1000, from: "main", to: "projects/alpha", kind: "note", severity: "info", lane: "you", text: "go", repo: null, branch: null },
      { seq: 2, time: "t", atMs: 3000, from: "projects/alpha", to: "main", kind: "pushed", severity: "passed", lane: "writes", text: "pushed", repo: "widgets", branch: "toy/w" },
      { seq: 3, time: "t", atMs: null, from: "projects/beta", to: "main", kind: "idle", severity: "info", lane: "agents", text: "idle", repo: null, branch: null },
    ],
    trail: [{ kind: "commit", atMs: 2000, folder: null, sha: "1a2b3c4", text: "sync" }],
  };

  it("hub_trail_from_journal_and_git: journal entries and commits are writes out, merged newest first", () => {
    expect(hubLog(view, "all").map((r) => r.key)).toEqual(["e2", "t0", "e1", "e3"]);
    expect(hubLog(view, "writes").map((r) => r.key)).toEqual(["e2", "t0"]);
    expect(hubLog(view, "you").map((r) => r.key)).toEqual(["e1"]);
    expect(hubLog(view, "agents").map((r) => r.key)).toEqual(["e3"]);
  });
});
