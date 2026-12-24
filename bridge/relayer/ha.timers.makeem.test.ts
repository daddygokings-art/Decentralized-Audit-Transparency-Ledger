import { describe, it, expect, vi, afterEach } from "vitest";
import { LeaderElector } from "./ha";

describe("LeaderElector timers", () => {
  afterEach(() => vi.useRealTimers());

  it("leaves no pending timers after stop", async () => {
    vi.useFakeTimers();
    const el = new LeaderElector("a", 5000, 1000);
    await el.start();
    await vi.advanceTimersByTimeAsync(3000);
    await el.stop();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("rapid start calls do not spawn overlapping loops", async () => {
    vi.useFakeTimers();
    const el = new LeaderElector("a", 5000, 1000);
    await el.start();
    await el.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(vi.getTimerCount()).toBe(1);
    await el.stop();
    expect(vi.getTimerCount()).toBe(0);
  });
});
