// dcv2-013: a Swarm window, the tab's Swarm page alone (main.tsx mounts it for `?swarm=<tab id>`).
//
// It reads as its tab's window (`window_context` answers that window's id and account for a Swarm window) and shows
// the same SwarmPage, on the same readers. "Pop in" brings the tab's window to the front, asks it to open the page,
// and closes this one. Its
// size and position are kept for the next pop-out. Its tab, or its tab's window, closing closes it (the backend).
import { emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { useCallback, useEffect, useState } from "react";
import { focusTab, getAppState, getSettings, windowContext, type NotifySettings, type TabSummary, type WindowContext } from "../bridge";
import { keyAction } from "../pageActions";
import { TAB_STATE_EVENT, usePushRefresh } from "../run/events";
import { detectPlatform } from "../terminal/keys";
import { saveSwarmBounds, SWARM_OPEN_TRACE_EVENT, SWARM_POP_IN_EVENT, type SwarmOpenTrace } from "../swarmWindow";
import { reportError } from "../uiErrors";
import { SWARM_FOCUS_EVENT, type SwarmFocus } from "./AttentionNotice";
import { SwarmPage } from "./SwarmPage";

/** How long after the last move or resize the place is kept. */
const KEEP_AFTER_MS = 400;
/** How often the tab is read again when no tab event arrives. */
const TAB_POLL_MS = 5000;

function closeThisWindow(): void {
  try {
    getCurrentWebviewWindow()
      .destroy()
      .catch((err: unknown) => reportError("Swarm window", err, { notify: true }));
  } catch {
    window.close();
  }
}

export function SwarmWindow({ tabId }: { tabId: string }) {
  const [ctx, setCtx] = useState<WindowContext | null>(null);
  // Undefined while reading; null once the tab is gone.
  const [tab, setTab] = useState<TabSummary | null | undefined>(undefined);
  const [notify, setNotify] = useState<NotifySettings | null>(null);
  const [focusSeq, setFocusSeq] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);

  const readTab = useCallback(async () => {
    try {
      const context = await windowContext();
      setCtx(context);
      const snapshot = await getAppState(context.id);
      setTab(snapshot.tabs.find((t) => t.id === tabId) ?? null);
      setError(null);
    } catch (err) {
      setError(String(err));
    }
  }, [tabId]);
  usePushRefresh(TAB_STATE_EVENT, readTab, { fastMs: TAB_POLL_MS });

  useEffect(() => {
    getSettings().then(
      (settings) => setNotify(settings.notify ?? null),
      (err: unknown) => reportError("Settings", err, { once: true }),
    );
  }, []);

  // A critical alert (dcv2-009) for this tab: the page highlights its event and selects its agent.
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    try {
      listen<SwarmFocus>(SWARM_FOCUS_EVENT, (event) => {
        if (event.payload.tabId === tabId) setFocusSeq(event.payload.seq);
      }).then(
        (fn) => (disposed ? fn() : (unlisten = fn)),
        (err: unknown) => reportError("Swarm", err, { once: true }),
      );
    } catch {
      // Not inside Tauri.
    }
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [tabId]);

  // The window's place, kept a moment after it stops moving; and the menu's Close Tab closes the window.
  useEffect(() => {
    let disposed = false;
    let timer: number | undefined;
    const unlisten: (() => void)[] = [];
    try {
      const win = getCurrentWebviewWindow();
      const keep = () => {
        window.clearTimeout(timer);
        timer = window.setTimeout(() => {
          Promise.all([win.outerPosition(), win.innerSize(), win.scaleFactor()]).then(
            ([position, size, scale]) => {
              if (disposed || !(scale > 0)) return;
              // The position stays physical (dcv2-015: the backend places it per platform); the size is logical.
              saveSwarmBounds({
                x: position.x,
                y: position.y,
                width: size.width / scale,
                height: size.height / scale,
                scale,
              });
            },
            () => undefined,
          );
        }, KEEP_AFTER_MS);
      };
      const hold = (promise: Promise<() => void>) =>
        promise.then(
          (fn) => (disposed ? fn() : unlisten.push(fn)),
          (err: unknown) => reportError("Swarm window", err, { once: true }),
        );
      hold(win.onMoved(keep));
      hold(win.onResized(keep));
      hold(
        win.listen<string>("menu", (event) => {
          if (event.payload === "close-tab") closeThisWindow();
        }),
      );
    } catch {
      // Not inside Tauri.
    }
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      unlisten.forEach((fn) => fn());
    };
  }, []);

  // dcv2-015: where there is no native menu (Windows, Linux), the close-tab key (Ctrl+Shift+W) closes this window
  // only, as the menu's Close Tab does on macOS. Every other shortcut is the tab's window's.
  useEffect(() => {
    const platform = detectPlatform(navigator.platform);
    const onKey = (event: KeyboardEvent) => {
      if (keyAction(event, platform)?.kind !== "close-tab") return;
      event.preventDefault();
      closeThisWindow();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const popIn = () => {
    if (!ctx) return;
    // The tab's window comes to the front with the tab selected, then opens the page.
    focusTab(tabId)
      .then(() => emitTo(ctx.id, SWARM_POP_IN_EVENT, tabId))
      .then(closeThisWindow, (err: unknown) => reportError("Pop in", err, { notify: true }));
  };

  // dcv2-015: the Trace opens in the tab's window, as the menu's items do (windows.rs menu_window); this one stays.
  const openTrace = (agentId: string) => {
    if (!ctx) return;
    const ask: SwarmOpenTrace = { tabId, agentId };
    focusTab(tabId)
      .then(() => emitTo(ctx.id, SWARM_OPEN_TRACE_EVENT, ask))
      .catch((err: unknown) => reportError("Open in Trace", err, { notify: true }));
  };

  return (
    <main className="swarm-window">
      {tab && ctx ? (
        <SwarmPage
          tabId={tab.id}
          label={tab.label}
          runDir={tab.runDir ?? null}
          configDir={ctx.config.path}
          notify={notify}
          onNotifySaved={setNotify}
          focusSeq={focusSeq}
          onPopIn={popIn}
          onOpenTrace={tab.runDir ? openTrace : undefined}
          onClose={closeThisWindow}
        />
      ) : (
        <section className="page" role="status">
          {error ? (
            <p className="error">{error}</p>
          ) : tab === null ? (
            <p className="hint">This tab is closed.</p>
          ) : (
            <p className="hint">Reading the tab…</p>
          )}
        </section>
      )}
    </main>
  );
}
