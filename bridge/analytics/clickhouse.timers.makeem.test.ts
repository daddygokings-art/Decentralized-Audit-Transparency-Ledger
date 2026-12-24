import { describe, it, expect, vi, afterEach } from "vitest";
import { ClickHouseClient } from "./clickhouse";

describe("ClickHouseClient flush timer", () => {
  afterEach(() => vi.useRealTimers());

  it("destroy() leaves zero pending timers", () => {
    vi.useFakeTimers();
    const c = new ClickHouseClient({ bufferFlushIntervalMs: 100 } as any);
    c.destroy();
    expect(vi.getTimerCount()).toBe(0);
  });
});
