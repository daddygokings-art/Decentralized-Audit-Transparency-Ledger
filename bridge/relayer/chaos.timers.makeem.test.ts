import { describe, it, expect, vi, afterEach } from "vitest";
import { ChaosEngine } from "./chaos";

describe("ChaosEngine timers", () => {
  afterEach(() => vi.useRealTimers());

  it("dispose() clears pending latency timers", async () => {
    vi.useFakeTimers();
    const c = new ChaosEngine({ enabled: true, latencyMs: 10000 } as any);
    const p = c.interceptRelay("a", "b", async () => 1).catch((e: Error) => e);
    await vi.advanceTimersByTimeAsync(0);
    expect(vi.getTimerCount()).toBe(1);
    c.dispose();
    expect(vi.getTimerCount()).toBe(0);
    void p;
  });
});
