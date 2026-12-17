import { describe, it, expect, vi } from "vitest";
import { securityHeadersMiddleware, authMiddleware, rateLimitMiddleware } from "./middleware";
import { generateKey } from "./keys";

function mockRes() {
  const headers = new Map<string, string>();
  const res: any = {
    headers, statusCode: 200, body: undefined,
    setHeader: vi.fn((k: string, v: string) => headers.set(k, v)),
    removeHeader: vi.fn((k: string) => headers.delete(k)),
    status: vi.fn(function (c: number) { res.statusCode = c; return res; }),
    json: vi.fn(function (b: unknown) { res.body = b; return res; }),
  };
  return res;
}
const req = (over: any = {}) => ({ method: "POST", headers: {}, ip: "127.0.0.1", ...over });

describe("securityHeadersMiddleware", () => {
  it("sets hardening headers and calls next", () => {
    const res = mockRes(); const next = vi.fn();
    securityHeadersMiddleware(req() as any, res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(res.headers.get("X-Content-Type-Options")).toBe("nosniff");
    expect(res.headers.get("X-Frame-Options")).toBe("DENY");
    expect(res.headers.get("Referrer-Policy")).toBe("no-referrer");
    expect(res.headers.get("Content-Security-Policy")).toContain("default-src 'self'");
    expect(res.headers.get("Strict-Transport-Security")).toContain("max-age=31536000");
    expect(res.removeHeader).toHaveBeenCalledWith("X-Powered-By");
  });
});

describe("authMiddleware", () => {
  it("allows GET without a key", () => {
    const next = vi.fn(); authMiddleware(req({ method: "GET" }) as any, mockRes(), next);
    expect(next).toHaveBeenCalledOnce();
  });
  it("rejects missing key on writes with 401", () => {
    const res = mockRes(); const next = vi.fn();
    authMiddleware(req() as any, res, next);
    expect(res.statusCode).toBe(401); expect(next).not.toHaveBeenCalled();
    expect(res.body.error).toMatch(/missing API key/);
  });
  it("rejects invalid key", () => {
    const res = mockRes();
    authMiddleware(req({ headers: { "x-api-key": "alg_nope" } }) as any, res, vi.fn());
    expect(res.statusCode).toBe(401); expect(res.body.error).toMatch(/invalid API key/);
  });
  it("accepts a valid x-api-key and attaches the record", () => {
    const record = generateKey("middleware-test");
    const r: any = req({ headers: { "x-api-key": record.key } }); const next = vi.fn();
    authMiddleware(r, mockRes(), next);
    expect(next).toHaveBeenCalledOnce(); expect(r.apiKeyRecord.key).toBe(record.key);
  });
  it("accepts a Bearer authorization header", () => {
    const record = generateKey("middleware-bearer");
    const r: any = req({ headers: { authorization: `Bearer ${record.key}` } }); const next = vi.fn();
    authMiddleware(r, mockRes(), next);
    expect(next).toHaveBeenCalledOnce();
  });
});

describe("rateLimitMiddleware", () => {
  it("allows requests under the limit and sets rate-limit headers", () => {
    const res = mockRes(); const next = vi.fn();
    rateLimitMiddleware(req({ headers: { "x-api-key": "rl-under" } }) as any, res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(Number(res.headers.get("X-RateLimit-Limit"))).toBeGreaterThan(0);
    expect(Number(res.headers.get("X-RateLimit-Remaining"))).toBeGreaterThanOrEqual(0);
  });
  it("returns 429 with Retry-After once the bucket is exhausted", () => {
    const key = `rl-exhaust-${Date.now()}`;
    let last = mockRes();
    for (let i = 0; i < 200; i++) {
      last = mockRes();
      rateLimitMiddleware(req({ headers: { "x-api-key": key } }) as any, last, vi.fn());
      if (last.statusCode === 429) break;
    }
    expect(last.statusCode).toBe(429);
    expect(last.headers.get("Retry-After")).toBeDefined();
    expect(last.body.error).toMatch(/Rate limit exceeded/);
  });
  it("falls back to IP bucket when no key is present", () => {
    const res = mockRes(); const next = vi.fn();
    rateLimitMiddleware(req({ ip: "203.0.113.9" }) as any, res, next);
    expect(next).toHaveBeenCalledOnce();
  });
});
