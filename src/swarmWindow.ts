// dcv2-013: a tab's Swarm page in a window of its own, beside the terminal.
//
// The backend opens (or focuses) the window, one per tab, labelled `swarm-<tab id>` and loaded as `?swarm=<tab id>`
// (src-tauri/src/swarm_window.rs). The window shows the same SwarmPage, on the same readers. "Pop in" sends
// `SWARM_POP_IN_EVENT` to the tab's window, which opens the page there, and closes the Swarm window. The window's
// size and position are kept here (one for every Swarm window) and handed to the backend the next time one opens.
import { invoke } from "@tauri-apps/api/core";
import { Window } from "@tauri-apps/api/window";

/** Sent to a tab's window by its Swarm window's "Pop in" (payload: the tab id). */
export const SWARM_POP_IN_EVENT = "swarm-pop-in";
/** Sent to a tab's window by its Swarm window's "Open in Trace" (dcv2-015): that window opens the run's Trace. */
export const SWARM_OPEN_TRACE_EVENT = "swarm-open-trace";
export type SwarmOpenTrace = { tabId: string; agentId: string };
/** Where the last Swarm window's size and position are kept. */
export const SWARM_BOUNDS_KEY = "dcv2.swarmWindow.bounds";

/**
 * A window's place (src-tauri/src/swarm_window.rs `Bounds`): its outer position in physical px and its scale factor
 * then, its inner size in logical px. dcv2-015: the backend turns the position into the platform's own desktop units
 * (points on macOS, physical px elsewhere); a position over its own monitor's scale could name two monitors. No
 * `scale`: kept before dcv2-015; the backend uses its size only.
 */
export type SwarmBounds = { x: number; y: number; width: number; height: number; scale?: number };

/** The Swarm window label of a tab (as the backend names it). */
export function swarmWindowLabel(tabId: string): string {
  return `swarm-${tabId}`;
}

/** The tab a page shows the Swarm of, when this page is a Swarm window (`?swarm=<tab id>`). */
export function swarmTabFromSearch(search: string): string | null {
  const tab = new URLSearchParams(search).get("swarm");
  return tab && /^[A-Za-z0-9_-]{1,58}$/.test(tab) ? tab : null;
}

/** The kept size and position, or null when none (or nonsense) is kept. */
export function loadSwarmBounds(): SwarmBounds | null {
  try {
    const raw = window.localStorage.getItem(SWARM_BOUNDS_KEY);
    if (!raw) return null;
    const value = JSON.parse(raw) as Partial<SwarmBounds>;
    const { x, y, width, height, scale } = value;
    if (![x, y, width, height].every((n) => typeof n === "number" && Number.isFinite(n))) return null;
    if ((width as number) <= 0 || (height as number) <= 0) return null;
    if (scale === undefined) return { x: x!, y: y!, width: width!, height: height! };
    if (typeof scale !== "number" || !Number.isFinite(scale) || scale <= 0) return null;
    return { x: x!, y: y!, width: width!, height: height!, scale };
  } catch {
    return null;
  }
}

export function saveSwarmBounds(bounds: SwarmBounds): void {
  try {
    window.localStorage.setItem(SWARM_BOUNDS_KEY, JSON.stringify(bounds));
  } catch {
    // Storage full or blocked: the next window opens at the default size.
  }
}

/** Open the tab's Swarm window at the kept size and position, or focus it when it is open. Resolves to its label. */
export function openSwarmWindow(tabId: string): Promise<string> {
  return invoke<string>("open_swarm_window", { tabId, bounds: loadSwarmBounds() });
}

/** Whether the tab's Swarm window is open. */
export async function swarmWindowOpen(tabId: string): Promise<boolean> {
  try {
    return (await Window.getByLabel(swarmWindowLabel(tabId))) !== null;
  } catch {
    return false;
  }
}
