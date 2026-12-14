import { describe, expect, it, vi } from "vitest";
import { isSessionRunning, onRunningSessionsChange, setRunningSessions } from "../src/core/running-sessions";

describe("running-sessions", () => {
  it("実行中の session だけ true を返す", () => {
    setRunningSessions(new Set(["a"]));
    expect(isSessionRunning("a")).toBe(true);
    expect(isSessionRunning("b")).toBe(false);
    expect(isSessionRunning(null)).toBe(false);
    expect(isSessionRunning(undefined)).toBe(false);
    setRunningSessions(new Set());
  });

  it("集合が変わったときだけ通知し、購読解除後は通知しない", () => {
    const fn = vi.fn();
    setRunningSessions(new Set());
    const off = onRunningSessionsChange(fn);

    setRunningSessions(new Set(["a"]));
    setRunningSessions(new Set(["a"]));
    expect(fn).toHaveBeenCalledTimes(1);

    off();
    setRunningSessions(new Set());
    expect(fn).toHaveBeenCalledTimes(1);
  });
});
