import { useState } from "react";
import { folderLane, HUB_FILTERS, hubLog, hubText, type FolderStatus, type HubFilter, type HubView as HubData } from "../run/hub";
import type { SubagentInfo } from "../run/observe";
import { severityTone, SEVERITY_LABEL } from "../run/swarm";
import type { Tone } from "../run/words";
import { Pill } from "./Pill";

type Props = {
  view: HubData;
  /** The hub tab's sub-agents: a folder agent is one whose agent type is the folder's. */
  subagents: readonly SubagentInfo[];
  /** The tab's label and hook activity: the main session in the centre. */
  label: string;
  activity: string | null;
};

const FOLDER_TONE: Record<FolderStatus, Tone> = { idle: "muted", working: "running", done: "success" };

const clock = (ms: number | null) =>
  ms == null ? "—" : new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });

/** A text under the capture policy: the text (marked when redacted), or why it is hidden. */
function PolicyText({ text, policy }: { text: string | null; policy: string }) {
  const shown = hubText(text, policy);
  if (shown.text === null) return <span className="hint">{shown.note ?? "—"}</span>;
  return (
    <span className="swarm-hub-text">
      {shown.note && <Pill tone="warn">{shown.note}</Pill>} {shown.text}
    </span>
  );
}

/**
 * The hub view of the Swarm page (dcv2-010), shown when the tab's folder is an ADE hub root. Lanes, not a graph: the
 * folder agents, the main session in the centre, the role runs, and the hub trail (today's journal entries and hub
 * commits), then the hub log filterable by All / Agents / You / Writes out. Everything is read-only.
 */
export function HubView({ view, subagents, label, activity }: Props) {
  const [filter, setFilter] = useState<HubFilter>("all");
  const folders = folderLane(view.folders, subagents);
  const working = folders.filter((f) => f.status === "working").length;
  const log = hubLog(view, filter);

  return (
    <section className="swarm-hub" aria-label="Hub">
      <header className="swarm-hub-head">
        <h3>Hub · {view.name}</h3>
        <span className="hint">release {view.release ?? "unknown"}</span>
        {view.versionNote && <Pill tone="warn">{view.versionNote}</Pill>}
      </header>

      <div className="swarm-hub-lanes">
        <section className="swarm-lane" aria-label="Folder agents">
          <h4>Folder agents</h4>
          {folders.length === 0 && <p className="hint">No folder in this hub.</p>}
          <ul className="swarm-lane-list">
            {folders.map((f) => (
              <li key={f.folder} className="swarm-lane-item">
                <span className="swarm-card-head">
                  <strong title={f.folder}>{f.name}</strong>
                  <Pill tone={FOLDER_TONE[f.status]}>{f.status}</Pill>
                </span>
                <span className="hint">{f.folder}</span>
              </li>
            ))}
          </ul>
        </section>

        <section className="swarm-lane swarm-hub-centre" aria-label="Main session">
          <h4>Main session</h4>
          <strong>{label}</strong>
          <Pill tone={activity === "working" ? "running" : activity === "needs-you" ? "you" : "muted"}>{activity ?? "unknown"}</Pill>
          <span className="hint">
            {working} folder agent{working === 1 ? "" : "s"} working
          </span>
        </section>

        <section className="swarm-lane" aria-label="Role runs">
          <h4>Role runs</h4>
          {view.roleRuns.length === 0 && <p className="hint">No role run this month.</p>}
          <ul className="swarm-lane-list">
            {[...view.roleRuns].reverse().map((run, i) => (
              <li key={`${run.time}-${i}`} className="swarm-lane-item">
                <span className="swarm-card-head">
                  <strong>{run.role}</strong>
                  <Pill tone={severityTone(run.severity)}>{`exit ${run.exit}`}</Pill>
                </span>
                <span className="hint">
                  {run.folder ?? "folder unknown"} · {run.model ?? "model unknown"}
                  {run.secs != null ? ` · ${run.secs} s` : ""}
                </span>
              </li>
            ))}
          </ul>
        </section>

        <section className="swarm-lane" aria-label="Hub trail">
          <h4>Hub trail</h4>
          {view.trail.length === 0 && <p className="hint">Nothing written today.</p>}
          <ul className="swarm-lane-list">
            {view.trail.map((item, i) => (
              <li key={i} className="swarm-lane-item">
                <span className="swarm-card-head">
                  <strong>{item.kind === "commit" ? `Commit ${item.sha ?? ""}` : `Journal · ${item.folder ?? ""}`}</strong>
                  <span className="num hint">{clock(item.atMs)}</span>
                </span>
                <PolicyText text={item.text} policy={view.policy} />
              </li>
            ))}
          </ul>
        </section>
      </div>

      <h4>Hub log</h4>
      <div className="swarm-filters" role="group" aria-label="Hub log filter">
        {HUB_FILTERS.map((f) => (
          <button key={f.id} type="button" className="secondary-button swarm-chip" aria-pressed={filter === f.id} onClick={() => setFilter(f.id)}>
            {f.label}
          </button>
        ))}
      </div>
      {!view.eventsFound && <p className="hint">No hub event log yet (that is normal).</p>}
      {log.length === 0 && view.eventsFound && <p className="hint">Nothing in this view.</p>}
      <ol className="swarm-log" aria-label="Hub log">
        {log.map((row) =>
          row.source === "event" ? (
            <li key={row.key} className="swarm-log-row">
              <span className="num hint">{clock(row.atMs)}</span>
              <Pill tone={severityTone(row.event.severity)}>{row.event.kind || SEVERITY_LABEL[row.event.severity]}</Pill>
              <PolicyText text={row.event.text} policy={view.policy} />
              <span className="hint">
                {row.event.from ?? "?"} → {row.event.to ?? "?"}
                {row.event.branch ? ` · ${row.event.repo ?? ""} ${row.event.branch}` : ""}
              </span>
            </li>
          ) : (
            <li key={row.key} className="swarm-log-row">
              <span className="num hint">{clock(row.atMs)}</span>
              <Pill tone="success">{row.item.kind === "commit" ? "commit" : "journal"}</Pill>
              <PolicyText text={row.item.text} policy={view.policy} />
              <span className="hint">{row.item.kind === "commit" ? `hub repo ${row.item.sha ?? ""}` : `journal · ${row.item.folder ?? ""}`}</span>
            </li>
          ),
        )}
      </ol>
    </section>
  );
}
