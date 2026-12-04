// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { HubView as HubData } from "../run/hub";
import type { SubagentInfo } from "../run/observe";
import { HubView } from "./HubView";

const VIEW: HubData = {
  name: "toy-hub",
  release: "1.2.0",
  tested: true,
  versionNote: null,
  policy: "full",
  folders: [
    { folder: "projects/alpha", name: "alpha", agentType: "alpha" },
    { folder: "projects/beta", name: "beta", agentType: "beta" },
    { folder: "ops/gamma", name: "gamma", agentType: "ops-gamma" },
  ],
  roleRuns: [
    { time: "2026-01-15T08:00:00Z", atMs: 1, role: "reviewer", folder: "projects/alpha", provider: "toyai", model: "toy-large", exit: 0, secs: 42, severity: "passed" },
    { time: "2026-01-15T08:30:00Z", atMs: 2, role: "researcher", folder: "projects/beta", provider: "toyai", model: "toy-small", exit: 1, secs: 7, severity: "critical" },
  ],
  trail: [
    { kind: "journal", atMs: 3000, folder: "projects/alpha", sha: null, text: "Started the widget story." },
    { kind: "commit", atMs: 4000, folder: null, sha: "1a2b3c4", text: "sync toy notes" },
  ],
  events: [
    { seq: 1, time: "t", atMs: 1000, from: "main", to: "projects/alpha", kind: "note", severity: "info", lane: "you", text: "Please start.", repo: null, branch: null },
    { seq: 2, time: "t", atMs: 5000, from: "projects/alpha", to: "main", kind: "pushed", severity: "passed", lane: "writes", text: "Pushed the branch.", repo: "widgets", branch: "toy/widget" },
    { seq: 3, time: "t", atMs: 6000, from: "projects/beta", to: "main", kind: "sparkle", severity: "info", lane: "agents", text: "Unknown kind.", repo: null, branch: null },
  ],
  eventsFound: true,
};

const sub = (agentType: string, status: string): SubagentInfo => ({
  toolUseId: `t-${agentType}`,
  agentId: `a-${agentType}`,
  agentType,
  description: null,
  status,
  background: false,
  startedMs: 1,
  finishedMs: null,
});

const show = (view: HubData = VIEW, subagents: SubagentInfo[] = []) =>
  render(<HubView view={view} subagents={subagents} label="Claude · toy-hub" activity="working" />);

const lane = (name: string) => screen.getByRole("region", { name });

afterEach(cleanup);

describe("HubView", () => {
  it("hub_folder_lane_lists_folders: one card per folder, idle, working while its agent runs, done after", () => {
    show(VIEW, [sub("alpha", "running"), sub("ops-gamma", "completed")]);
    const folders = within(lane("Folder agents")).getAllByRole("listitem");
    expect(folders.map((li) => li.textContent)).toEqual([
      expect.stringMatching(/alpha.*working/),
      expect.stringMatching(/beta.*idle/),
      expect.stringMatching(/gamma.*done/),
    ]);
    // The main session sits in the centre, with how many folder agents work.
    const centre = lane("Main session");
    expect(centre.textContent).toContain("Claude · toy-hub");
    expect(centre.textContent).toContain("1 folder agent working");
  });

  it("hub_role_runs_from_delegations_journal: a non-zero exit shows as critical", () => {
    show();
    const runs = within(lane("Role runs")).getAllByRole("listitem");
    // Newest first.
    expect(runs).toHaveLength(2);
    expect(within(runs[0]!).getByText("exit 1").className).toContain("tone-danger");
    expect(runs[0]!.textContent).toContain("researcher");
    expect(runs[0]!.textContent).toContain("toy-small");
    expect(within(runs[1]!).getByText("exit 0").className).toContain("tone-success");
  });

  it("hub_trail_from_journal_and_git: today's journal entries and hub commits, filterable as writes out", () => {
    show();
    const trail = within(lane("Hub trail")).getAllByRole("listitem");
    expect(trail.map((li) => li.textContent)).toEqual([expect.stringContaining("Started the widget story."), expect.stringContaining("1a2b3c4")]);
    const log = () => within(screen.getByRole("list", { name: "Hub log" })).getAllByRole("listitem").map((li) => li.textContent);
    expect(log()).toHaveLength(5);
    fireEvent.click(screen.getByRole("button", { name: "Writes out" }));
    expect(log()).toEqual([expect.stringContaining("Pushed the branch."), expect.stringContaining("sync toy notes"), expect.stringContaining("Started the widget story.")]);
    fireEvent.click(screen.getByRole("button", { name: "You" }));
    expect(log()).toEqual([expect.stringContaining("Please start.")]);
    fireEvent.click(screen.getByRole("button", { name: "Agents" }));
    expect(log()).toEqual([expect.stringContaining("Unknown kind.")]);
    fireEvent.click(screen.getByRole("button", { name: "All" }));
    expect(log()).toHaveLength(5);
  });

  it("hub_text_follows_capture_policy: text under full, marked under redacted, hidden under metadata", () => {
    show();
    expect(screen.queryAllByText(/Hidden by the capture policy/)).toHaveLength(0);
    cleanup();
    show({ ...VIEW, policy: "redacted" });
    expect(screen.getAllByText("redacted").length).toBeGreaterThan(0);
    cleanup();
    const hidden: HubData = {
      ...VIEW,
      policy: "metadata",
      trail: VIEW.trail.map((t) => ({ ...t, text: null })),
      events: VIEW.events.map((e) => ({ ...e, text: null })),
    };
    show(hidden);
    expect(screen.queryByText("Started the widget story.")).toBeNull();
    expect(screen.queryByText("Pushed the branch.")).toBeNull();
    // Each trail item (lane and log) and each event says why its text is missing; the metadata stays.
    expect(screen.getAllByText("Hidden by the capture policy (metadata)")).toHaveLength(7);
    expect(within(lane("Hub trail")).getByText(/1a2b3c4/)).toBeTruthy();
  });

  it("hub_template_version_checked: a release other than the tested one says so", () => {
    show();
    expect(screen.queryByText("hub version not tested")).toBeNull();
    cleanup();
    show({ ...VIEW, release: "1.3.0", tested: false, versionNote: "hub version not tested" });
    expect(screen.getByText("hub version not tested")).toBeTruthy();
    expect(screen.getByText(/release 1\.3\.0/)).toBeTruthy();
  });

  it("hub_missing_parts_degrade: an empty hub reads as empty lanes, and a missing events log is normal", () => {
    show({ ...VIEW, release: null, tested: false, versionNote: "hub version not tested", folders: [], roleRuns: [], trail: [], events: [], eventsFound: false });
    expect(within(lane("Folder agents")).getByText("No folder in this hub.")).toBeTruthy();
    expect(within(lane("Role runs")).getByText("No role run this month.")).toBeTruthy();
    expect(within(lane("Hub trail")).getByText("Nothing written today.")).toBeTruthy();
    expect(screen.getByText("No hub event log yet (that is normal).")).toBeTruthy();
  });
});
