import { useEffect, useRef, useState } from "react";

/** One event per this many ms at 1x; 2x and 5x divide it. */
export const REPLAY_STEP_MS = 1000;

export const REPLAY_SPEEDS = [1, 2, 5] as const;
export type ReplaySpeed = (typeof REPLAY_SPEEDS)[number];

type Props = {
  /** How many events the replay walks through (the cursor runs 0 to count - 1). */
  count: number;
  cursor: number;
  /** When the event at the cursor happened; null hides the clock. */
  atMs: number | null;
  /** Reduced motion: no Play (nothing moves on its own); Step and the scrubber still work. */
  reduced: boolean;
  onCursor: (cursor: number) => void;
  onExit: () => void;
};

const clock = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });

/**
 * The Swarm page's replay bar (dcv2-008): Play / Pause at 1x, 2x or 5x, Step one event, and a scrubber over a finished
 * run's events. The page keeps the cursor; this keeps the timer, and clears it on pause, at the last event and on unmount.
 */
export function ReplayControls({ count, cursor, atMs, reduced, onCursor, onExit }: Props) {
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState<ReplaySpeed>(1);
  const last = Math.max(0, count - 1);

  // The timer reads the newest cursor and callback without restarting on each step.
  const cursorRef = useRef(cursor);
  cursorRef.current = cursor;
  const onCursorRef = useRef(onCursor);
  onCursorRef.current = onCursor;

  const running = playing && !reduced;
  useEffect(() => {
    if (!running) return;
    const timer = setInterval(() => {
      const next = Math.min(cursorRef.current + 1, last);
      cursorRef.current = next;
      onCursorRef.current(next);
      if (next >= last) setPlaying(false);
    }, REPLAY_STEP_MS / speed);
    return () => clearInterval(timer);
  }, [running, speed, last]);

  // Reduced motion turned on mid-play: stop, so nothing resumes when it turns off again.
  useEffect(() => {
    if (reduced) setPlaying(false);
  }, [reduced]);

  const play = () => {
    if (playing) return setPlaying(false);
    if (cursor >= last) onCursor(0);
    if (last > 0) setPlaying(true);
  };
  const step = () => {
    setPlaying(false);
    if (cursor < last) onCursor(cursor + 1);
  };

  return (
    <div className="swarm-replay" role="group" aria-label="Replay">
      <button
        type="button"
        className="secondary-button"
        onClick={play}
        disabled={reduced || count < 2}
        title={reduced ? "Reduced motion is on: use Step or the scrubber" : undefined}
      >
        {running ? "Pause" : "Play"}
      </button>
      <button type="button" className="secondary-button" onClick={step} disabled={cursor >= last}>
        Step
      </button>
      <span className="swarm-replay-speeds" role="radiogroup" aria-label="Replay speed">
        {REPLAY_SPEEDS.map((s) => (
          <label key={s} className="check-label">
            <input type="radio" name="swarm-replay-speed" checked={speed === s} onChange={() => setSpeed(s)} />
            {s}x
          </label>
        ))}
      </span>
      <input
        type="range"
        className="swarm-replay-scrub"
        aria-label="Replay position"
        min={0}
        max={last}
        step={1}
        value={Math.min(cursor, last)}
        onChange={(event) => {
          setPlaying(false);
          onCursor(Number(event.target.value));
        }}
      />
      <span className="num hint">
        Event {Math.min(cursor, last) + 1} of {count}
        {atMs !== null && (
          <>
            {" · "}
            <time dateTime={new Date(atMs).toISOString()}>{clock(atMs)}</time>
          </>
        )}
      </span>
      <button type="button" className="secondary-button" onClick={onExit}>
        Back to live
      </button>
    </div>
  );
}
