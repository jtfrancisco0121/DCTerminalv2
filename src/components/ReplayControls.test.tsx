// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { REPLAY_STEP_MS, ReplayControls } from "./ReplayControls";

/** The controls with the cursor kept like the page keeps it. */
function Harness({ count = 10, reduced = false, onCursor }: { count?: number; reduced?: boolean; onCursor?: (n: number) => void }) {
  const [cursor, setCursor] = useState(0);
  return (
    <>
      <ReplayControls
        count={count}
        cursor={cursor}
        atMs={null}
        reduced={reduced}
        onCursor={(n) => {
          onCursor?.(n);
          setCursor(n);
        }}
        onExit={() => {}}
      />
      <output data-testid="cursor">{cursor}</output>
    </>
  );
}

const cursor = () => Number(screen.getByTestId("cursor").textContent);
const advance = (ms: number) => act(() => void vi.advanceTimersByTime(ms));

describe("ReplayControls", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("ReplayControls.play_steps_at_speed: 1x moves one event per step", () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    advance(REPLAY_STEP_MS - 1);
    expect(cursor()).toBe(0);
    advance(1);
    expect(cursor()).toBe(1);
    advance(REPLAY_STEP_MS * 3);
    expect(cursor()).toBe(4);
  });

  it("ReplayControls.play_steps_at_speed: 2x and 5x go two and five times as fast", () => {
    render(<Harness count={40} />);
    fireEvent.click(screen.getByRole("radio", { name: "2x" }));
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    advance(REPLAY_STEP_MS);
    expect(cursor()).toBe(2);
    fireEvent.click(screen.getByRole("radio", { name: "5x" }));
    advance(REPLAY_STEP_MS);
    expect(cursor()).toBe(7);
    fireEvent.click(screen.getByRole("radio", { name: "1x" }));
    advance(REPLAY_STEP_MS);
    expect(cursor()).toBe(8);
  });

  it("ReplayControls.play_steps_at_speed: stops at the last event, and Pause stops it", () => {
    render(<Harness count={3} />);
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    advance(REPLAY_STEP_MS * 10);
    expect(cursor()).toBe(2);
    expect(screen.getByRole("button", { name: "Play" })).toBeTruthy();
    expect(vi.getTimerCount()).toBe(0);

    cleanup();
    render(<Harness count={10} />);
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    advance(REPLAY_STEP_MS);
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    advance(REPLAY_STEP_MS * 5);
    expect(cursor()).toBe(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("ReplayControls.play_steps_at_speed: play from the end starts again from the first event", () => {
    render(<Harness count={3} />);
    fireEvent.change(screen.getByRole("slider", { name: "Replay position" }), { target: { value: "2" } });
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    expect(cursor()).toBe(0);
  });

  it("ReplayControls.play_steps_at_speed: unmount clears the timer", () => {
    const onCursor = vi.fn();
    const view = render(<Harness onCursor={onCursor} />);
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    expect(vi.getTimerCount()).toBe(1);
    view.unmount();
    expect(vi.getTimerCount()).toBe(0);
    advance(REPLAY_STEP_MS * 5);
    expect(onCursor).not.toHaveBeenCalled();
  });

  it("ReplayControls.step_advances_one_event", () => {
    render(<Harness count={3} />);
    const step = screen.getByRole("button", { name: "Step" });
    fireEvent.click(step);
    expect(cursor()).toBe(1);
    fireEvent.click(step);
    expect(cursor()).toBe(2);
    // The last event: Step has nothing left to show.
    expect((step as HTMLButtonElement).disabled).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("ReplayControls.step_advances_one_event: Step pauses a playing replay", () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole("button", { name: "Play" }));
    fireEvent.click(screen.getByRole("button", { name: "Step" }));
    expect(cursor()).toBe(1);
    expect(screen.getByRole("button", { name: "Play" })).toBeTruthy();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("the scrubber moves to any event", () => {
    render(<Harness />);
    const slider = screen.getByRole("slider", { name: "Replay position" });
    expect(slider.getAttribute("max")).toBe("9");
    fireEvent.change(slider, { target: { value: "6" } });
    expect(cursor()).toBe(6);
    expect(screen.getByText("Event 7 of 10")).toBeTruthy();
  });

  it("reduced motion: no Play, but Step and the scrubber still work", () => {
    render(<Harness reduced />);
    expect((screen.getByRole("button", { name: "Play" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Step" }));
    expect(cursor()).toBe(1);
    fireEvent.change(screen.getByRole("slider", { name: "Replay position" }), { target: { value: "5" } });
    expect(cursor()).toBe(5);
    expect(vi.getTimerCount()).toBe(0);
  });
});
