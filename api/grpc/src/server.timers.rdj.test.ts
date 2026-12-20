import { describe, it, expect, vi, afterEach } from "vitest";
import { startPolling } from "./server";

describe("grpc polling timer cleanup", () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("leaves zero pending timers and ignores late results after stop", async () => {
    vi.useFakeTimers();
    let resolveFetch!: (v: unknown) => void;
    vi.stubGlobal("fetch", vi.fn(() => new Promise((r) => (resolveFetch = r))));
    const emit = vi.fn();
    const stop = startPolling({ active: true, cursor: -1 } as any, emit);
    stop();
    stop();
    expect(vi.getTimerCount()).toBe(0);
    resolveFetch({ ok: true, json: async () => ({ data: [{ index: 1, event_type: "x", submitter: "s" }] }) });
    await vi.runAllTimersAsync();
    expect(emit).not.toHaveBeenCalled();
  });
});
