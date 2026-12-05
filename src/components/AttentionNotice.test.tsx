// @vitest-environment jsdom
import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AttentionEvent } from "./AttentionNotice";

let handler: ((event: { payload: AttentionEvent }) => void) | null = null;
const emit = vi.fn(async (_name: string, _payload: unknown) => {});
vi.mock("@tauri-apps/api/event", () => ({
  emit: (name: string, payload: unknown) => emit(name, payload),
  listen: vi.fn(async (_name: string, fn: (event: { payload: AttentionEvent }) => void) => {
    handler = fn;
    return () => {
      handler = null;
    };
  }),
}));
const focusTab = vi.fn(async (_id: string) => null);
vi.mock("../bridge", () => ({ focusTab: (id: string) => focusTab(id) }));

const { AttentionNotices, MAX_NOTICES, NOTICE_MS } = await import("./AttentionNotice");

const event = (n: number, tabId: string | null = `t${n}`): AttentionEvent => ({
  kind: "needs-you",
  tabId,
  windowLabel: "main",
  runId: null,
  text: `dcv2: tab ${n} needs you`,
});

const send = async (e: AttentionEvent) => {
  await act(async () => handler!({ payload: e }));
};

describe("AttentionNotices", () => {
  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
  });
  afterEach(() => {
    vi.useRealTimers();
    focusTab.mockClear();
  });

  it("shows the event's words, Go to tab calls the bridge, Dismiss removes it", async () => {
    render(<AttentionNotices />);
    await act(async () => {});
    await send(event(1));
    expect(screen.getByText("dcv2: tab 1 needs you")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Go to tab" }));
    expect(focusTab).toHaveBeenCalledWith("t1");
    expect(screen.queryByText("dcv2: tab 1 needs you")).toBeNull();
    await send(event(2, null));
    expect(screen.queryByRole("button", { name: "Go to tab" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByText("dcv2: tab 2 needs you")).toBeNull();
  });

  it("keeps at most three and goes by itself after 15 s", async () => {
    render(<AttentionNotices />);
    await act(async () => {});
    for (const n of [1, 2, 3, 4]) await send(event(n));
    expect(MAX_NOTICES).toBe(3);
    expect(screen.queryByText("dcv2: tab 1 needs you")).toBeNull();
    expect(screen.getAllByRole("status")).toHaveLength(3);
    await act(async () => {
      vi.advanceTimersByTime(NOTICE_MS + 10);
    });
    expect(screen.queryAllByRole("status")).toHaveLength(0);
  });

  it("offers Results on an eval-finished notice, with the group's batch id", async () => {
    const onEvalResults = vi.fn();
    render(<AttentionNotices onEvalResults={onEvalResults} />);
    await act(async () => {});
    await send({
      kind: "eval-finished",
      tabId: null,
      windowLabel: null,
      runId: "b-20261105-100000-ab12",
      text: "dcv2: eval group finished (b-20261105-100000-ab12)",
    });
    fireEvent.click(screen.getByRole("button", { name: "Results" }));
    expect(onEvalResults).toHaveBeenCalledWith("b-20261105-100000-ab12");
    expect(screen.queryByText(/eval group finished/)).toBeNull();
    // No Results link on another kind of notice.
    await send(event(1));
    expect(screen.queryByRole("button", { name: "Results" })).toBeNull();
  });

  it("alert_opens_swarm_on_agent: a critical finding's notice opens the Swarm page on its event", async () => {
    emit.mockClear();
    render(<AttentionNotices />);
    await act(async () => {});
    await send({ kind: "critical-finding", tabId: "t9", windowLabel: "main", runId: null, text: "dcv2: implementer: the agent failed", seq: 12 });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Show in Swarm" }));
    });
    expect(focusTab).toHaveBeenCalledWith("t9");
    expect(emit).toHaveBeenCalledWith("swarm-focus", { tabId: "t9", seq: 12 });
    expect(screen.queryByText("dcv2: implementer: the agent failed")).toBeNull();
    // Other kinds have no such button.
    await send(event(2));
    expect(screen.queryByRole("button", { name: "Show in Swarm" })).toBeNull();
  });

  it("waiting_alert_separate_toggle_default_off: a wait's notice opens the Swarm page on its event", async () => {
    emit.mockClear();
    render(<AttentionNotices />);
    await act(async () => {});
    await send({ kind: "agent-waiting", tabId: "t9", windowLabel: "main", runId: null, text: "dcv2: implementer is waiting on you", seq: 4 });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Show in Swarm" }));
    });
    expect(emit).toHaveBeenCalledWith("swarm-focus", { tabId: "t9", seq: 4 });
  });

  it("failed_gate_alerts: a failed gate's notice (no Swarm event) opens the tab's Swarm page", async () => {
    emit.mockClear();
    render(<AttentionNotices />);
    await act(async () => {});
    await send({ kind: "critical-finding", tabId: "t9", windowLabel: "main", runId: null, text: "dcv2: reviewer (projects/app): the hub gate failed", seq: null });
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Show in Swarm" }));
    });
    expect(emit).toHaveBeenCalledWith("swarm-focus", { tabId: "t9", seq: null });
  });
});
