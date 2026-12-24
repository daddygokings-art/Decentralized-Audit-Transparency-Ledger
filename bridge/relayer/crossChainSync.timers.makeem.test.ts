import { describe, it, expect, vi, afterEach } from "vitest";
import { CrossChainSynchronizer } from "./crossChainSync";

describe("CrossChainSynchronizer retry timers", () => {
  afterEach(() => vi.useRealTimers());

  it("stop() clears pending retry timers", async () => {
    vi.useFakeTimers();
    const s: any = new CrossChainSynchronizer({ maxRetries: 3, backoffBaseMs: 1000 } as any);
    const p = s._withRetry(async () => { throw new Error("boom"); }).catch((e: Error) => e);
    await vi.advanceTimersByTimeAsync(0);
    expect(vi.getTimerCount()).toBe(1);
    s.stop();
    expect(vi.getTimerCount()).toBe(0);
    void p;
  });
});
