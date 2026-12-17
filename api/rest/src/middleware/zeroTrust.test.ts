import { describe, it, expect, vi } from "vitest";
import { zeroTrustEnforcer } from "./zeroTrust";

function run(options: any, headers: Record<string, string>) {
  const req: any = { header: (n: string) => headers[n.toLowerCase()] };
  const res: any = { statusCode: 200, body: undefined,
    status: vi.fn(function (c: number) { res.statusCode = c; return res; }),
    json: vi.fn(function (b: unknown) { res.body = b; return res; }) };
  const next = vi.fn();
  zeroTrustEnforcer(options)(req, res, next);
  return { req, res, next };
}

describe("zeroTrustEnforcer", () => {
  it("allows tier-1 anonymous access by default and sets defaults", () => {
    const { req, next } = run(undefined, {});
    expect(next).toHaveBeenCalledOnce();
    expect(req.user).toMatchObject({ id: "workload-principal", role: "client", trustTier: 1 });
  });
  it("rejects below the minimum trust tier with 403", () => {
    const { res, next } = run({ minTrustTier: 2 }, {});
    expect(res.statusCode).toBe(403); expect(next).not.toHaveBeenCalled();
    expect(res.body).toMatchObject({ requiredTier: 2, currentTier: 1 });
  });
  it("grants tier 2 with a SPIFFE id and low device score", () => {
    const { req, next } = run({ minTrustTier: 2 }, { "x-spiffe-id": "spiffe://svc/a", "x-device-posture-score": "10" });
    expect(next).toHaveBeenCalledOnce(); expect(req.user.trustTier).toBe(2);
    expect(req.user.spiffeId).toBe("spiffe://svc/a");
  });
  it("grants tier 3 with SPIFFE id and device score >= 80", () => {
    const { req } = run({ minTrustTier: 3 }, { "x-spiffe-id": "spiffe://svc/a", "x-device-posture-score": "80" });
    expect(req.user.trustTier).toBe(3);
  });
  it("treats malformed device score as below the tier-3 threshold", () => {
    const { res } = run({ minTrustTier: 3 }, { "x-spiffe-id": "spiffe://svc/a", "x-device-posture-score": "abc" });
    expect(res.statusCode).toBe(403);
  });
  it("enforces required capability", () => {
    const denied = run({ requiredCapability: "payments:write" }, { "x-capabilities": "read, audit" });
    expect(denied.res.statusCode).toBe(403);
    expect(denied.res.body.message).toMatch(/payments:write/);
    const allowed = run({ requiredCapability: "payments:write" }, { "x-capabilities": "read, payments:write" });
    expect(allowed.next).toHaveBeenCalledOnce();
  });
  it("accepts wildcard capability", () => {
    const { next } = run({ requiredCapability: "anything" }, { "x-capabilities": "*" });
    expect(next).toHaveBeenCalledOnce();
  });
  it("propagates user id and role headers", () => {
    const { req } = run(undefined, { "x-user-id": "u-1", "x-user-role": "admin" });
    expect(req.user).toMatchObject({ id: "u-1", role: "admin" });
  });
});
