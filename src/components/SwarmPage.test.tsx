// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { NotifySettings } from "../bridge";
import type { FlightEvent, SessionView } from "../flight/types";
import type { PrView, RunView } from "../run/api";
import type { HubTab, HubView } from "../run/hub";
import type { HookEvent, SubagentInfo, SwarmFeed, TabObservation } from "../run/observe";

const handlers = new Map<string, () => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: () => void) => {
    handlers.set(name, handler);
    return () => handlers.delete(name);
  }),
}));

const observeTab = vi.fn<(tabId: string) => Promise<TabObservation>>();
const swarmTab = vi.fn<(tabId: string, sinceSeq?: number) => Promise<SwarmFeed>>();
vi.mock("../run/observe", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../run/observe")>()),
  observeTab: (tabId: string) => observeTab(tabId),
  swarmTab: (tabId: string, sinceSeq?: number) => swarmTab(tabId, sinceSeq),
}));

const hubTab = vi.fn<(tabId: string) => Promise<HubTab>>();
vi.mock("../run/hub", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../run/hub")>()),
  hubTab: (tabId: string) => hubTab(tabId),
}));

const flightSession = vi.fn<(request: unknown) => Promise<SessionView>>();
const flightContent = vi.fn<(target: unknown, ref: unknown) => Promise<{ text: string; redactions: number; policy: string }>>();
vi.mock("../flight/api", () => ({
  flightSession: (request: unknown) => flightSession(request),
  flightContent: (target: unknown, ref: unknown) => flightContent(target, ref),
}));

const setNotifySettings = vi.fn<(notify: NotifySettings) => Promise<NotifySettings>>();
vi.mock("../bridge", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../bridge")>()),
  setNotifySettings: (notify: NotifySettings) => setNotifySettings(notify),
}));

const readRun = vi.fn<(runDir: string) => Promise<RunView>>();
vi.mock("../run/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../run/api")>()),
  readRun: (runDir: string) => readRun(runDir),
}));

const { SwarmPage } = await import("./SwarmPage");

const NOW = Date.UTC(2026, 11, 5, 12, 0, 0);

const agent = (over: Partial<SubagentInfo>): SubagentInfo => ({
  toolUseId: "t1",
  agentId: "a1",
  agentType: "dcv2:implementer",
  description: "Build PR1",
  status: "running",
  background: true,
  startedMs: NOW - 125_000,
  finishedMs: null,
  parent: null,
  model: "claude-sonnet-5",
  totalTokens: 48_200,
  costUsd: 0.21,
  ...over,
});

const seen = (subagents: SubagentInfo[]): TabObservation => ({
  hook: { activity: "working", lastEvent: "PreToolUse", updatedMs: NOW, subagentsRunning: 1, toolRunning: true, sessionId: "s-1" },
  hooksActive: true,
  hooksInstalled: true,
  transcriptFound: true,
  context: null,
  subagents,
  usage: {
    stages: [],
    agents: [],
    totalTokens: 120_000,
    totalCostUsd: 1.5,
    minutes: 4,
    messages: 9,
  },
  stall: null,
});

const event = (seq: number, severity: HookEvent["severity"], name = "PreToolUse", agentId: string | null = "a1"): HookEvent => ({
  seq,
  atMs: NOW - 60_000 + seq * 1000,
  event: name,
  agentId,
  agentType: agentId ? "dcv2:implementer" : null,
  toolName: "Bash",
  toolUseId: null,
  severity,
});

const AGENTS = [
  agent({}),
  agent({
    toolUseId: "t2",
    agentId: "a2",
    agentType: "dcv2:pr-reviewer",
    model: "claude-opus-5-5",
    totalTokens: 9_000,
    status: "completed",
    startedMs: NOW - 300_000,
    finishedMs: NOW - 240_000,
  }),
  agent({ toolUseId: "t3", agentId: "a3", agentType: "dcv2:memory-updater", status: "completed", totalTokens: 1_000 }),
];
const EVENTS = [event(1, "info", "SubagentStart"), event(2, "passed", "SubagentStop"), event(3, "warning", "PermissionRequest", null), event(4, "critical", "PostToolUseFailure")];

const llmCall = (agentId: string, offset: number): FlightEvent =>
  ({
    schema: 1,
    id: `e${offset}`,
    trace: "tr",
    session: "s-1",
    agent: { id: agentId, parent: "main", kind: "subagent", type: null, role: null, pr: null },
    provider: { name: "claude", version: null, model: null },
    kind: "llm.call",
    at: "2026-12-05T11:59:00Z",
    span: null,
    status: null,
    name: null,
    attrs: {},
    usage: null,
    content: { ref: { file: "/x/agent-a1.jsonl", offset, len: 10, sha256: "h" }, policy: "full", redactions: 0 },
    derived: null,
  }) as unknown as FlightEvent;

const session = (policy: SessionView["policy"]): SessionView => ({
  status: policy === "off" ? "off" : "ok",
  trace: "tr",
  policy,
  agents: [],
  failures: [],
  page: { events: policy === "off" ? [] : [llmCall("a1", 1), llmCall("a1", 2)], nextCursor: null },
  notices: [],
});

const flush = () => act(async () => {});

function page(
  props: {
    runDir?: string | null;
    configDir?: string | null;
    notify?: NotifySettings | null;
    onNotifySaved?: (notify: NotifySettings) => void;
    focusSeq?: number | null;
    onOpenTrace?: (agentId: string) => void;
    onPopOut?: () => void;
    onPopIn?: () => void;
  } = {},
) {
  return render(<SwarmPage tabId="tab-1" label="Claude · hub" configDir="/u/.claude" {...props} onClose={() => {}} />);
}

describe("SwarmPage", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
    handlers.clear();
    observeTab.mockReset().mockResolvedValue(seen(AGENTS));
    swarmTab.mockReset().mockResolvedValue({ events: EVENTS, lastSeq: 4, gap: false });
    flightSession.mockReset().mockResolvedValue(session("metadata"));
    flightContent.mockReset().mockResolvedValue({ text: "All tests pass.", redactions: 0, policy: "full" });
    hubTab.mockReset().mockResolvedValue({ hub: null });
    setNotifySettings.mockReset().mockImplementation(async (notify) => notify);
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("kpis_render", async () => {
    page();
    await flush();
    const tiles = screen.getByRole("list", { name: "Swarm figures" });
    const tile = (name: string) => within(tiles).getByText(name).closest("li")!.textContent;
    expect(tile("Agents")).toContain("1 running");
    expect(tile("Agents")).toContain("2 done");
    expect(tile("Tokens")).toContain("120k");
    expect(tile("Cost")).toContain("$1.50");
    expect(tile("Cost")).toContain("estimate");
    expect(tile("Events")).toContain("4");
    expect(tile("Warnings + critical")).toContain("2");
    expect(tile("Memory updates")).toContain("1");
  });

  it("pop out and pop in show only where the page can do them (dcv2-013)", async () => {
    const onPopOut = vi.fn();
    const first = page({ onPopOut });
    await flush();
    fireEvent.click(screen.getByRole("button", { name: "Pop out" }));
    expect(onPopOut).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Pop in" })).toBeNull();
    first.unmount();
    const onPopIn = vi.fn();
    page({ onPopIn });
    await flush();
    fireEvent.click(screen.getByRole("button", { name: "Pop in" }));
    expect(onPopIn).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: "Pop out" })).toBeNull();
  });

  it("agent_cards_show_role_model_tokens_time", async () => {
    page();
    await flush();
    const cards = screen.getByRole("list", { name: "Agents" });
    const implementer = within(cards).getByRole("button", { name: /^implementer/ });
    expect(implementer.textContent).toContain("claude-sonnet-5");
    expect(implementer.textContent).toContain("48k tokens");
    expect(implementer.textContent).toContain("2 min");
    expect(implementer.textContent).toContain("running");
    const reviewer = within(cards).getByRole("button", { name: /^pr-reviewer/ });
    expect(reviewer.textContent).toContain("claude-opus-5-5");
    expect(reviewer.textContent).toContain("9k tokens");
    expect(reviewer.textContent).toContain("1 min");
    expect(reviewer.textContent).toContain("completed");
  });

  it("event_log_filters_by_severity", async () => {
    page();
    await flush();
    const log = screen.getByRole("list", { name: "Event log" });
    expect(within(log).getAllByRole("listitem")).toHaveLength(4);
    const critical = screen.getByRole("button", { name: "Critical" });
    fireEvent.click(critical);
    expect(critical.getAttribute("aria-pressed")).toBe("true");
    const rows = within(log).getAllByRole("listitem");
    expect(rows).toHaveLength(1);
    expect(rows[0]!.textContent).toContain("PostToolUseFailure");
    fireEvent.click(screen.getByRole("button", { name: "All" }));
    expect(within(log).getAllByRole("listitem")).toHaveLength(4);
  });

  it("refreshes_on_tab_state_push", async () => {
    page();
    await flush();
    expect(swarmTab).toHaveBeenLastCalledWith("tab-1", undefined);
    swarmTab.mockResolvedValueOnce({ events: [event(5, "critical", "StopFailure")], lastSeq: 5, gap: false });
    await act(async () => handlers.get("tab-state")?.());
    expect(swarmTab).toHaveBeenLastCalledWith("tab-1", 4);
    const log = screen.getByRole("list", { name: "Event log" });
    expect(within(log).getAllByRole("listitem")).toHaveLength(5);
    expect(log.textContent).toContain("StopFailure");

    // A gap: the page reads the whole feed again and keeps only that.
    swarmTab
      .mockResolvedValueOnce({ events: [], lastSeq: 900, gap: true })
      .mockResolvedValueOnce({ events: [event(899, "info", "Stop"), event(900, "passed", "SubagentStop")], lastSeq: 900, gap: false });
    await act(async () => handlers.get("tab-state")?.());
    expect(swarmTab.mock.calls.slice(-2)).toEqual([
      ["tab-1", 5],
      ["tab-1", undefined],
    ]);
    expect(within(log).getAllByRole("listitem")).toHaveLength(2);
  });

  it("refreshes_on_tab_state_push: an older response that resolves last never wins", async () => {
    page();
    await flush();
    const deferred = <T,>() => {
      let resolve!: (value: T) => void;
      const promise = new Promise<T>((r) => (resolve = r));
      return { promise, resolve };
    };
    const olderSeen = deferred<TabObservation>();
    const olderFeed = deferred<SwarmFeed>();
    const newerSeen = deferred<TabObservation>();
    const newerFeed = deferred<SwarmFeed>();
    observeTab.mockImplementationOnce(() => olderSeen.promise).mockImplementationOnce(() => newerSeen.promise);
    swarmTab.mockImplementationOnce(() => olderFeed.promise).mockImplementationOnce(() => newerFeed.promise);
    await act(async () => handlers.get("tab-state")?.());
    await act(async () => handlers.get("tab-state")?.());

    // The newer call answers first, then the older one: the older answer is dropped.
    newerSeen.resolve(seen(AGENTS));
    newerFeed.resolve({ events: [event(5, "critical", "StopFailure")], lastSeq: 5, gap: false });
    await flush();
    olderSeen.resolve(seen([]));
    olderFeed.resolve({ events: [], lastSeq: 4, gap: true });
    await flush();

    expect(screen.getAllByRole("button", { name: /^implementer/ }).length).toBeGreaterThan(0);
    expect(within(screen.getByRole("list", { name: "Event log" })).getAllByRole("listitem")).toHaveLength(5);
    swarmTab.mockResolvedValueOnce({ events: [], lastSeq: 5, gap: false });
    await act(async () => handlers.get("tab-state")?.());
    expect(swarmTab).toHaveBeenLastCalledWith("tab-1", 5);
  });

  it("plain_tab_without_run_works", async () => {
    flightSession.mockResolvedValue(session("full"));
    page({ runDir: null });
    await flush();
    await flush();
    expect(screen.getByRole("heading", { name: /Swarm/ })).toBeTruthy();
    expect(screen.getAllByRole("button", { name: /^implementer/ }).length).toBeGreaterThan(0);
    expect(flightSession).toHaveBeenCalledWith(expect.objectContaining({ configDir: "/u/.claude", sessionId: "s-1", agent: "a1" }));
    expect(flightSession.mock.calls[0]![0]).not.toHaveProperty("runDir");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("plain_tab_without_run_works: no session yet reads no trace", async () => {
    observeTab.mockResolvedValue({ ...seen([]), hook: null, usage: null });
    swarmTab.mockResolvedValue({ events: [], lastSeq: 0, gap: false });
    page({ runDir: null });
    await flush();
    expect(screen.getByText(/No sub-agent has started/)).toBeTruthy();
    expect(flightSession).not.toHaveBeenCalled();
  });

  it("side_card_last_message_follows_capture_policy", async () => {
    const card = async (policy: SessionView["policy"], text: string, redactions = 0) => {
      flightSession.mockResolvedValue(session(policy));
      flightContent.mockReset().mockResolvedValue({ text, redactions, policy });
      const view = page();
      await flush();
      await flush();
      const side = screen.getByRole("region", { name: "Selected agent" });
      const task = within(side).getByText("Task").nextElementSibling?.textContent ?? "";
      const out = { text: side.textContent ?? "", task, contentCalls: flightContent.mock.calls.length };
      view.unmount();
      return out;
    };

    const full = await card("full", "All tests pass.");
    expect(full.text).toContain("All tests pass.");
    expect(full.task).toBe("Build PR1");
    expect(flightContent).toHaveBeenCalledWith(expect.objectContaining({ configDir: "/u/.claude", sessionId: "s-1" }), expect.objectContaining({ offset: 2 }));

    const redacted = await card("redacted", "DB_PASSWORD=[redacted: secret]", 1);
    expect(redacted.text).toContain("DB_PASSWORD=[redacted: secret]");
    expect(redacted.text).toContain("1 redacted");
    expect(redacted.task).toBe("Build PR1");

    for (const policy of ["metadata", "off"] as const) {
      const hidden = await card(policy, "should never show");
      expect(hidden.text).not.toContain("should never show");
      expect(hidden.text).toContain(`Hidden by the capture policy (${policy})`);
      expect(hidden.contentCalls).toBe(0);
      // The task description is the agent's prompt summary: hidden with the message.
      expect(hidden.text).not.toContain("Build PR1");
      expect(hidden.task).toBe("Hidden by the capture policy");
    }
  });

  it("selecting another agent's card shows it in the side card", async () => {
    page();
    await flush();
    const reviewer = screen.getByRole("button", { name: /^pr-reviewer/ });
    fireEvent.click(reviewer);
    await flush();
    expect(reviewer.getAttribute("aria-pressed")).toBe("true");
    const side = screen.getByRole("region", { name: "Selected agent" });
    expect(side.textContent).toContain("pr-reviewer");
    expect(flightSession).toHaveBeenLastCalledWith(expect.objectContaining({ agent: "a2" }));
  });

  it("SwarmGraph.click_node_opens_side_card", async () => {
    page();
    await flush();
    const graph = screen.getByRole("group", { name: "Agent graph" });
    const reviewer = within(graph).getByRole("button", { name: "Agent pr-reviewer, Passed" });
    fireEvent.click(reviewer);
    await flush();
    // The page's own selection and side card: the graph node and the agent card agree, and there is one side card.
    expect(reviewer.getAttribute("aria-pressed")).toBe("true");
    expect(within(screen.getByRole("list", { name: "Agents" })).getByRole("button", { name: /^pr-reviewer/ }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getAllByRole("region", { name: "Selected agent" })).toHaveLength(1);
    expect(screen.getByRole("region", { name: "Selected agent" }).textContent).toContain("pr-reviewer");
    expect(flightSession).toHaveBeenLastCalledWith(expect.objectContaining({ agent: "a2" }));
    // And back the other way: a card selects its node.
    fireEvent.click(within(screen.getByRole("list", { name: "Agents" })).getByRole("button", { name: /^implementer/ }));
    await flush();
    expect(within(graph).getByRole("button", { name: "Agent implementer, Working" }).getAttribute("aria-pressed")).toBe("true");
    expect(reviewer.getAttribute("aria-pressed")).toBe("false");
  });

  it("the graph's '+N more' node takes the keyboard to the agent list", async () => {
    observeTab.mockResolvedValue(seen(Array.from({ length: 40 }, (_, i) => agent({ agentId: `x${i}`, toolUseId: `tx${i}`, status: "completed" }))));
    page();
    await flush();
    fireEvent.click(within(screen.getByRole("group", { name: "Agent graph" })).getByRole("button", { name: /^Show \d+ more agents/ }));
    const cards = screen.getByRole("list", { name: "Agents" });
    expect(cards.contains(document.activeElement)).toBe(true);
  });

  it("a hub tab's graph puts the folder agents, role runs and trail round the main session", async () => {
    const hub: HubView = {
      name: "toy-hub",
      release: "1.2.0",
      tested: true,
      versionNote: null,
      policy: "metadata",
      folders: [{ folder: "projects/alpha", name: "alpha", agentType: "alpha" }],
      roleRuns: [{ time: null, atMs: 1, role: "reviewer", folder: null, provider: null, model: null, exit: 0, secs: 3, severity: "passed" }],
      trail: [{ kind: "journal", atMs: 2, folder: "projects/alpha", sha: null, text: null }],
      events: [],
      eventsFound: false,
    };
    hubTab.mockResolvedValue({ hub });
    observeTab.mockResolvedValue(seen([agent({ toolUseId: "t9", agentId: "a9", agentType: "alpha", status: "running" })]));
    page();
    await flush();
    const graph = screen.getByRole("group", { name: "Agent graph" });
    const names = within(graph).getAllByRole("button").map((b) => b.getAttribute("aria-label"));
    expect(names).toEqual([
      "Main session Claude · hub, Working",
      "Folder agent alpha, Working",
      "Journal projects/alpha, Passed",
      "Role run reviewer, Passed",
    ]);
    // The folder node opens its running agent in the side card.
    fireEvent.click(within(graph).getByRole("button", { name: "Folder agent alpha, Working" }));
    await flush();
    expect(flightSession).toHaveBeenLastCalledWith(expect.objectContaining({ agent: "a9" }));
  });

  it("hub_detected_from_tab_cwd: a hub tab shows the hub view, and keeps it live", async () => {
    const hub: HubView = {
      name: "toy-hub",
      release: "1.2.0",
      tested: true,
      versionNote: null,
      policy: "full",
      folders: [{ folder: "projects/alpha", name: "alpha", agentType: "alpha" }],
      roleRuns: [],
      trail: [],
      events: [],
      eventsFound: false,
    };
    hubTab.mockResolvedValue({ hub });
    observeTab.mockResolvedValue(seen([...AGENTS, agent({ toolUseId: "t9", agentId: "a9", agentType: "alpha", status: "running" })]));
    page();
    await flush();
    expect(hubTab).toHaveBeenCalledWith("tab-1");
    const view = screen.getByRole("region", { name: "Hub" });
    expect(view.textContent).toContain("Hub · toy-hub");
    expect(within(screen.getByRole("region", { name: "Folder agents" })).getByText("working")).toBeTruthy();
    await act(async () => handlers.get("tab-state")?.());
    expect(hubTab).toHaveBeenCalledTimes(2);
  });

  it("hub_detected_from_tab_cwd: a tab that is not a hub shows no hub view and is not asked again", async () => {
    page();
    await flush();
    expect(screen.queryByRole("region", { name: "Hub" })).toBeNull();
    await act(async () => handlers.get("tab-state")?.());
    expect(hubTab).toHaveBeenCalledTimes(1);
    // A failed hub read never breaks the page.
    cleanup();
    hubTab.mockReset().mockRejectedValue(new Error("no backend"));
    page();
    await flush();
    expect(screen.queryByRole("region", { name: "Hub" })).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("list", { name: "Agents" })).toBeTruthy();
  });

  it("a slow or failing hub read never holds back the swarm updates", async () => {
    // A hub read that never answers.
    hubTab.mockReturnValue(new Promise<HubTab>(() => {}));
    page();
    await flush();
    const log = screen.getByRole("list", { name: "Event log" });
    expect(within(log).getAllByRole("listitem")).toHaveLength(4);
    swarmTab.mockResolvedValueOnce({ events: [event(5, "critical", "StopFailure")], lastSeq: 5, gap: false });
    await act(async () => handlers.get("tab-state")?.());
    expect(within(log).getAllByRole("listitem")).toHaveLength(5);
    // The hanging read is not asked again on top of itself.
    expect(hubTab).toHaveBeenCalledTimes(1);
    // A hub read that fails: the same.
    cleanup();
    hubTab.mockReset().mockRejectedValue(new Error("hub unreadable"));
    page();
    await flush();
    expect(within(screen.getByRole("list", { name: "Event log" })).getAllByRole("listitem")).toHaveLength(4);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("critical_alert_toggle_default_off: off by default, and turning it on saves the setting", async () => {
    const saved = vi.fn();
    const notify: NotifySettings = { master: true, events: { "needs-you": false } };
    page({ notify, onNotifySaved: saved });
    await flush();
    const toggle = screen.getByRole("checkbox", { name: "Turn on alerts for critical findings" }) as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    expect(setNotifySettings).not.toHaveBeenCalled();
    await act(async () => {
      fireEvent.click(toggle);
    });
    // The other switches are kept; only the critical-finding one is added.
    expect(setNotifySettings).toHaveBeenCalledWith({ master: true, events: { "needs-you": false, "critical-finding": true } });
    expect(saved).toHaveBeenCalledWith({ master: true, events: { "needs-you": false, "critical-finding": true } });
  });

  it("critical_alert_toggle_default_off: a saved on shows on; the master switch off disables it", async () => {
    page({ notify: { master: true, events: { "critical-finding": true } } });
    await flush();
    expect((screen.getByRole("checkbox", { name: "Turn on alerts for critical findings" }) as HTMLInputElement).checked).toBe(true);
    cleanup();
    page({ notify: { master: false, events: { "critical-finding": true } } });
    await flush();
    expect((screen.getByRole("checkbox", { name: "Turn on alerts for critical findings" }) as HTMLInputElement).disabled).toBe(true);
    expect(screen.getByText(/Notifications are off in Settings/)).toBeTruthy();
  });

  it("waiting_alert_separate_toggle_default_off: its own switch, off by default, saved apart from critical findings", async () => {
    const saved = vi.fn();
    const notify: NotifySettings = { master: true, events: { "critical-finding": true } };
    page({ notify, onNotifySaved: saved });
    await flush();
    const waiting = screen.getByRole("checkbox", { name: "Alert when an agent is waiting on me" }) as HTMLInputElement;
    const critical = screen.getByRole("checkbox", { name: "Turn on alerts for critical findings" }) as HTMLInputElement;
    // An old settings file (no agent-waiting key): off, while critical findings stay on.
    expect(waiting.checked).toBe(false);
    expect(critical.checked).toBe(true);
    await act(async () => {
      fireEvent.click(waiting);
    });
    expect(setNotifySettings).toHaveBeenCalledWith({ master: true, events: { "critical-finding": true, "agent-waiting": true } });
    expect(saved).toHaveBeenCalledWith({ master: true, events: { "critical-finding": true, "agent-waiting": true } });
    cleanup();
    page({ notify: { master: false, events: { "agent-waiting": true } } });
    await flush();
    const off = screen.getByRole("checkbox", { name: "Alert when an agent is waiting on me" }) as HTMLInputElement;
    expect(off.checked).toBe(true);
    expect(off.disabled).toBe(true);
  });

  it("alert_opens_swarm_on_agent: the alert's event is highlighted and its agent selected", async () => {
    swarmTab.mockResolvedValue({
      events: [...EVENTS, { ...event(5, "critical", "PostToolUseFailure", "a2"), agentType: "dcv2:pr-reviewer" }],
      lastSeq: 5,
      gap: false,
    });
    page({ focusSeq: 5 });
    await flush();
    // The severity filter would hide nothing; the row is marked as the current one.
    const log = screen.getByRole("list", { name: "Event log" });
    const current = within(log)
      .getAllByRole("listitem")
      .filter((row) => row.getAttribute("aria-current") === "true");
    expect(current).toHaveLength(1);
    expect(current[0]!.className).toContain("swarm-log-row-focus");
    expect(current[0]!.textContent).toContain("pr-reviewer");
    const side = screen.getByRole("region", { name: "Selected agent" });
    expect(within(side).getByRole("heading", { level: 3 }).textContent).toBe("pr-reviewer");
    // The person can still pick another agent afterwards.
    fireEvent.click(within(screen.getByRole("list", { name: "Agents" })).getByRole("button", { name: /^implementer/ }));
    await flush();
    expect(within(side).getByRole("heading", { level: 3 }).textContent).toBe("implementer");
  });

  it("alert_opens_swarm_on_agent: no focus marks no row", async () => {
    page();
    await flush();
    const log = screen.getByRole("list", { name: "Event log" });
    expect(within(log).getAllByRole("listitem").some((row) => row.hasAttribute("aria-current"))).toBe(false);
  });
});

const pr = (id: string, title: string, state: string, dependsOn: string[]): PrView =>
  ({ id, title, state, dependsOn, review: { round: 1, verdict: null, openFindings: null } }) as unknown as PrView;

const RUN = {
  runId: "r-1",
  runDir: "/runs/r-1",
  stage: "building",
  prs: [pr("PR1", "Add the login form", "reviewed", []), pr("PR2", "Wire the session store", "fixing", ["PR1"]), pr("PR3", "Docs", "pending", ["PR1", "PR2"])],
} as unknown as RunView;

const orchestration = (kind: string, attrs: Record<string, unknown>, status: string | null = null): FlightEvent =>
  ({
    ...llmCall("orchestration", 9),
    agent: { id: "orchestration", parent: null, kind: "orchestration", type: null, role: null, pr: null },
    kind,
    status,
    attrs,
  }) as unknown as FlightEvent;

describe("SwarmPage on a run tab", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
    handlers.clear();
    observeTab.mockReset().mockResolvedValue(seen(AGENTS));
    swarmTab.mockReset().mockResolvedValue({ events: EVENTS, lastSeq: 4, gap: false });
    hubTab.mockReset().mockResolvedValue({ hub: null });
    readRun.mockReset().mockResolvedValue(RUN);
    flightContent.mockReset().mockResolvedValue({ text: "done", redactions: 0, policy: "full" });
    flightSession.mockReset().mockImplementation(async (request) => {
      const view = session("full");
      if ((request as { agent?: string }).agent !== "orchestration") return view;
      return {
        ...view,
        agents: [{ id: "a1", pr: "PR2", children: [] } as unknown as SessionView["agents"][number]],
        page: { events: [orchestration("check.end", { pr: "PR2", source: "app" }, "fail")], nextCursor: null },
      };
    });
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("SwarmPage.run_orders_table_shows_depends_on", async () => {
    page({ runDir: "/runs/r-1" });
    await flush();
    await flush();
    expect(readRun).toHaveBeenCalledWith("/runs/r-1");
    const table = screen.getByRole("table", { name: "Work orders" });
    const row = (id: string) => within(table).getByRole("rowheader", { name: id }).closest("tr")!.textContent ?? "";
    expect(row("PR1")).toContain("Add the login form");
    expect(row("PR1")).toContain("reviewed");
    expect(row("PR1")).toContain("—");
    expect(row("PR2")).toContain("fixing");
    expect(row("PR2")).toContain("PR1");
    expect(row("PR3")).toContain("PR1, PR2");
  });

  it("SwarmPage.run_orders_table_shows_depends_on: titles follow the capture policy", async () => {
    flightSession.mockImplementation(async () => session("metadata"));
    page({ runDir: "/runs/r-1" });
    await flush();
    await flush();
    const table = screen.getByRole("table", { name: "Work orders" });
    expect(table.textContent).not.toContain("Add the login form");
    expect(table.textContent).toContain("Hidden by the capture policy");
    expect(table.textContent).toContain("PR1, PR2");
  });

  it("a plain tab has no orders table and reads no run", async () => {
    page({ runDir: null });
    await flush();
    expect(screen.queryByRole("table", { name: "Work orders" })).toBeNull();
    expect(readRun).not.toHaveBeenCalled();
    expect(flightSession.mock.calls.some(([r]) => (r as { agent?: string }).agent === "orchestration")).toBe(false);
  });

  it("names run nodes by role and draws the run's handoffs", async () => {
    const { container } = page({ runDir: "/runs/r-1" });
    await flush();
    await flush();
    const graph = screen.getByRole("group", { name: "Agent graph" });
    expect(within(graph).getByRole("button", { name: /^Agent Implementer PR2, Working/ })).toBeTruthy();
    expect(container.querySelector('[data-edge="h:a1>main"]')?.getAttribute("class")).toContain("swarm-edge--critical");
    expect(graph.textContent).not.toContain("Build PR1");
  });

  it("SwarmPage.open_trace_on_node", async () => {
    const onOpenTrace = vi.fn();
    page({ runDir: "/runs/r-1", onOpenTrace });
    await flush();
    await flush();
    const graph = screen.getByRole("group", { name: "Agent graph" });
    fireEvent.click(within(graph).getByRole("button", { name: /^Agent PR reviewer, Passed/ }));
    const side = screen.getByRole("region", { name: "Selected agent" });
    fireEvent.click(within(side).getByRole("button", { name: "Open in Trace" }));
    expect(onOpenTrace).toHaveBeenCalledWith("a2");
  });

  it("SwarmPage.open_trace_on_node: not on a plain tab", async () => {
    page({ runDir: null, onOpenTrace: vi.fn() });
    await flush();
    expect(screen.queryByRole("button", { name: "Open in Trace" })).toBeNull();
  });
});

type ReplayFixture = {
  startMs: number;
  activity: string;
  subagents: (Omit<SubagentInfo, "startedMs" | "finishedMs"> & { startedAt: number; finishedAt: number })[];
  events: (Omit<HookEvent, "atMs"> & { at: number })[];
  nodesAt: Record<string, string[]>;
};

describe("SwarmPage replay (dcv2-008)", () => {
  let fx: ReplayFixture;
  const finished = { ...RUN, stage: "done" } as RunView;

  beforeEach(async () => {
    fx = (await import("../../fixtures/swarm/replay.json")).default as unknown as ReplayFixture;
    vi.useFakeTimers({ now: fx.startMs + 60_000, toFake: ["Date"] });
    handlers.clear();
    const subagents = fx.subagents.map(({ startedAt, finishedAt, ...a }) => ({ ...a, startedMs: fx.startMs + startedAt, finishedMs: fx.startMs + finishedAt }));
    const observed = seen(subagents);
    observeTab.mockReset().mockResolvedValue({ ...observed, hook: { ...observed.hook!, activity: fx.activity as "waiting" } });
    const events = fx.events.map(({ at, ...e }) => ({ ...e, atMs: fx.startMs + at }));
    swarmTab.mockReset().mockResolvedValue({ events, lastSeq: events.length, gap: false });
    hubTab.mockReset().mockResolvedValue({ hub: null });
    readRun.mockReset().mockResolvedValue(finished);
    flightContent.mockReset().mockResolvedValue({ text: "done", redactions: 0, policy: "full" });
    flightSession.mockReset().mockResolvedValue(session("full"));
  });
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  const open = async (runDir: string | null = "/runs/r-1") => {
    render(<SwarmPage tabId="tab-1" label="Run" runDir={runDir} configDir="/u/.claude" onClose={() => {}} />);
    await flush();
    await flush();
  };
  const nodeNames = () =>
    within(screen.getByRole("group", { name: "Agent graph" }))
      .getAllByRole("button")
      .map((b) => b.getAttribute("aria-label")!)
      .sort();

  it("SwarmPage.replay_rebuilds_graph_at_cursor", async () => {
    await open();
    fireEvent.click(screen.getByRole("button", { name: "Replay" }));
    const slider = screen.getByRole("slider", { name: "Replay position" });
    for (const [at, names] of Object.entries(fx.nodesAt)) {
      fireEvent.change(slider, { target: { value: at } });
      expect(nodeNames(), `event ${at}`).toEqual([...names].sort());
      const log = screen.getByRole("list", { name: "Event log" });
      expect(within(log).getAllByRole("listitem")).toHaveLength(Number(at) + 1);
    }
  });

  it("SwarmPage.replay_rebuilds_graph_at_cursor: opens at the first event; Step moves on; Back to live restores", async () => {
    await open();
    const live = nodeNames();
    fireEvent.click(screen.getByRole("button", { name: "Replay" }));
    expect(nodeNames()).toEqual(fx.nodesAt["0"]);
    fireEvent.click(screen.getByRole("button", { name: "Step" }));
    fireEvent.click(screen.getByRole("button", { name: "Step" }));
    expect(nodeNames()).toEqual([...fx.nodesAt["2"]!].sort());
    const log = screen.getByRole("list", { name: "Event log" });
    expect(within(log).getAllByRole("listitem")[0]!.getAttribute("aria-current")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Back to live" }));
    expect(screen.queryByRole("slider", { name: "Replay position" })).toBeNull();
    expect(nodeNames()).toEqual(live);
  });

  it("replay_side_card_follows_cursor: the selected agent's card shows it at the cursor; the capture policy still holds", async () => {
    // The implementer's two model calls: 2 s and 4.5 s in (it runs from 1 s to 5 s).
    const call = (offset: number, atMs: number) => ({ ...llmCall("a1", offset), at: new Date(fx.startMs + atMs).toISOString() }) as FlightEvent;
    const calls = { ...session("full"), page: { events: [call(1, 2000), call(2, 4500)], nextCursor: null } };
    flightSession.mockReset().mockResolvedValue(calls);
    flightContent.mockReset().mockImplementation(async (_t, ref) => ({
      text: (ref as { offset: number }).offset === 1 ? "first message" : "second message",
      redactions: 0,
      policy: "full",
    }));
    await open();
    fireEvent.click(screen.getByRole("button", { name: "Replay" }));
    const slider = screen.getByRole("slider", { name: "Replay position" });
    const fact = (name: string) => within(screen.getByRole("region", { name: "Selected agent" })).getByText(name).nextElementSibling?.textContent;
    const side = () => screen.getByRole("region", { name: "Selected agent" }).textContent ?? "";

    // Event 3 (3 s in): the implementer is running, 2 s old, and its first message is its last so far.
    fireEvent.change(slider, { target: { value: "2" } });
    fireEvent.click(within(screen.getByRole("list", { name: "Agents" })).getByRole("button", { name: /^implementer/ }));
    await flush();
    await flush();
    expect(fact("Status")).toBe("running");
    expect(fact("Time")).toBe("2 s");
    // Its final tokens and cost are not its state at the cursor.
    expect(fact("Tokens")).toBe("—");
    expect(fact("Cost")).toBe("—");
    expect(side()).toContain("first message");
    expect(side()).not.toContain("second message");
    const reads = flightSession.mock.calls.length;

    // Event 4 (5 s in): it finished; its own status, time, tokens and its last message.
    fireEvent.change(slider, { target: { value: "3" } });
    await flush();
    await flush();
    expect(fact("Status")).toBe("completed");
    expect(fact("Time")).toBe("4 s");
    expect(fact("Tokens")).toBe("40k");
    expect(side()).toContain("second message");
    // The trace is read once per agent, not once per cursor step.
    expect(flightSession).toHaveBeenCalledTimes(reads);

    // Back to live: the last message overall.
    fireEvent.change(slider, { target: { value: "2" } });
    await flush();
    await flush();
    expect(side()).toContain("first message");
    fireEvent.click(screen.getByRole("button", { name: "Back to live" }));
    await flush();
    await flush();
    expect(side()).toContain("second message");
  });

  it("replay_side_card_follows_cursor: between two replay steps the card keeps its message until the new one lands (no Reading… flicker)", async () => {
    const call = (offset: number, atMs: number) => ({ ...llmCall("a1", offset), at: new Date(fx.startMs + atMs).toISOString() }) as FlightEvent;
    flightSession.mockReset().mockResolvedValue({ ...session("full"), page: { events: [call(1, 2000), call(2, 4500)], nextCursor: null } });
    let land: (v: { text: string; redactions: number; policy: string }) => void = () => {};
    flightContent.mockReset().mockImplementation(async (_t, ref) =>
      (ref as { offset: number }).offset === 1
        ? { text: "first message", redactions: 0, policy: "full" }
        : new Promise((resolve) => (land = resolve)),
    );
    await open();
    fireEvent.click(screen.getByRole("button", { name: "Replay" }));
    const slider = screen.getByRole("slider", { name: "Replay position" });
    const side = () => screen.getByRole("region", { name: "Selected agent" }).textContent ?? "";
    fireEvent.change(slider, { target: { value: "2" } });
    fireEvent.click(within(screen.getByRole("list", { name: "Agents" })).getByRole("button", { name: /^implementer/ }));
    await flush();
    await flush();
    expect(side()).toContain("first message");
    // The next step's read is still on its way: the card keeps the message it has.
    fireEvent.change(slider, { target: { value: "3" } });
    await flush();
    expect(side()).not.toContain("Reading…");
    expect(side()).toContain("first message");
    await act(async () => land({ text: "second message", redactions: 0, policy: "full" }));
    expect(side()).toContain("second message");
    expect(side()).not.toContain("Reading…");
  });

  it("replay_side_card_follows_cursor: a hidden capture policy hides the message at every cursor, and reads none", async () => {
    flightSession.mockReset().mockResolvedValue(session("metadata"));
    flightContent.mockReset().mockResolvedValue({ text: "should never show", redactions: 0, policy: "metadata" });
    await open();
    fireEvent.click(screen.getByRole("button", { name: "Replay" }));
    const slider = screen.getByRole("slider", { name: "Replay position" });
    for (const at of ["2", "3", "7"]) {
      fireEvent.change(slider, { target: { value: at } });
      await flush();
      await flush();
      const side = screen.getByRole("region", { name: "Selected agent" }).textContent ?? "";
      expect(side, at).toContain("Hidden by the capture policy (metadata)");
      expect(side, at).not.toContain("should never show");
    }
    expect(flightContent).not.toHaveBeenCalled();
  });

  it("a live (unfinished) run offers no replay", async () => {
    readRun.mockResolvedValue({ ...RUN, stage: "building" } as RunView);
    await open();
    expect(screen.queryByRole("button", { name: "Replay" })).toBeNull();
  });

  it("a plain tab offers no replay", async () => {
    await open(null);
    expect(screen.queryByRole("button", { name: "Replay" })).toBeNull();
  });
});
