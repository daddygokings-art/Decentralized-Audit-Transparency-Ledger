import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import {
  rateLimiter,
  setRateLimitOverride,
  getRateLimitOverride,
  clearRateLimitOverride,
  listRateLimitOverrides,
  getRateLimitStatus,
  resetBuckets,
} from "./rateLimiter";

const T0 = 1_700_000_000_000;

function mockReq(ip = "203.0.113.1", headers: Record<string, string> = {}) {
  return { ip, headers } as any;
}

function mockRes() {
  const res: any = {
    headers: new Map<string, unknown>(),
    statusCode: 200,
    body: undefined as unknown,
    setHeader(name: string, value: unknown) {
      res.headers.set(name, value);
      return res;
    },
    status(code: number) {
      res.statusCode = code;
      return res;
    },
    json(payload: unknown) {
      res.body = payload;
      return res;
    },
  };
  return res;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(T0);
  resetBuckets();
  for (const { key } of listRateLimitOverrides()) clearRateLimitOverride(key);
});

afterEach(() => {
  vi.useRealTimers();
});

describe("rateLimiter middleware", () => {
  it("allows requests under the limit and sets rate-limit headers", () => {
    const res = mockRes();
    const next = vi.fn();
    rateLimiter(mockReq(), res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(res.headers.get("X-RateLimit-Limit")).toBe(100);
    expect(res.headers.get("X-RateLimit-Remaining")).toBe(99);
    expect(res.headers.get("X-RateLimit-Reset")).toBe(60);
  });

  it("decrements remaining tokens per request from the same client", () => {
    const next = vi.fn();
    rateLimiter(mockReq(), mockRes(), next);
    const res = mockRes();
    rateLimiter(mockReq(), res, next);
    expect(res.headers.get("X-RateLimit-Remaining")).toBe(98);
  });

  it("tracks clients independently", () => {
    const next = vi.fn();
    rateLimiter(mockReq("203.0.113.1"), mockRes(), next);
    const res = mockRes();
    rateLimiter(mockReq("203.0.113.2"), res, next);
    expect(res.headers.get("X-RateLimit-Remaining")).toBe(99);
  });

  it("keys buckets by the first x-forwarded-for address", () => {
    const next = vi.fn();
    rateLimiter(mockReq("10.0.0.1", { "x-forwarded-for": "198.51.100.7, 10.0.0.1" }), mockRes(), next);
    const res = mockRes();
    rateLimiter(mockReq("10.0.0.2", { "x-forwarded-for": "198.51.100.7" }), res, next);
    expect(res.headers.get("X-RateLimit-Remaining")).toBe(98);
  });

  it("returns 429 with Retry-After once the bucket is empty", () => {
    setRateLimitOverride("203.0.113.9", { maxTokens: 2, refillRate: 1, refillIntervalMs: 60_000 });
    const next = vi.fn();
    rateLimiter(mockReq("203.0.113.9"), mockRes(), next);
    rateLimiter(mockReq("203.0.113.9"), mockRes(), next);
    const res = mockRes();
    rateLimiter(mockReq("203.0.113.9"), res, next);
    expect(next).toHaveBeenCalledTimes(2);
    expect(res.statusCode).toBe(429);
    expect(res.headers.get("Retry-After")).toBe(60);
    expect(res.body).toMatchObject({ retryAfter: 60 });
    expect(res.headers.get("X-RateLimit-Remaining")).toBe(0);
  });

  it("refills tokens after the refill interval elapses", () => {
    setRateLimitOverride("203.0.113.10", { maxTokens: 1, refillRate: 1, refillIntervalMs: 60_000 });
    const next = vi.fn();
    rateLimiter(mockReq("203.0.113.10"), mockRes(), next);
    rateLimiter(mockReq("203.0.113.10"), mockRes(), next);
    expect(next).toHaveBeenCalledTimes(1);

    vi.setSystemTime(T0 + 60_000);
    rateLimiter(mockReq("203.0.113.10"), mockRes(), next);
    expect(next).toHaveBeenCalledTimes(2);
  });

  it("caps refill at maxTokens", () => {
    setRateLimitOverride("203.0.113.11", { maxTokens: 3, refillRate: 10, refillIntervalMs: 1_000 });
    rateLimiter(mockReq("203.0.113.11"), mockRes(), vi.fn());
    vi.setSystemTime(T0 + 3_600_000);
    const [status] = getRateLimitStatus("203.0.113.11");
    expect(status.tokens).toBe(3);
  });
});

describe("rate limit overrides", () => {
  it("stores, merges, reads, lists and clears overrides", () => {
    setRateLimitOverride("client-a", { maxTokens: 5 });
    setRateLimitOverride("client-a", { refillRate: 2 });
    expect(getRateLimitOverride("client-a")).toEqual({ maxTokens: 5, refillRate: 2 });
    expect(listRateLimitOverrides()).toContainEqual({ key: "client-a", maxTokens: 5, refillRate: 2 });
    expect(clearRateLimitOverride("client-a")).toBe(true);
    expect(getRateLimitOverride("client-a")).toBeUndefined();
    expect(clearRateLimitOverride("client-a")).toBe(false);
  });

  it("rejects negative or non-positive override values", () => {
    expect(() => setRateLimitOverride("x", { maxTokens: -1 })).toThrow(/maxTokens/);
    expect(() => setRateLimitOverride("x", { refillRate: -1 })).toThrow(/refillRate/);
    expect(() => setRateLimitOverride("x", { refillIntervalMs: 0 })).toThrow(/refillIntervalMs/);
    expect(getRateLimitOverride("x")).toBeUndefined();
  });

  it("applies override limits in the middleware headers", () => {
    setRateLimitOverride("203.0.113.12", { maxTokens: 7 });
    const res = mockRes();
    rateLimiter(mockReq("203.0.113.12"), res, vi.fn());
    expect(res.headers.get("X-RateLimit-Limit")).toBe(7);
    expect(res.headers.get("X-RateLimit-Remaining")).toBe(6);
  });
});

describe("getRateLimitStatus / resetBuckets", () => {
  it("reports status for a specific key and for all known keys", () => {
    rateLimiter(mockReq("203.0.113.20"), mockRes(), vi.fn());
    rateLimiter(mockReq("203.0.113.21"), mockRes(), vi.fn());
    const [one] = getRateLimitStatus("203.0.113.20");
    expect(one).toMatchObject({ key: "203.0.113.20", tokens: 99, maxTokens: 100 });
    expect(getRateLimitStatus().map((s) => s.key).sort()).toEqual([
      "203.0.113.20",
      "203.0.113.21",
    ]);
  });

  it("resetBuckets clears token state", () => {
    rateLimiter(mockReq("203.0.113.22"), mockRes(), vi.fn());
    resetBuckets();
    const res = mockRes();
    rateLimiter(mockReq("203.0.113.22"), res, vi.fn());
    expect(res.headers.get("X-RateLimit-Remaining")).toBe(99);
  });
});
