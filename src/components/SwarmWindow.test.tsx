// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppStateSnapshot, TabSummary } from "../bridge";

const tab: TabSummary = {
  id: "tab_1",
  label: "Claude · app",
  customLabel: false,
  cwd: "/w/app",
  kind: "claude",
  folderStatus: "ok",
  hasSession: false,
};
const order: string[] = [];
let state: AppStateSnapshot = { windowId: "win-2", activeTabId: tab.id, tabs: [tab], closedTabs: [] };
const getAppState = vi.fn(async (_windowId: string) => state);
vi.mock("../bridge", async (original) => ({
  ...(await original<typeof import("../bridge")>()),
  // The Swarm window reads as its tab's window (src-tauri/src/swarm_window.rs `context_window`).
  windowContext: vi.fn(async () => ({
    id: "win-2",
    accountId: "work",
    accountName: "Work",
    title: "DCTerminalv2 — Work",
    config: { path: "/h/.claude-work", display: "~/.claude-work", source: "setting", exists: true },
    accountMissing: false,
  })),
  getAppState: (windowId: string) => getAppState(windowId),
  getSettings: vi.fn(async () => ({ notify: { master: true, events: {} } })),
  // Selects the tab and brings its window to the front (run::focus_tab).
  focusTab: vi.fn(async (tabId: string) => {
    order.push(`focusTab ${tabId}`);
    return null;
  }),
}));

// Global events (swarm-focus, tab-state) by name.
const globalEvents = new Map<string, (event: { payload: unknown }) => void>();
const emitTo = vi.fn(async (target: string, name: string, payload: unknown) => {
  order.push(`emitTo ${target} ${name} ${String(payload)}`);
});
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    globalEvents.set(name, handler);
    return () => globalEvents.delete(name);
  }),
  emitTo: (target: string, name: string, payload: unknown) => emitTo(target, name, payload),
}));

// The Swarm window itself (physical px at scale 2).
const windowHandlers = new Map<string, () => void>();
const destroy = vi.fn(async () => {
  order.push("destroy");
});
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({
    label: "swarm-tab_1",
    destroy: () => destroy(),
    listen: async (name: string, handler: () => void) => {
      windowHandlers.set(name, handler);
      return () => windowHandlers.delete(name);
    },
    onMoved: async (handler: () => void) => {
      windowHandlers.set("moved", handler);
      return () => windowHandlers.delete("moved");
    },
    onResized: async (handler: () => void) => {
      windowHandlers.set("resized", handler);
      return () => windowHandlers.delete("resized");
    },
    outerPosition: async () => ({ x: 1800, y: 80 }),
    innerSize: async () => ({ width: 1640, height: 2000 }),
    scaleFactor: async () => 2,
  }),
}));

const invoke = vi.fn(async (_cmd: string, _args?: unknown) => "swarm-tab_1");
vi.mock("@tauri-apps/api/core", async (original) => ({
  ...(await original<typeof import("@tauri-apps/api/core")>()),
  invoke: (cmd: string, args?: unknown) => invoke(cmd, args),
}));

// The page itself is SwarmPage's own tests; here it shows what the window hands it.
vi.mock("./SwarmPage", () => ({
  SwarmPage: (props: {
    tabId: string;
    label: string;
    runDir?: string | null;
    configDir?: string | null;
    focusSeq?: number | null;
    onPopIn?: () => void;
    onPopOut?: () => void;
    onOpenTrace?: (agentId: string) => void;
    onClose: () => void;
  }) => (
    <section role="region" aria-label="Swarm">
      <span data-testid="props">
        {props.tabId}|{props.label}|{props.configDir}|{String(props.focusSeq ?? "none")}|{props.onPopOut ? "out" : "no-out"}
      </span>
      <span data-testid="run-dir">{props.runDir ?? "none"}</span>
      {props.onPopIn && <button onClick={props.onPopIn}>Pop in</button>}
      {props.onOpenTrace && <button onClick={() => props.onOpenTrace!("a2")}>Open in Trace</button>}
      <button onClick={props.onClose}>Close</button>
    </section>
  ),
}));

const { SwarmWindow } = await import("./SwarmWindow");
const { openSwarmWindow, SWARM_BOUNDS_KEY } = await import("../swarmWindow");

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  window.localStorage.clear();
  order.length = 0;
  destroy.mockClear();
  emitTo.mockClear();
  invoke.mockClear();
  state = { windowId: "win-2", activeTabId: tab.id, tabs: [tab], closedTabs: [] };
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("SwarmWindow (dcv2-013)", () => {
  it("shows the tab's Swarm page with its window's config, and no Pop out", async () => {
    render(<SwarmWindow tabId="tab_1" />);
    expect((await screen.findByTestId("props")).textContent).toBe("tab_1|Claude · app|/h/.claude-work|none|no-out");
    expect(getAppState).toHaveBeenCalledWith("win-2");
  });

  it("a run tab's folder reaches the page, so a finished run replays in the window too (dcv2-008)", async () => {
    state = { ...state, tabs: [{ ...tab, runDir: "/runs/r-1" }] };
    render(<SwarmWindow tabId="tab_1" />);
    expect((await screen.findByTestId("run-dir")).textContent).toBe("/runs/r-1");
  });

  it("swarm_pop_in_returns_to_page: Pop in brings the tab's window to the front, opens the page there, then closes this window", async () => {
    render(<SwarmWindow tabId="tab_1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Pop in" }));
    await vi.waitFor(() => expect(destroy).toHaveBeenCalled());
    expect(order).toEqual(["focusTab tab_1", "emitTo win-2 swarm-pop-in tab_1", "destroy"]);
  });

  it("swarm_window_open_in_trace: Open in Trace brings the tab's window to the front and opens the agent's Trace there; this window stays", async () => {
    state = { ...state, tabs: [{ ...tab, runDir: "/runs/r-1" }] };
    render(<SwarmWindow tabId="tab_1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Open in Trace" }));
    await vi.waitFor(() => expect(emitTo).toHaveBeenCalled());
    expect(emitTo).toHaveBeenCalledWith("win-2", "swarm-open-trace", { tabId: "tab_1", agentId: "a2" });
    expect(order).toEqual(["focusTab tab_1", "emitTo win-2 swarm-open-trace [object Object]"]);
    expect(destroy).not.toHaveBeenCalled();
  });

  it("swarm_window_open_in_trace: a plain tab (no run) offers no Open in Trace, as in the page", async () => {
    render(<SwarmWindow tabId="tab_1" />);
    await screen.findByTestId("props");
    expect(screen.queryByRole("button", { name: "Open in Trace" })).toBeNull();
  });

  it("Close closes the window only", async () => {
    render(<SwarmWindow tabId="tab_1" />);
    fireEvent.click(await screen.findByRole("button", { name: "Close" }));
    await vi.waitFor(() => expect(destroy).toHaveBeenCalled());
    expect(emitTo).not.toHaveBeenCalled();
  });

  it("swarm_pop_out_alert_focuses_window: an alert for this tab highlights its event here; another tab's does not", async () => {
    render(<SwarmWindow tabId="tab_1" />);
    await screen.findByTestId("props");
    await act(async () => globalEvents.get("swarm-focus")?.({ payload: { tabId: "tab_9", seq: 3 } }));
    expect(screen.getByTestId("props").textContent).toContain("|none|");
    await act(async () => globalEvents.get("swarm-focus")?.({ payload: { tabId: "tab_1", seq: 7 } }));
    expect(screen.getByTestId("props").textContent).toContain("|7|");
  });

  it("swarm_pop_out_position_remembered: a move or resize is kept, and the next pop-out opens there", async () => {
    render(<SwarmWindow tabId="tab_1" />);
    await screen.findByTestId("props");
    await act(async () => {
      windowHandlers.get("moved")?.();
      windowHandlers.get("resized")?.();
      await vi.advanceTimersByTimeAsync(1000);
    });
    // dcv2-015: the position in physical px with the window's scale (the backend places it per platform), the
    // size in logical px.
    const kept = { x: 1800, y: 80, width: 820, height: 1000, scale: 2 };
    expect(JSON.parse(window.localStorage.getItem(SWARM_BOUNDS_KEY)!)).toEqual(kept);
    await openSwarmWindow("tab_1");
    expect(invoke).toHaveBeenCalledWith("open_swarm_window", { tabId: "tab_1", bounds: kept });
  });

  it("swarm_window_placement_mixed_dpi: a place kept before dcv2-015 (no scale) goes as it was, and the backend keeps only its size", async () => {
    window.localStorage.setItem(SWARM_BOUNDS_KEY, JSON.stringify({ x: 900, y: 40, width: 820, height: 1000 }));
    await openSwarmWindow("tab_1");
    expect(invoke).toHaveBeenLastCalledWith("open_swarm_window", { tabId: "tab_1", bounds: { x: 900, y: 40, width: 820, height: 1000 } });
    // A scale that is not a positive number is nonsense.
    window.localStorage.setItem(SWARM_BOUNDS_KEY, JSON.stringify({ x: 900, y: 40, width: 820, height: 1000, scale: 0 }));
    await openSwarmWindow("tab_1");
    expect(invoke).toHaveBeenLastCalledWith("open_swarm_window", { tabId: "tab_1", bounds: null });
  });

  it("nothing kept, or nonsense kept: the backend picks the default place", async () => {
    await openSwarmWindow("tab_1");
    expect(invoke).toHaveBeenLastCalledWith("open_swarm_window", { tabId: "tab_1", bounds: null });
    window.localStorage.setItem(SWARM_BOUNDS_KEY, JSON.stringify({ x: 1, y: "2", width: 3, height: 4 }));
    await openSwarmWindow("tab_1");
    expect(invoke).toHaveBeenLastCalledWith("open_swarm_window", { tabId: "tab_1", bounds: null });
    window.localStorage.setItem(SWARM_BOUNDS_KEY, "{not json");
    await openSwarmWindow("tab_1");
    expect(invoke).toHaveBeenLastCalledWith("open_swarm_window", { tabId: "tab_1", bounds: null });
  });

  it("its tab closed: says so instead of the page", async () => {
    state = { ...state, tabs: [] };
    render(<SwarmWindow tabId="tab_1" />);
    expect(await screen.findByText("This tab is closed.")).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Swarm" })).toBeNull();
  });

  it("swarm_window_ctrl_shift_w_closes_it: Ctrl+Shift+W (Windows, Linux: no native menu) closes this window only", async () => {
    const platform = vi.spyOn(navigator, "platform", "get");
    try {
      for (const name of ["Win32", "Linux x86_64"]) {
        platform.mockReturnValue(name);
        destroy.mockClear();
        render(<SwarmWindow tabId="tab_1" />);
        await screen.findByTestId("props");
        // Another shortcut (a new tab) does nothing here.
        fireEvent.keyDown(window, { key: "T", ctrlKey: true, shiftKey: true });
        expect(destroy, name).not.toHaveBeenCalled();
        const event = new KeyboardEvent("keydown", { key: "W", ctrlKey: true, shiftKey: true, cancelable: true });
        await act(async () => void window.dispatchEvent(event));
        expect(destroy, name).toHaveBeenCalledTimes(1);
        expect(event.defaultPrevented, name).toBe(true);
        cleanup();
      }
      // macOS: Cmd+W is the menu's (the test above); the page leaves the key alone.
      platform.mockReturnValue("MacIntel");
      destroy.mockClear();
      render(<SwarmWindow tabId="tab_1" />);
      await screen.findByTestId("props");
      fireEvent.keyDown(window, { key: "w", metaKey: true });
      expect(destroy).not.toHaveBeenCalled();
      expect(emitTo).not.toHaveBeenCalled();
      expect(invoke).not.toHaveBeenCalled();
    } finally {
      platform.mockRestore();
    }
  });

  it("the menu's Close Tab (Cmd+W, kept by a Swarm window: windows.rs SWARM_OWN_ITEMS) closes this window only", async () => {
    render(<SwarmWindow tabId="tab_1" />);
    await screen.findByTestId("props");
    const menu = windowHandlers.get("menu") as unknown as (e: { payload: string }) => void;
    await act(async () => menu({ payload: "new-tab" }));
    expect(destroy).not.toHaveBeenCalled();
    await act(async () => menu({ payload: "close-tab" }));
    expect(destroy).toHaveBeenCalledTimes(1);
    expect(emitTo).not.toHaveBeenCalled();
  });
});
