import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { setNotifySettings, type NotifySettings } from "../bridge";
import { flightContent, flightSession } from "../flight/api";
import { KIND, ORCHESTRATION, type AgentNode, type CapturePolicy, type FlightEvent, type TraceTarget } from "../flight/types";
import { TAB_STATE_EVENT, usePushRefresh } from "../run/events";
import { readRun, type PrView } from "../run/api";
import { agentModel, agentPrs } from "../run/eagle";
import { hubGraph, runGraph, tabGraph } from "../run/graph";
import { hubTab, type HubView as HubData } from "../run/hub";
import { replayAt, replayTimeline } from "../run/replay";
import { costText, observeTab, swarmTab, tokensText, type HookEvent, type Severity, type TabObservation } from "../run/observe";
import {
  agentRunning,
  elapsedText,
  lastMessageEvent,
  lastMessageMode,
  mergeFeed,
  roleOf,
  severityTone,
  SEVERITIES,
  SEVERITY_LABEL,
  swarmKpis,
} from "../run/swarm";
import { ESTIMATE_NOTE, notifyKindOn, runFinished } from "../run/words";
import { reportError } from "../uiErrors";
import { HubView } from "./HubView";
import { Pill } from "./Pill";
import { ReplayControls } from "./ReplayControls";
import { SwarmGraph, useReducedMotion } from "./SwarmGraph";

/** Pages of the agent's trace read at most to find its last message (1000 events each). */
const MAX_PAGES = 5;

type Props = {
  tabId: string;
  label: string;
  /** A run tab's folder: its trace is the run's. Null for a plain Claude tab. */
  runDir?: string | null;
  /** The window's Claude config folder: a plain tab's trace is its session there. */
  configDir?: string | null;
  /** The saved notification switches (dcv2-009's alert toggle); null until read. */
  notify?: NotifySettings | null;
  onNotifySaved?: (notify: NotifySettings) => void;
  /** An alert was followed: highlight this event (its seq) and select its agent. */
  focusSeq?: number | null;
  /** A run tab: open the Session Inspector (Trace) on this agent id. */
  onOpenTrace?: (agentId: string) => void;
  /** dcv2-013: open this page in a window of its own (shown in the main window). */
  onPopOut?: () => void;
  /** dcv2-013: close this Swarm window and open the page in the tab's window (shown in a Swarm window). */
  onPopIn?: () => void;
  onClose: () => void;
};

/** The run's own events kept for the handoff edges (the newest). */
const KEPT_ORCHESTRATION = 500;

/** The least time between two reads of a run's folder and its orchestration lane. */
const RUN_READ_MS = 5000;

/**
 * A run tab's work orders and orchestration lane, from the existing readers (`read_run`, the run trace). `finished`:
 * the run is over (done, failed, or a finished eval run), so the page offers its replay (dcv2-008).
 */
type RunData = { prs: PrView[]; tree: AgentNode[]; orchestration: FlightEvent[]; policy: CapturePolicy | null; finished: boolean };

/** The run's orchestration lane (newest last) and its agent tree, through the run trace. */
async function readOrchestration(runDir: string): Promise<Omit<RunData, "prs" | "finished">> {
  let cursor: string | undefined;
  let tree: AgentNode[] = [];
  let policy: CapturePolicy | null = null;
  const events: FlightEvent[] = [];
  for (let i = 0; i < MAX_PAGES; i++) {
    const view = await flightSession({ runDir, agent: ORCHESTRATION, pageSize: 1000, ...(cursor ? { cursor } : {}) });
    if (i === 0) {
      tree = view.agents;
      policy = view.policy;
    }
    events.push(...view.page.events.filter((e) => e.agent.id === ORCHESTRATION));
    if (!view.page.nextCursor) break;
    cursor = view.page.nextCursor;
  }
  return { tree, policy, orchestration: events.slice(-KEPT_ORCHESTRATION) };
}

/** The opt-in attention kind of critical Swarm events (attention.rs `Kind::CriticalFinding`). */
const ALERT_KIND = "critical-finding";
/** dcv2-012: the opt-in kind of an agent waiting on the person's permission (attention.rs `Kind::AgentWaiting`). */
const WAITING_KIND = "agent-waiting";

type LastMessage =
  | { state: "none" }
  | { state: "reading" }
  | { state: "hidden"; policy: CapturePolicy }
  | { state: "shown"; text: string; redactions: number; redacted: boolean }
  | { state: "empty" }
  | { state: "error"; message: string };

const clock = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });

/**
 * The Swarm page (Swarm S3): one Claude tab's sub-agents and hook events, live. A page over the workspace like the
 * run dashboard; it works for a plain Claude tab as well as a run tab. Tiles, the agent graph (dcv2-006; a hub tab's
 * graph puts its folder agents, role runs and trail round the main session), the agent cards as the list view, the
 * event log with severity filters, and a side card for the selected agent whose last message follows the capture policy.
 */
export function SwarmPage({
  tabId,
  label,
  runDir,
  configDir,
  notify = null,
  onNotifySaved,
  focusSeq = null,
  onOpenTrace,
  onPopOut,
  onPopIn,
  onClose,
}: Props) {
  const [seen, setSeen] = useState<TabObservation | null>(null);
  const [events, setEvents] = useState<HookEvent[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [filter, setFilter] = useState<Severity | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [last, setLast] = useState<LastMessage>({ state: "none" });
  // The capture policy of the selected agent's trace; null until read (the task stays hidden meanwhile).
  const [policy, setPolicy] = useState<CapturePolicy | null>(null);
  const lastSeq = useRef<number | undefined>(undefined);
  // The tab's ADE hub (dcv2-010). `isHub`: undefined until asked; false when the tab's folder is not a hub root (or
  // the first read failed): never asked again; true: read again on each refresh.
  const [hub, setHub] = useState<HubData | null>(null);
  const isHub = useRef<boolean | undefined>(undefined);
  // One hub read at a time: a read that hangs never piles up more.
  const hubBusy = useRef(false);
  // A run tab's work orders and orchestration lane (dcv2-007); one read at a time, at most every RUN_READ_MS.
  const [run, setRun] = useState<RunData | null>(null);
  const runBusy = useRef(false);
  const runReadAt = useRef(-Infinity);
  // Each refresh takes a number; only the newest one started may apply its answer, and none after unmount.
  const refreshes = useRef(0);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);

  // The page takes the keyboard from a terminal underneath (Escape must not reach it).
  const pageRef = useRef<HTMLElement>(null);
  useEffect(() => pageRef.current?.focus(), []);

  const refresh = useCallback(async () => {
    const call = ++refreshes.current;
    const current = () => live.current && call === refreshes.current;
    try {
      const since = lastSeq.current;
      // The hub read runs on its own: a slow or failing one never holds back the swarm updates, and a failure keeps
      // what the hub view had.
      if (isHub.current !== false && !hubBusy.current) {
        hubBusy.current = true;
        hubTab(tabId)
          .finally(() => {
            hubBusy.current = false;
          })
          .then(
          (answer) => {
            if (!live.current) return;
            isHub.current = answer.hub !== null;
            setHub(answer.hub);
          },
          () => {
            if (live.current && isHub.current === undefined) isHub.current = false;
          },
        );
      }
      // A run tab's folder and lane, on their own as well: a failed read keeps what the page had.
      if (runDir && !runBusy.current && Date.now() - runReadAt.current >= RUN_READ_MS) {
        runBusy.current = true;
        runReadAt.current = Date.now();
        Promise.all([readRun(runDir), readOrchestration(runDir)])
          .then(
            ([view, lane]) => live.current && setRun({ prs: view.prs, finished: runFinished(view), ...lane }),
            (err: unknown) => reportError("Swarm run", err, { once: `swarm-run-${runDir}` }),
          )
          .finally(() => {
            runBusy.current = false;
          });
      }
      const [observed, delta] = await Promise.all([observeTab(tabId), swarmTab(tabId, since)]);
      if (!current()) return;
      // A gap (events dropped in between, or a stale cursor): read the whole feed again.
      const gap = delta.gap && since !== undefined;
      const feed = gap ? await swarmTab(tabId) : delta;
      if (!current()) return;
      lastSeq.current = feed.lastSeq;
      setSeen(observed);
      setEvents((kept) => mergeFeed(kept, feed, since === undefined || gap));
      setError(null);
    } catch (err) {
      if (!current()) return;
      setError(String(err));
      reportError("Swarm", err, { once: `swarm-${tabId}` });
    }
  }, [tabId, runDir]);
  usePushRefresh(TAB_STATE_EVENT, refresh, { fastMs: 3000 });

  // Replay (dcv2-008): a finished run tab's page at one of its events; null shows the page live. Only from the data
  // the page already read: the swarm events, the sub-agents and the run's orchestration lane.
  const [replay, setReplay] = useState<number | null>(null);
  const reduced = useReducedMotion();
  const canReplay = Boolean(runDir) && run?.finished === true && events.length > 0;
  const replaying = canReplay && replay !== null;
  const timeline = useMemo(() => replayTimeline(events), [events]);
  const frame = useMemo(
    () =>
      replaying
        ? replayAt(timeline, replay, { subagents: seen?.subagents ?? [], orchestration: run?.orchestration ?? [], activity: seen?.hook?.activity ?? null })
        : null,
    [replaying, timeline, replay, seen, run],
  );

  const agents = frame ? frame.subagents : (seen?.subagents ?? []);
  const agentKey = (a: (typeof agents)[number]) => a.agentId ?? a.toolUseId;
  const chosen = agents.find((a) => agentKey(a) === selected) ?? agents[0] ?? null;
  const sessionId = seen?.hook?.sessionId ?? null;
  const target: TraceTarget | null = runDir
    ? { runDir }
    : configDir && sessionId
      ? { configDir, sessionId }
      : null;
  const targetKey = target ? JSON.stringify(target) : "";
  const chosenId = chosen?.agentId ?? null;

  // The side card's last message: read from the agent's trace, only when the capture policy lets it be shown. The
  // trace is read once per agent (its model calls kept); the message is the last call at the replay cursor (dcv2-015),
  // or the last one live.
  const [calls, setCalls] = useState<FlightEvent[] | null>(null);
  useEffect(() => {
    setCalls(null);
    if (!chosenId || !target) {
      setLast({ state: "none" });
      setPolicy(null);
      return;
    }
    let live = true;
    setLast({ state: "reading" });
    setPolicy(null);
    (async () => {
      let cursor: string | undefined;
      const found: FlightEvent[] = [];
      for (let i = 0; i < MAX_PAGES; i++) {
        const view = await flightSession({ ...target, agent: chosenId, pageSize: 1000, ...(cursor ? { cursor } : {}) });
        if (live) setPolicy(view.policy);
        if (lastMessageMode(view.policy) === "hidden") return { state: "hidden", policy: view.policy } as const;
        found.push(...view.page.events.filter((e) => e.kind === KIND.LLM_CALL && e.agent.id === chosenId));
        if (!view.page.nextCursor) return { state: "read", calls: found } as const;
        cursor = view.page.nextCursor;
      }
      return { state: "error", message: "The trace is too long to find the last message" } as const;
    })().then(
      (next) => {
        if (!live) return;
        if (next.state === "read") setCalls(next.calls);
        else setLast(next);
      },
      (err: unknown) => live && setLast({ state: "error", message: String(err) }),
    );
    return () => {
      live = false;
    };
    // `target` is rebuilt each render; its key says when it changed.
  }, [chosenId, targetKey]);

  const cursorAtMs = frame ? frame.atMs : null;
  useEffect(() => {
    if (!calls || !chosenId || !target) return;
    const found = lastMessageEvent(calls, chosenId, cursorAtMs);
    if (!found) {
      setLast({ state: "empty" });
      return;
    }
    // No "reading" here: the card keeps what it shows until this read lands, so replay steps do not flicker (the
    // agent's own first read already shows "Reading…"; a stale read is dropped by `live`).
    let live = true;
    flightContent(target, found.content.ref).then(
      (out) =>
        live &&
        setLast(
          lastMessageMode(out.policy) === "hidden"
            ? { state: "hidden", policy: out.policy }
            : { state: "shown", text: out.text, redactions: out.redactions, redacted: out.policy !== "full" },
        ),
      (err: unknown) => live && setLast({ state: "error", message: String(err) }),
    );
    return () => {
      live = false;
    };
    // `target` is rebuilt each render; its key says when it changed.
  }, [calls, chosenId, targetKey, cursorAtMs]);

  // dcv2-015: during replay an agent still running at the cursor shows no tokens or cost (only its final ones are
  // known); its time already runs to the cursor (`now`).
  const atCursor = frame !== null && chosen !== null && chosen.finishedMs == null;

  const activity = frame ? frame.activity : (seen?.hook?.activity ?? null);
  const prOfAgent = useMemo(() => agentPrs(run?.tree ?? []), [run]);
  const graphInput = useMemo(
    () =>
      hub
        ? hubGraph(hub, agents, label, activity)
        : runDir
          ? runGraph(label, activity, agents, prOfAgent, frame ? frame.orchestration : (run?.orchestration ?? []))
          : tabGraph(label, activity, agents),
    [hub, agents, label, activity, runDir, prOfAgent, run, frame],
  );
  // A run's order titles are the plan's words: shown only when the capture policy lets text be read.
  const titlesShown = run?.policy != null && lastMessageMode(run.policy) !== "hidden";
  const chosenModel = chosen ? (runDir ? agentModel(chosen) : chosen.model ? { model: chosen.model, source: "transcript" as const } : null) : null;

  // The graph's "+N more" node: the list (the hub's lanes on a hub tab, else the agent cards) has every agent.
  const showList = () => {
    const list = pageRef.current?.querySelector<HTMLElement>(hub ? ".swarm-hub" : ".swarm-cards");
    list?.scrollIntoView?.({ block: "start" });
    if (!list) return;
    // The first agent card; on a hub, the hub's section itself (its lanes hold no buttons).
    const target = hub ? list : (list.querySelector<HTMLElement>("button") ?? list);
    if (!target.hasAttribute("tabindex") && target.tagName !== "BUTTON") target.setAttribute("tabindex", "-1");
    target.focus();
  };

  // An alert was followed: show every severity, select the event's agent and bring its row into view, once per seq.
  const focused = useRef<number | null>(null);
  useEffect(() => {
    if (focusSeq === null || focused.current === focusSeq) return;
    const hit = events.find((e) => e.seq === focusSeq);
    if (!hit) return;
    focused.current = focusSeq;
    setFilter(null);
    if (hit.agentId) setSelected(hit.agentId);
    requestAnimationFrame(() => pageRef.current?.querySelector(`[data-seq="${focusSeq}"]`)?.scrollIntoView?.({ block: "center" }));
  }, [focusSeq, events]);

  const alertsOn = notify !== null && notifyKindOn(notify, ALERT_KIND);
  const waitingOn = notify !== null && notifyKindOn(notify, WAITING_KIND);
  const setAlerts = async (on: boolean, kind: string = ALERT_KIND) => {
    if (!notify) return;
    try {
      onNotifySaved?.(await setNotifySettings({ ...notify, events: { ...notify.events, [kind]: on } }));
    } catch (err) {
      reportError("Alerts", err, { notify: true });
    }
  };

  // The log, tiles and clocks at the replay's event; the page as it is when live.
  const logEvents = frame ? frame.events : events;
  const kpis = swarmKpis(seen && frame ? { ...seen, subagents: [...frame.subagents] } : seen, logEvents);
  const now = frame?.atMs ?? Date.now();
  const shown = filter ? logEvents.filter((e) => e.severity === filter) : logEvents;
  const markedSeq = frame ? (frame.events[frame.events.length - 1]?.seq ?? null) : focusSeq;

  return (
    <section className="page swarm-page" role="region" aria-label="Swarm" tabIndex={-1} ref={pageRef}>
      <header className="page-header">
        <h2>Swarm · {label}</h2>
        <span className="swarm-header-actions">
          {canReplay && !replaying && (
            <button type="button" className="secondary-button" onClick={() => setReplay(0)} title="Replay this finished run from its first event">
              Replay
            </button>
          )}
          {onPopOut && (
            <button type="button" className="secondary-button" onClick={onPopOut} title="Open this page in its own window">
              Pop out
            </button>
          )}
          {onPopIn && (
            <button type="button" className="secondary-button" onClick={onPopIn} title="Close this window and show the page in the tab's window">
              Pop in
            </button>
          )}
          <button type="button" className="secondary-button" onClick={onClose}>
            Close
          </button>
        </span>
      </header>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {seen === null && !error && <p className="hint">Reading the tab…</p>}

      <div className="swarm-alerts">
        <label className="check-label">
          <input
            type="checkbox"
            checked={alertsOn}
            disabled={notify === null || !notify.master}
            onChange={(event) => void setAlerts(event.target.checked)}
          />{" "}
          Turn on alerts for critical findings
        </label>
        <label className="check-label">
          <input
            type="checkbox"
            checked={waitingOn}
            disabled={notify === null || !notify.master}
            onChange={(event) => void setAlerts(event.target.checked, WAITING_KIND)}
          />{" "}
          Alert when an agent is waiting on me
        </label>
        <span className="hint">
          {notify && !notify.master
            ? "Notifications are off in Settings."
            : "Critical: a failed agent, an agent's 3rd failed tool in a row, or a failed hub gate (one failed tool shows in the log only). Waiting: an agent asks your permission, once per wait. The agent and what happened, never its task or messages."}
        </span>
      </div>

      <ul className="swarm-tiles" aria-label="Swarm figures">
        <li className="swarm-tile">
          <span className="swarm-tile-label">Agents</span>
          <span className="swarm-tile-value num">
            {kpis.running} running · {kpis.done} done
          </span>
        </li>
        <li className="swarm-tile">
          <span className="swarm-tile-label">Tokens</span>
          <span className="swarm-tile-value num">{tokensText(kpis.tokens)}</span>
        </li>
        <li className="swarm-tile" title={ESTIMATE_NOTE}>
          <span className="swarm-tile-label">Cost</span>
          <span className="swarm-tile-value num">
            {costText(kpis.costUsd)} <span className="hint">estimate</span>
          </span>
        </li>
        <li className="swarm-tile">
          <span className="swarm-tile-label">Events</span>
          <span className="swarm-tile-value num">{kpis.events}</span>
        </li>
        <li className="swarm-tile">
          <span className="swarm-tile-label">Warnings + critical</span>
          <span className={`swarm-tile-value num${kpis.alerts > 0 ? " tone-warn" : ""}`}>{kpis.alerts}</span>
        </li>
        <li className="swarm-tile" title="Memory-updater agents this session">
          <span className="swarm-tile-label">Memory updates</span>
          <span className="swarm-tile-value num">{kpis.memoryUpdates}</span>
        </li>
      </ul>

      <div className="swarm-body">
        <div className="swarm-main">
          {replaying && frame && (
            <ReplayControls
              key={tabId}
              count={timeline.length}
              cursor={frame.cursor}
              atMs={frame.atMs}
              reduced={reduced}
              onCursor={setReplay}
              onExit={() => setReplay(null)}
            />
          )}
          <SwarmGraph input={graphInput} events={logEvents} selected={chosen ? agentKey(chosen) : null} onSelect={setSelected} onMore={showList} />
          {runDir && run && (
            <>
              <h3>Work orders</h3>
              {run.prs.length === 0 ? (
                <p className="hint">No work order yet: the plan is not approved.</p>
              ) : (
                <table className="eval-table swarm-orders" aria-label="Work orders">
                  <thead>
                    <tr>
                      <th scope="col">PR</th>
                      <th scope="col">Title</th>
                      <th scope="col">State</th>
                      <th scope="col">Depends on</th>
                    </tr>
                  </thead>
                  <tbody>
                    {run.prs.map((order) => (
                      <tr key={order.id}>
                        <th scope="row" className="num">
                          {order.id}
                        </th>
                        <td>{titlesShown ? (order.title ?? "—") : run.policy === null ? "—" : "Hidden by the capture policy"}</td>
                        <td>{order.state ?? "—"}</td>
                        <td className="num">{order.dependsOn && order.dependsOn.length > 0 ? order.dependsOn.join(", ") : "—"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </>
          )}
          <h3>Agents</h3>
          {seen !== null && agents.length === 0 && <p className="hint">No sub-agent has started in this tab.</p>}
          <ul className="run-cards swarm-cards" aria-label="Agents">
            {agents.map((agent) => {
              const key = agentKey(agent);
              const running = agentRunning(agent);
              return (
                <li key={key}>
                  <button
                    type="button"
                    className="run-card swarm-card"
                    aria-pressed={chosen !== null && agentKey(chosen) === key}
                    aria-label={`${roleOf(agent.agentType)}, ${agent.status}`}
                    onClick={() => setSelected(key)}
                  >
                    <span className="swarm-card-head">
                      <strong title={agent.agentType}>{roleOf(agent.agentType)}</strong>
                      <Pill tone={running ? "running" : agent.status === "completed" ? "success" : agent.status === "failed" ? "danger" : "muted"}>
                        {agent.status}
                      </Pill>
                    </span>
                    <span className="hint">{agent.model ?? "model unknown"}</span>
                    <span className="num">
                      {tokensText(agent.totalTokens ?? 0)} tokens · {elapsedText(agent, now)}
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>

          <h3>Event log</h3>
          <div className="swarm-filters" role="group" aria-label="Severity filter">
            <button type="button" className="secondary-button swarm-chip" aria-pressed={filter === null} onClick={() => setFilter(null)}>
              All
            </button>
            {SEVERITIES.map((severity) => (
              <button
                key={severity}
                type="button"
                className={`secondary-button swarm-chip tone-${severityTone(severity)}`}
                aria-pressed={filter === severity}
                onClick={() => setFilter((current) => (current === severity ? null : severity))}
              >
                {SEVERITY_LABEL[severity]}
              </button>
            ))}
          </div>
          {shown.length === 0 && <p className="hint">{logEvents.length === 0 ? "No hook event yet." : "No event of this severity."}</p>}
          <ol className="swarm-log" aria-label="Event log">
            {[...shown].reverse().map((e) => (
              <li
                key={e.seq}
                data-seq={e.seq}
                className={`swarm-log-row${e.seq === markedSeq ? " swarm-log-row-focus" : ""}`}
                aria-current={e.seq === markedSeq ? "true" : undefined}
              >
                <time className="num hint" dateTime={new Date(e.atMs).toISOString()}>
                  {clock(e.atMs)}
                </time>
                <Pill tone={severityTone(e.severity)}>{SEVERITY_LABEL[e.severity]}</Pill>
                <span>{e.event}</span>
                <span className="hint">
                  {e.agentType ? roleOf(e.agentType) : "main"}
                  {e.toolName ? ` · ${e.toolName}` : ""}
                </span>
              </li>
            ))}
          </ol>
        </div>

        <aside className="run-card swarm-side" role="region" aria-label="Selected agent">
          {chosen === null ? (
            <p className="hint">Select an agent to see it here.</p>
          ) : (
            <>
              <h3 title={chosen.agentType}>{roleOf(chosen.agentType)}</h3>
              <dl className="swarm-facts">
                <dt>Status</dt>
                <dd>{chosen.status}</dd>
                <dt>Model</dt>
                <dd>{chosenModel ? `${chosenModel.model}${chosenModel.source === "role" ? " (role default)" : ""}` : "unknown"}</dd>
                <dt>Tokens</dt>
                <dd className="num">{atCursor ? "—" : tokensText(chosen.totalTokens ?? 0)}</dd>
                <dt>Cost</dt>
                <dd className="num" title={atCursor ? undefined : ESTIMATE_NOTE}>
                  {atCursor ? "—" : `${costText(chosen.costUsd ?? null)} estimate`}
                </dd>
                <dt>Time</dt>
                <dd className="num">{elapsedText(chosen, now)}</dd>
                <dt>Task</dt>
                <dd>
                  {policy === null
                    ? "—"
                    : lastMessageMode(policy) === "hidden"
                      ? "Hidden by the capture policy"
                      : (chosen.description ?? "—")}
                </dd>
                <dt>Spawned by</dt>
                <dd>{chosen.parent ?? "main session"}</dd>
              </dl>
              {runDir && onOpenTrace && chosen.agentId && (
                <button type="button" className="secondary-button" onClick={() => onOpenTrace(chosen.agentId!)}>
                  Open in Trace
                </button>
              )}
              <h4>Last message</h4>
              <LastMessageView last={last} />
            </>
          )}
        </aside>
      </div>

      {/* The hub's lanes and log: the list view of the hub graph above. */}
      {hub && <HubView view={hub} subagents={agents} label={label} activity={activity} />}
    </section>
  );
}

function LastMessageView({ last }: { last: LastMessage }) {
  switch (last.state) {
    case "none":
      return <p className="hint">No trace to read for this tab yet.</p>;
    case "reading":
      return <p className="hint">Reading…</p>;
    case "hidden":
      return <p className="hint">Hidden by the capture policy ({last.policy}).</p>;
    case "empty":
      return <p className="hint">No message yet.</p>;
    case "error":
      return <p className="hint">{last.message}</p>;
    case "shown":
      return (
        <>
          {last.redacted && (
            <Pill tone="warn">{last.redactions > 0 ? `${last.redactions} redacted` : "redacted policy"}</Pill>
          )}
          <pre className="swarm-message">{last.text}</pre>
        </>
      );
  }
}
