import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { TabSummary } from "../bridge";
import { urgentActivity } from "../run/observe";
import { activityTitle, type TabProgress } from "../run/words";
import { DRAG_THRESHOLD_PX, dropIndex, markerX } from "../tabDrag";
import { hiddenTabs } from "../tabOverflow";
import { UI_SCALE_EVENT } from "../uiScale";
import { TabContextMenu } from "./TabContextMenu";
import type { ContextMenuItem } from "./TerminalContextMenu";

type Props = {
  tabs: TabSummary[];
  activeTabId: string | null;
  /** Tabs whose program has exited, shown dimmed. */
  exited: ReadonlySet<string>;
  onSelect: (tabId: string) => void;
  onClose: (tabId: string) => void;
  onRename: (tabId: string, label: string) => void;
  onNew: () => void;
  /** P3b: tab id → what its Claude does (`working`, `waiting`, `needs-you`). */
  activity?: Readonly<Record<string, string>>;
  /** Run tabs: tab id → the run's progress (underline, tooltip); other tabs have none. */
  progress?: Readonly<Record<string, TabProgress>>;
  /** Click on the dot of a plain Claude tab (no run): shows its usage. */
  onActivityClick?: (tabId: string) => void;
  /** A tab was dragged to this place among the window's tabs. */
  onMove?: (tabId: string, index: number) => void;
  /** Context menu: a new tab of the same kind in the same folder. */
  onDuplicate?: (tabId: string) => void;
  /** Context menu: show the tab's folder in the file manager. */
  onReveal?: (tabId: string) => void;
  /** Context menu: close these tabs (the owner asks first when a terminal runs). */
  onCloseMany?: (tabIds: string[]) => void;
  /** Context menu: split the tab (absent: the items are disabled). */
  onSplit?: (tabId: string, direction: "right" | "down") => void;
  /** Tab id → its running sub-agents (hook state `subagentsRunning`). */
  agents?: Readonly<Record<string, number>>;
  /** The "N agents" badge, shown while sub-agents run: opens the tab's Swarm page (absent: no badge). */
  onAgentsClick?: (tabId: string) => void;
};

type MenuHandlers = Pick<Props, "onMove" | "onDuplicate" | "onReveal" | "onCloseMany" | "onSplit"> & {
  onRename: () => void;
};

/**
 * The items of a tab's context menu. Move left / right are the keyboard
 * alternative to dragging and are disabled at the ends; Close others and
 * Close to the right are disabled when no tab would close.
 */
export function tabMenuItems(tabs: readonly TabSummary[], tabId: string, handlers: MenuHandlers): ContextMenuItem[] {
  const at = tabs.findIndex((tab) => tab.id === tabId);
  const others = tabs.filter((tab) => tab.id !== tabId).map((tab) => tab.id);
  const right = at < 0 ? [] : tabs.slice(at + 1).map((tab) => tab.id);
  return [
    { id: "rename", label: "Rename", onSelect: handlers.onRename },
    {
      id: "duplicate",
      label: "Duplicate in same folder",
      disabled: !handlers.onDuplicate,
      onSelect: () => handlers.onDuplicate?.(tabId),
    },
    { id: "reveal", label: "Reveal folder", disabled: !handlers.onReveal, onSelect: () => handlers.onReveal?.(tabId) },
    {
      id: "move-left",
      label: "Move left",
      divider: true,
      disabled: at <= 0 || !handlers.onMove,
      onSelect: () => handlers.onMove?.(tabId, at - 1),
    },
    {
      id: "move-right",
      label: "Move right",
      disabled: at < 0 || at >= tabs.length - 1 || !handlers.onMove,
      onSelect: () => handlers.onMove?.(tabId, at + 1),
    },
    {
      id: "split-right",
      label: "Split right",
      divider: true,
      disabled: !handlers.onSplit || Boolean(tabs[at]?.split),
      onSelect: () => handlers.onSplit?.(tabId, "right"),
    },
    {
      id: "split-down",
      label: "Split down",
      disabled: !handlers.onSplit || Boolean(tabs[at]?.split),
      onSelect: () => handlers.onSplit?.(tabId, "down"),
    },
    {
      id: "close-others",
      label: "Close others",
      divider: true,
      disabled: others.length === 0 || !handlers.onCloseMany,
      onSelect: () => handlers.onCloseMany?.(others),
    },
    {
      id: "close-right",
      label: "Close to the right",
      disabled: right.length === 0 || !handlers.onCloseMany,
      onSelect: () => handlers.onCloseMany?.(right),
    },
  ];
}

/** A drag in progress: the tab, how far the pointer moved, and where it would land. */
type Drag = { id: string; startX: number; dx: number; active: boolean; index: number; marker: number | null; cancelled: boolean };

/** The window's tabs: click to show, double-click to rename, × to close, + for a new one. */
export function TabBar({ tabs, activeTabId, exited, onSelect, onClose, onRename, onNew, activity, progress, onActivityClick, onMove, onDuplicate, onReveal, onCloseMany, onSplit, agents, onAgentsClick }: Props) {
  const [editing, setEditing] = useState<{ id: string; value: string } | null>(null);
  const [drag, setDrag] = useState<Drag | null>(null);
  const [menu, setMenu] = useState<{ tabId: string; x: number; y: number } | null>(null);
  const bar = useRef<HTMLDivElement>(null);
  const tabEls = useRef(new Map<string, HTMLDivElement>());
  // The click that ends a drag must not select the tab.
  const swallowClick = useRef(false);
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
  const onMoveRef = useRef(onMove);
  onMoveRef.current = onMove;

  // The tabs the row cannot show whole: the "+N" button and its menu use this one array.
  const [hidden, setHidden] = useState<string[]>([]);
  const [overflowMenu, setOverflowMenu] = useState<{ x: number; y: number } | null>(null);
  const overflowButton = useRef<HTMLButtonElement>(null);
  const measure = () => {
    const el = bar.current;
    if (!el) return;
    const view = el.getBoundingClientRect();
    // `.tab` max-width reads this: a tab is never wider than the row's view, so the active tab can always be shown whole.
    // A CSS percentage cannot do it: the row's width comes from its tabs, so a percentage of it is ignored.
    // Less the row's side padding: a tab as wide as the whole row would still stick out by it and stay in "+N".
    const style = window.getComputedStyle(el);
    const inner = view.width - (parseFloat(style.paddingLeft) || 0) - (parseFloat(style.paddingRight) || 0);
    if (inner > 0) el.style.setProperty("--tab-view", `${Math.floor(inner)}px`);
    const boxes = tabsRef.current.map((tab) => {
      const box = tabEls.current.get(tab.id)?.getBoundingClientRect();
      return { id: tab.id, left: box?.left ?? view.left, right: box?.right ?? view.left };
    });
    const next = hiddenTabs(boxes, view);
    setHidden((prev) => (prev.join("\n") === next.join("\n") ? prev : next));
  };
  const measureRef = useRef(measure);
  measureRef.current = measure;
  // Measure when the tab list changes (a tab added, closed, renamed, a stage word changed), when the row resizes
  // and when the UI scale changes; the row's scroll event measures too (onScroll below).
  useLayoutEffect(() => measureRef.current(), [tabs, progress]);
  useEffect(() => {
    const again = () => measureRef.current();
    window.addEventListener(UI_SCALE_EVENT, again);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(again);
    if (bar.current) observer?.observe(bar.current);
    return () => {
      window.removeEventListener(UI_SCALE_EVENT, again);
      observer?.disconnect();
    };
  }, []);
  // The one place that scrolls a tab: the active tab comes into view however it became active (click, Cmd+1..9,
  // Ctrl+Tab, the palette). The tab is never wider than the row (`--tab-view`, set in measure), so "nearest" always
  // shows it whole. It measures again right after: the scroll event comes a frame later and does not come at all when
  // the row did not move, and "+N" must not keep counting the tab just chosen from its menu.
  useEffect(() => {
    if (!activeTabId) return;
    tabEls.current.get(activeTabId)?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    measureRef.current();
  }, [activeTabId]);

  const beginDrag = (event: React.PointerEvent, id: string) => {
    if (event.button !== 0 || !onMove) return;
    let state: Drag = { id, startX: event.clientX, dx: 0, active: false, index: 0, marker: null, cancelled: false };
    const others = () => tabsRef.current.filter((tab) => tab.id !== id);
    const rects = () =>
      others().map((tab) => tabEls.current.get(tab.id)?.getBoundingClientRect() ?? { left: 0, right: 0 });
    const move = (e: PointerEvent) => {
      const dx = e.clientX - state.startX;
      if (!state.active && Math.abs(dx) < DRAG_THRESHOLD_PX) return;
      const boxes = rects();
      const index = dropIndex(
        boxes.map((box) => (box.left + box.right) / 2),
        e.clientX,
      );
      const edge = markerX(boxes, index);
      const barBox = bar.current?.getBoundingClientRect();
      state = {
        ...state,
        active: true,
        dx,
        index,
        marker: edge == null ? null : edge - (barBox?.left ?? 0) + (bar.current?.scrollLeft ?? 0),
      };
      if (!state.cancelled) setDrag(state);
    };
    const finish = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", finish);
      window.removeEventListener("keydown", key, true);
      if (state.active) {
        swallowClick.current = true;
        window.setTimeout(() => (swallowClick.current = false), 0);
      }
      setDrag(null);
      const from = tabsRef.current.findIndex((tab) => tab.id === id);
      if (state.active && !state.cancelled && state.index !== from) onMoveRef.current?.(id, state.index);
    };
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || !state.active) return;
      e.preventDefault();
      e.stopPropagation();
      state = { ...state, cancelled: true };
      setDrag(null);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", finish);
    window.addEventListener("keydown", key, true);
  };

  const commit = () => {
    if (!editing) return;
    const value = editing.value.trim();
    const tab = tabs.find((item) => item.id === editing.id);
    setEditing(null);
    if (value && tab && value !== tab.label) onRename(editing.id, value);
  };

  const closeOverflow = () => {
    setOverflowMenu(null);
    overflowButton.current?.focus();
  };
  const hiddenSet = new Set(hidden);

  return (
    <div className="tab-strip">
      <div className="tab-bar" role="tablist" aria-label="Tabs" ref={bar} onScroll={measure}>
        {tabs.map((tab) => {
          const active = tab.id === activeTabId;
          const dragging = drag?.active && drag.id === tab.id;
          const run = progress?.[tab.id];
          const classes = ["tab", active ? "tab-active" : "", run?.waiting ? "tab-waiting" : "", exited.has(tab.id) ? "tab-exited" : "", dragging ? "tab-dragging" : ""]
            .filter(Boolean)
            .join(" ");
          // A split tab's dot shows its most urgent pane.
          const shown = tab.split
            ? urgentActivity([activity?.[tab.id], activity?.[tab.split.id]])
            : activity?.[tab.id];
          const showDot = Boolean(shown) && shown !== "unknown";
          const clickableDot = Boolean(onActivityClick) && tab.kind === "claude" && !tab.role;
          const running = onAgentsClick ? (agents?.[tab.id] ?? 0) : 0;
          return (
            <div
              key={tab.id}
              className={classes}
              title={run ? `${tab.cwd}\n${run.title}` : tab.cwd}
              onContextMenu={(event) => {
                event.preventDefault();
                setMenu({ tabId: tab.id, x: event.clientX, y: event.clientY });
              }}
              style={dragging ? { transform: `translateX(${drag.dx}px)` } : undefined}
              ref={(el) => {
                if (el) tabEls.current.set(tab.id, el);
                else tabEls.current.delete(tab.id);
              }}
            >
              {editing?.id === tab.id ? (
                <input
                  className="tab-rename"
                  aria-label="Tab name"
                  autoFocus
                  value={editing.value}
                  onChange={(event) => setEditing({ id: tab.id, value: event.target.value })}
                  onBlur={commit}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") commit();
                    if (event.key === "Escape") setEditing(null);
                  }}
                />
              ) : (
                <button
                  type="button"
                  role="tab"
                  aria-selected={active}
                  aria-label={run ? `${tab.label}, ${run.word}${run.waiting ? ", waiting for you" : ""}` : undefined}
                  className={run ? "tab-label tab-label-run" : "tab-label"}
                  onPointerDown={(event) => {
                    // Middle-click closes the tab (on release); no autoscroll.
                    if (event.button === 1) event.preventDefault();
                    beginDrag(event, tab.id);
                  }}
                  onAuxClick={(event) => {
                    if (event.button !== 1) return;
                    event.preventDefault();
                    onClose(tab.id);
                  }}
                  onKeyDown={(event) => {
                    // The keyboard way to the context menu.
                    if (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey)) {
                      event.preventDefault();
                      const box = event.currentTarget.getBoundingClientRect();
                      setMenu({ tabId: tab.id, x: box.left, y: box.bottom });
                    }
                  }}
                  onClick={() => {
                    if (swallowClick.current) return;
                    onSelect(tab.id);
                  }}
                  onDoubleClick={() => setEditing({ id: tab.id, value: tab.label })}
                >
                  <span className={`tab-kind tab-kind-${tab.kind}`} aria-hidden>
                    {tab.kind === "claude" ? "✳" : "$"}
                  </span>
                  {run ? (
                    <span className="tab-text">
                      <span className="tab-name">{tab.label}</span>
                      <span className="tab-stage">{run.word}</span>
                    </span>
                  ) : (
                    tab.label
                  )}
                  {showDot && !clickableDot && (
                    <span
                      className={`tab-activity tab-activity-${shown!}`}
                      title={activityTitle(shown!)}
                      aria-label={`Claude ${shown!}`}
                    />
                  )}
                </button>
              )}
              {showDot && clickableDot && (
                <button
                  type="button"
                  className={`tab-activity tab-activity-button tab-activity-${shown!}`}
                  title={activityTitle(shown!)}
                  aria-label={`Claude ${shown!}: show usage`}
                  onClick={() => onActivityClick!(tab.id)}
                />
              )}
              {running > 0 && (
                <button
                  type="button"
                  className="pill tone-running tab-agents"
                  aria-label={`${running} ${running === 1 ? "agent" : "agents"} running in ${tab.label}: open Swarm`}
                  title="Open the Swarm page"
                  onClick={() => onAgentsClick!(tab.id)}
                >
                  {running} {running === 1 ? "agent" : "agents"}
                </button>
              )}
              {run && (
                <span
                  className={`tab-progress tone-${run.tone}`}
                  data-testid={`tab-progress-${tab.id}`}
                  style={{ width: `${Math.round(run.fraction * 100)}%` }}
                  aria-hidden
                />
              )}
              <button
                type="button"
                className="tab-close"
                aria-label={`Close ${tab.label}`}
                onClick={() => onClose(tab.id)}
              >
                ×
              </button>
            </div>
          );
        })}
        {menu && (
          <TabContextMenu
            x={menu.x}
            y={menu.y}
            onClose={() => setMenu(null)}
            items={tabMenuItems(tabs, menu.tabId, {
              onMove,
              onDuplicate,
              onReveal,
              onCloseMany,
              onSplit,
              onRename: () => {
                const target = tabs.find((item) => item.id === menu.tabId);
                if (target) setEditing({ id: target.id, value: target.label });
              },
            })}
          />
        )}
        {drag?.active && drag.marker != null && (
          <div className="tab-insert-marker" style={{ left: drag.marker }} data-testid="tab-insert-marker" aria-hidden />
        )}
        <button type="button" className="tab-new" aria-label="New tab" title="New tab" onClick={onNew}>
          +
        </button>
      </div>
      {hidden.length > 0 && (
        <button
          type="button"
          ref={overflowButton}
          className="tab-overflow"
          aria-haspopup="menu"
          aria-expanded={overflowMenu !== null}
          title={`${hidden.length} more ${hidden.length === 1 ? "tab" : "tabs"}`}
          onClick={(event) => {
            if (overflowMenu) {
              setOverflowMenu(null);
              return;
            }
            const box = event.currentTarget.getBoundingClientRect();
            setOverflowMenu({ x: box.left, y: box.bottom });
          }}
        >
          +{hidden.length}
        </button>
      )}
      {overflowMenu && hidden.length > 0 && (
        <TabContextMenu
          x={overflowMenu.x}
          y={overflowMenu.y}
          onClose={closeOverflow}
          items={tabs
            .filter((tab) => hiddenSet.has(tab.id))
            .map((tab) => ({
              id: tab.id,
              label: tab.label,
              shortcut: progress?.[tab.id]?.word,
              onSelect: () => onSelect(tab.id),
            }))}
        />
      )}
    </div>
  );
}
