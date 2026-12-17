import { describe, it, expect, vi, beforeEach } from "vitest";
import { getCacheStats, resetCacheStats, invalidateCache, cacheMiddleware, cacheStatsHandler, cacheInvalidationHandler } from "./cache";

function mockRes() {
  const headers = new Map<string, string>();
  const res: any = { headers, body: undefined,
    setHeader: vi.fn((k: string, v: string) => headers.set(k, v)),
    json: vi.fn(function (b: unknown) { res.body = b; return res; }) };
  return res;
}
beforeEach(() => resetCacheStats());

describe("cache stats", () => {
  it("starts at zero after reset", () => {
    const s = getCacheStats();
    expect(s).toMatchObject({ hits: 0, misses: 0, totalRequests: 0 });
    expect(s.lastReset).toBeGreaterThan(0);
  });
  it("returns a copy, not the live object", () => {
    const s = getCacheStats(); s.hits = 999;
    expect(getCacheStats().hits).toBe(0);
  });
  it("invalidateCache resets counters", () => {
    cacheMiddleware({ method: "GET", path: "/events" } as any, mockRes(), vi.fn());
    invalidateCache();
    expect(getCacheStats().totalRequests).toBe(0);
  });
});

describe("cacheMiddleware", () => {
  it("passes non-GET through without counting", () => {
    const next = vi.fn();
    cacheMiddleware({ method: "POST", path: "/events" } as any, mockRes(), next);
    expect(next).toHaveBeenCalledOnce();
    expect(getCacheStats().totalRequests).toBe(0);
  });
  it("sets Cache-Control for a configured route and counts a hit", () => {
    const res = mockRes(); const next = vi.fn();
    cacheMiddleware({ method: "GET", path: "/events" } as any, res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(res.headers.get("Cache-Control")).toContain("max-age=30");
    expect(res.headers.get("Cache-Control")).toContain("stale-while-revalidate=60");
    expect(getCacheStats()).toMatchObject({ hits: 1, totalRequests: 1 });
  });
  it("matches parameterised routes", () => {
    const res = mockRes();
    cacheMiddleware({ method: "GET", path: "/events/42" } as any, res, vi.fn());
    expect(res.headers.get("Cache-Control")).toContain("max-age=300");
  });
  it("counts a miss for unconfigured routes", () => {
    const res = mockRes(); const next = vi.fn();
    cacheMiddleware({ method: "GET", path: "/unknown" } as any, res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(getCacheStats()).toMatchObject({ misses: 1, hits: 0 });
    expect(res.headers.has("Cache-Control")).toBe(false);
  });
  it("marks X-Cache-Status HIT once json is sent", () => {
    const res = mockRes();
    cacheMiddleware({ method: "GET", path: "/stats" } as any, res, vi.fn());
    res.json({ ok: true });
    expect(res.headers.get("X-Cache-Status")).toBe("HIT");
    expect(res.body).toEqual({ ok: true });
  });
});

describe("handlers", () => {
  it("cacheStatsHandler reports hit rate", () => {
    cacheMiddleware({ method: "GET", path: "/events" } as any, mockRes(), vi.fn());
    const res = mockRes(); cacheStatsHandler({} as any, res);
    expect(res.body.data).toMatchObject({ hits: 1, totalRequests: 1, hitRate: "100.0%" });
  });
  it("cacheStatsHandler handles zero requests", () => {
    const res = mockRes(); cacheStatsHandler({} as any, res);
    expect(res.body.data.hitRate).toBe("0.0%");
  });
  it("cacheInvalidationHandler resets and confirms", () => {
    cacheMiddleware({ method: "GET", path: "/events" } as any, mockRes(), vi.fn());
    const res = mockRes(); cacheInvalidationHandler({} as any, res);
    expect(res.body.data.message).toMatch(/invalidated/);
    expect(getCacheStats().totalRequests).toBe(0);
  });
});
