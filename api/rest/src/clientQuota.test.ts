import { describe, it, expect } from "vitest";
import express from "express";
import request from "supertest";
import { MemoryRateLimitStore, type RateLimitStore } from "@audit-ledger/security";
import {
  createClientQuotaMiddleware, defaultQuotas, quotasFromEnv, type ClientQuota,
} from "./clientQuota";
import { generateKey } from "./keys";

function appFor(store: RateLimitStore, now: () => number, quotas?: Record<string, ClientQuota>) {
  const app = express();
  app.use(express.json());
  app.use(createClientQuotaMiddleware(store, { quotas, now }));
  app.get("/events", (_req, res) => res.json({ data: [] }));
  app.use((err: Error, _req: express.Request, res: express.Response, _next: express.NextFunction) =>
    res.status(500).json({ error: err.message }));
  return app;
}
const tiny: Record<string, ClientQuota> = {
  default: { capacity: 2, refillIntervalMs: 60_000, burstMultiplier: 2 },
};

describe("defaultQuotas", () => {
  it("defines default/viewer/auditor/admin tiers with burst multipliers", () => {
    const q = defaultQuotas();
    expect(Object.keys(q).sort()).toEqual(["admin", "auditor", "default", "viewer"]);
    expect(q.default).toEqual({ capacity: 100, refillIntervalMs: 60_000, burstMultiplier: 2 });
    expect(q.admin.capacity).toBeGreaterThan(q.auditor.capacity);
    expect(q.viewer.capacity).toBeLessThan(q.default.capacity);
    for (const quota of Object.values(q)) expect(quota.burstMultiplier).toBeGreaterThanOrEqual(1);
  });

  it("returns a fresh object each call (mutations do not leak)", () => {
    const a = defaultQuotas();
    a.default.capacity = 1;
    expect(defaultQuotas().default.capacity).toBe(100);
  });
});

describe("quotasFromEnv", () => {
  it("uses defaults when unset or empty", () => {
    expect(quotasFromEnv({})).toEqual(defaultQuotas());
    expect(quotasFromEnv({ RATE_LIMIT_QUOTAS_JSON: "" })).toEqual(defaultQuotas());
  });

  it("merges partial overrides and adds new tiers from default base", () => {
    const q = quotasFromEnv({
      RATE_LIMIT_QUOTAS_JSON: JSON.stringify({
        admin: { capacity: 5000 },
        partner: { capacity: 10, burstMultiplier: 5 },
      }),
    });
    expect(q.admin).toEqual({ capacity: 5000, refillIntervalMs: 60_000, burstMultiplier: 3 });
    expect(q.partner).toEqual({ capacity: 10, refillIntervalMs: 60_000, burstMultiplier: 5 });
    expect(q.viewer).toEqual(defaultQuotas().viewer);
  });

  it.each(["{not json", "[]", "42"])("falls back to defaults on malformed env %s", (raw) => {
    expect(quotasFromEnv({ RATE_LIMIT_QUOTAS_JSON: raw })).toEqual(defaultQuotas());
  });
});

describe("createClientQuotaMiddleware", () => {
  it("allows within burst, emits headers, then 429s with retry metadata", async () => {
    const app = appFor(new MemoryRateLimitStore(), () => 1_000_000, tiny);
    for (let i = 0; i < 4; i++) {
      const res = await request(app).get("/events");
      expect(res.status).toBe(200);
      expect(res.headers["x-quota-tier"]).toBe("default");
      expect(res.headers["ratelimit-limit"]).toBe("2");
      expect(res.headers["x-ratelimit-limit"]).toBe("2");
      expect(Number(res.headers["ratelimit-remaining"])).toBe(3 - i);
    }
    const blocked = await request(app).get("/events");
    expect(blocked.status).toBe(429);
    expect(blocked.body).toMatchObject({ error: "quota_exceeded", tier: "default", quotaCapacity: 2, burstCapacity: 4 });
    expect(blocked.body.retryAfterMs).toBeGreaterThan(0);
    expect(Number(blocked.headers["retry-after"])).toBeGreaterThan(0);
  });

  it("refills after the interval using the injected clock", async () => {
    let now = 2_000_000;
    const app = appFor(new MemoryRateLimitStore(), () => now, tiny);
    for (let i = 0; i < 4; i++) await request(app).get("/events");
    expect((await request(app).get("/events")).status).toBe(429);
    now += 60_000;
    expect((await request(app).get("/events")).status).toBe(200);
  });

  it("resolves tier from header, ignores unknown tiers, falls back to key role", async () => {
    const app = appFor(new MemoryRateLimitStore(), () => 3_000_000);
    const admin = await request(app).get("/events").set("x-quota-tier", "admin");
    expect(admin.headers["x-quota-tier"]).toBe("admin");
    const unknown = await request(app).get("/events").set("x-quota-tier", "platinum");
    expect(unknown.headers["x-quota-tier"]).toBe("default");
    const key = generateKey("quota-suite", "auditor");
    const byKey = await request(app).get("/events").set("x-api-key", key.key);
    expect(byKey.headers["x-quota-tier"]).toBe("auditor");
    const bearer = await request(app).get("/events").set("Authorization", `Bearer ${key.key}`);
    expect(bearer.headers["x-quota-tier"]).toBe("auditor");
    const badKey = await request(app).get("/events").set("x-api-key", "alg_not-a-real-key");
    expect(badKey.headers["x-quota-tier"]).toBe("default");
  });

  it("keeps separate buckets per client key and per forwarded IP", async () => {
    const app = appFor(new MemoryRateLimitStore(), () => 4_000_000, {
      default: { capacity: 1, refillIntervalMs: 60_000, burstMultiplier: 1 },
    });
    expect((await request(app).get("/events").set("x-forwarded-for", "203.0.113.1, 10.0.0.1")).status).toBe(200);
    expect((await request(app).get("/events").set("x-forwarded-for", "203.0.113.2")).status).toBe(200);
    expect((await request(app).get("/events").set("x-forwarded-for", "203.0.113.1")).status).toBe(429);
    expect((await request(app).get("/events").set("x-api-key", "alg_client-a")).status).toBe(200);
    expect((await request(app).get("/events").set("x-api-key", "alg_client-a")).status).toBe(429);
  });

  it("burst capacity never drops below steady capacity", async () => {
    const app = appFor(new MemoryRateLimitStore(), () => 5_000_000, {
      default: { capacity: 3, refillIntervalMs: 60_000, burstMultiplier: 0.5 },
    });
    for (let i = 0; i < 3; i++) expect((await request(app).get("/events")).status).toBe(200);
    const blocked = await request(app).get("/events");
    expect(blocked.status).toBe(429);
    expect(blocked.body.burstCapacity).toBe(3);
  });

  it("forwards store failures to error handling instead of allowing traffic", async () => {
    const failing = {
      get: async () => { throw new Error("store unavailable"); },
      set: async () => { throw new Error("store unavailable"); },
    } as unknown as RateLimitStore;
    const app = appFor(failing, () => 6_000_000, tiny);
    const res = await request(app).get("/events");
    expect(res.status).toBe(500);
    expect(res.body.error).toBeTruthy();
  });
});
