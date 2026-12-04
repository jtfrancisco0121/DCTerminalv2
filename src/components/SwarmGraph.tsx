import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { GRAPH_STATUSES, GRAPH_STATUS_LABEL, handoffNode, layoutRadial, type GraphInput } from "../run/graph";
import type { HookEvent } from "../run/observe";

/** How long an edge's dash runs after a handoff. */
export const HANDOFF_MS = 1500;

/** A handoff read later than this after it happened (an older feed, a slow poll) is not animated. */
const FRESH_MS = 5000;

const REDUCED_MOTION = "(prefers-reduced-motion: reduce)";

function reducedMotionNow(): boolean {
  try {
    return window.matchMedia?.(REDUCED_MOTION).matches === true;
  } catch {
    return false;
  }
}

/** True while the system asks for reduced motion: no animation class is then set at all. */
function useReducedMotion(): boolean {
  const [reduced, setReduced] = useState(reducedMotionNow);
  useEffect(() => {
    let query: MediaQueryList | undefined;
    try {
      query = window.matchMedia?.(REDUCED_MOTION);
    } catch {
      query = undefined;
    }
    if (!query?.addEventListener) return;
    const onChange = () => setReduced(reducedMotionNow());
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, []);
  return reduced;
}

type Props = {
  input: GraphInput;
  /** The tab's kept hook events: a new handoff among them animates its edge. */
  events: readonly HookEvent[];
  /** The Swarm page's selected agent key (its side card). */
  selected: string | null;
  onSelect: (agentKey: string) => void;
};

const pct = (n: number, of: number) => `${Math.round((n / of) * 100_000) / 1000}%`;

/**
 * The Swarm graph (dcv2-006): hand-written SVG edges under a layer of real buttons, one per node, placed by
 * `layoutRadial`. Animation is CSS only (a pulsing ring on a working node, a moving dash along an edge for
 * `HANDOFF_MS` after a handoff), and none at all under reduced motion. A node selects its agent in the page's side card.
 */
export function SwarmGraph({ input, events, selected, onSelect }: Props) {
  const layout = useMemo(() => layoutRadial(input), [input]);
  const reduced = useReducedMotion();

  // Handoffs seen after the graph opened: node id to when its dash ends.
  const [flowing, setFlowing] = useState<ReadonlyMap<string, number>>(new Map());
  const seenSeq = useRef<number | null>(null);
  const timers = useRef(new Set<ReturnType<typeof setTimeout>>());
  useEffect(() => {
    const last = events.length > 0 ? events[events.length - 1]!.seq : 0;
    const since = seenSeq.current;
    seenSeq.current = Math.max(since ?? 0, last);
    if (since === null) return;
    const now = Date.now();
    const fresh = new Set<string>();
    for (const event of events) {
      if (event.seq <= since || now - event.atMs > FRESH_MS) continue;
      const id = handoffNode(event, input);
      if (id) fresh.add(id);
    }
    if (fresh.size === 0) return;
    const until = now + HANDOFF_MS;
    setFlowing((current) => new Map([...current, ...[...fresh].map((id) => [id, until] as const)]));
    // A later handoff to the same node keeps its dash running until its own end.
    const timer = setTimeout(() => {
      timers.current.delete(timer);
      setFlowing((current) => new Map([...current].filter(([, end]) => end > until)));
    }, HANDOFF_MS);
    timers.current.add(timer);
  }, [events, input]);
  useEffect(() => {
    const pending = timers.current;
    return () => pending.forEach(clearTimeout);
  }, []);

  const buttons = useRef<(HTMLButtonElement | null)[]>([]);
  const onKeyDown = (index: number) => (e: KeyboardEvent<HTMLButtonElement>) => {
    const count = layout.nodes.length;
    const next =
      e.key === "ArrowRight" || e.key === "ArrowDown"
        ? (index + 1) % count
        : e.key === "ArrowLeft" || e.key === "ArrowUp"
          ? (index - 1 + count) % count
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? count - 1
              : null;
    if (next === null) return;
    e.preventDefault();
    buttons.current[next]?.focus();
  };

  const run = new Set(layout.nodes.filter((n) => n.shape === "run").map((n) => n.id));

  return (
    <figure className="swarm-graph" role="group" aria-label="Agent graph">
      <div className="swarm-graph-canvas" style={{ aspectRatio: `${layout.width} / ${layout.height}` }}>
        <svg className="swarm-graph-edges" viewBox={`0 0 ${layout.width} ${layout.height}`} aria-hidden="true" focusable="false">
          {layout.edges.map((edge) => {
            const flow = !reduced && flowing.has(edge.to);
            return (
              <line
                key={edge.id}
                data-edge={edge.id}
                className={`swarm-edge${run.has(edge.to) ? " swarm-edge--run" : ""}${flow ? " swarm-edge-flow" : ""}`}
                x1={edge.x1}
                y1={edge.y1}
                x2={edge.x2}
                y2={edge.y2}
              />
            );
          })}
        </svg>
        {layout.nodes.map((node, index) => {
          const key = node.agentKey ?? null;
          const glow = !reduced && node.status === "working";
          return (
            <button
              key={node.id}
              ref={(el) => {
                buttons.current[index] = el;
              }}
              type="button"
              className={`swarm-node swarm-node--${node.shape ?? "agent"} swarm-node--ring${node.ring} swarm-node--${node.status}${glow ? " swarm-node-glow" : ""}`}
              style={{ left: pct(node.x, layout.width), top: pct(node.y, layout.height), width: pct(node.size, layout.width) }}
              aria-label={`${node.kind ?? "Agent"} ${node.label}, ${GRAPH_STATUS_LABEL[node.status]}`}
              aria-pressed={key !== null ? selected === key : undefined}
              aria-disabled={key === null ? true : undefined}
              title={`${node.kind ?? "Agent"} ${node.label}`}
              onClick={() => {
                if (key !== null) onSelect(key);
              }}
              onKeyDown={onKeyDown(index)}
            >
              <span className="swarm-node-label">{node.label}</span>
            </button>
          );
        })}
      </div>
      <ul className="swarm-legend" aria-label="Graph legend">
        {GRAPH_STATUSES.map((status) => (
          <li key={status} className="swarm-legend-item">
            <span className={`swarm-legend-dot swarm-node--${status}`} aria-hidden="true" />
            {GRAPH_STATUS_LABEL[status]}
          </li>
        ))}
      </ul>
    </figure>
  );
}
