import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import express from "express";
import request from "supertest";
import {
  EVENT_CACHE_PREFIX,
  MemoryCacheStore,
  RedisCacheStore,
  MemcachedCacheStore,
  createCacheStore,
  defaultCacheTtlSeconds,
  warmEventCache,
  invalidateEventCache,
  cacheKeyFor,
  createCacheBackedMiddleware,
  CacheEntry,
  CacheStore,
} from "./eventCache";

/**
 * Companion suite for eventCache.ts (#1218).
 *
 * Every backend is exercised through an injected fake client (or the
 * in-memory store), env-driven selection is pinned with stubbed
 * environment variables, and TTL expiry runs under fake timers — no
 * network, Redis, Memcached, or wall-clock dependency.
 */

const entry = (value = "{}"): CacheEntry => ({
  value,
  contentType: "application/json; charset=utf-8",
  createdAt: 1_700_000_000_000,
});

function fakeRedis() {
  const data = new Map<string, string>();
  const calls: Array<[string, ...unknown[]]> = [];
  return {
    data,
    calls,
    async get(key: string) {
      calls.push(["get", key]);
      return data.get(key) ?? null;
    },
    async setex(key: string, seconds: number, value: string) {
      calls.push(["setex", key, seconds]);
      data.set(key, value);
      return "OK";
    },
    async del(...keys: string[]) {
      calls.push(["del", ...keys]);
      let n = 0;
      for (const k of keys) if (data.delete(k)) n++;
      return n;
    },
    async keys(pattern: string) {
      calls.push(["keys", pattern]);
      const prefix = pattern.replace(/\*$/, "");
      return Array.from(data.keys()).filter((k) => k.startsWith(prefix));
    },
  };
}

function fakeMemcached() {
  const data = new Map<string, unknown>();
  return {
    data,
    flushed: false,
    async get(key: string) {
      return data.get(key) ?? null;
    },
    async set(key: string, value: unknown, _lifetime: number) {
      data.set(key, value);
    },
    async del(key: string) {
      data.delete(key);
    },
    async flush() {
      this.flushed = true;
      data.clear();
    },
  };
}

beforeEach(() => {
  vi.stubEnv("CACHE_BACKEND", "");
  vi.stubEnv("CACHE_TTL_SECONDS", "");
  vi.stubEnv("REDIS_CACHE_KEY_PREFIX", "");
});

afterEach(() => {
  vi.unstubAllEnvs();
  vi.useRealTimers();
});

describe("constants and key derivation", () => {
  it("namespaces every entry under the event-cache prefix", () => {
    expect(EVENT_CACHE_PREFIX).toBe("audit:event-cache:");
  });

  it("derives cache keys from the full original URL", () => {
    const req = { originalUrl: "/v1/events?limit=5" } as never;
    expect(cacheKeyFor(req)).toBe("audit:event-cache:/v1/events?limit=5");
  });
});

describe("defaultCacheTtlSeconds", () => {
  it("defaults to 30 when unset", () => {
    expect(defaultCacheTtlSeconds()).toBe(30);
  });

  it("honours a positive configured TTL", () => {
    vi.stubEnv("CACHE_TTL_SECONDS", "120");
    expect(defaultCacheTtlSeconds()).toBe(120);
  });

  it.each(["0", "-5", "not-a-number"])(
    "falls back to 30 for invalid TTL %s",
    (value) => {
      vi.stubEnv("CACHE_TTL_SECONDS", value);
      expect(defaultCacheTtlSeconds()).toBe(30);
    }
  );
});

describe("createCacheStore", () => {
  it("selects the memory store by default", () => {
    const store = createCacheStore();
    expect(store).toBeInstanceOf(MemoryCacheStore);
    expect(store.name).toBe("memory");
  });

  it("falls back to memory for unknown backends", () => {
    vi.stubEnv("CACHE_BACKEND", "carrier-pigeon");
    expect(createCacheStore()).toBeInstanceOf(MemoryCacheStore);
  });
});

describe("MemoryCacheStore", () => {
  it("round-trips, overwrites, deletes, and clears entries", async () => {
    const store = new MemoryCacheStore();
    await store.set("k", entry('{"v":1}'), 60);
    expect((await store.get("k"))?.value).toBe('{"v":1}');
    await store.set("k", entry('{"v":2}'), 60);
    expect((await store.get("k"))?.value).toBe('{"v":2}');
    await store.delete("k");
    expect(await store.get("k")).toBeNull();
    await store.set("a", entry(), 60);
    await store.clear();
    expect(await store.get("a")).toBeNull();
  });

  it("misses unknown keys and reports healthy", async () => {
    const store = new MemoryCacheStore();
    expect(await store.get("missing")).toBeNull();
    const health = await store.health();
    expect(health.ok).toBe(true);
    expect(health.latencyMs).toBeGreaterThanOrEqual(0);
  });

  it("expires entries once their TTL elapses (fake clock)", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_700_000_000_000);
    const store = new MemoryCacheStore();
    await store.set("k", entry(), 10);
    vi.advanceTimersByTime(9_999);
    expect(await store.get("k")).not.toBeNull();
    vi.advanceTimersByTime(1);
    expect(await store.get("k")).toBeNull();
  });

  it("treats a zero TTL as already expired", async () => {
    const store = new MemoryCacheStore();
    await store.set("k", entry(), 0);
    expect(await store.get("k")).toBeNull();
  });

  it("deletes only matching prefixes and reports the count", async () => {
    const store = new MemoryCacheStore();
    await store.set(EVENT_CACHE_PREFIX + "a", entry(), 60);
    await store.set(EVENT_CACHE_PREFIX + "b", entry(), 60);
    await store.set("other:a", entry(), 60);
    expect(await store.deleteByPrefix(EVENT_CACHE_PREFIX)).toBe(2);
    expect(await store.deleteByPrefix(EVENT_CACHE_PREFIX)).toBe(0);
    expect(await store.get("other:a")).not.toBeNull();
  });
});

describe("RedisCacheStore (injected fake client)", () => {
  it("round-trips entries as JSON with the TTL via setex", async () => {
    const client = fakeRedis();
    const store = new RedisCacheStore(client as never);
    expect(store.name).toBe("redis");
    await store.set("k", entry('{"a":1}'), 45);
    expect(client.calls).toContainEqual(["setex", "k", 45]);
    expect(JSON.parse(client.data.get("k")!)).toEqual(entry('{"a":1}'));
    expect(await store.get("k")).toEqual(entry('{"a":1}'));
  });

  it("applies the configured key prefix to every operation", async () => {
    vi.stubEnv("REDIS_CACHE_KEY_PREFIX", "tenant1:");
    const client = fakeRedis();
    const store = new RedisCacheStore(client as never);
    await store.set("k", entry(), 30);
    expect(client.data.has("tenant1:k")).toBe(true);
    expect(await store.get("k")).not.toBeNull();
    await store.delete("k");
    expect(client.data.size).toBe(0);
  });

  it("treats missing and malformed payloads as misses", async () => {
    const client = fakeRedis();
    const store = new RedisCacheStore(client as never);
    expect(await store.get("missing")).toBeNull();
    client.data.set("broken", "{not json");
    expect(await store.get("broken")).toBeNull();
  });

  it("deletes by prefix and reports zero when nothing matches", async () => {
    const client = fakeRedis();
    const store = new RedisCacheStore(client as never);
    expect(await store.deleteByPrefix(EVENT_CACHE_PREFIX)).toBe(0);
    await store.set(EVENT_CACHE_PREFIX + "a", entry(), 30);
    await store.set(EVENT_CACHE_PREFIX + "b", entry(), 30);
    await store.set("other", entry(), 30);
    expect(await store.deleteByPrefix(EVENT_CACHE_PREFIX)).toBe(2);
    expect(await store.get("other")).not.toBeNull();
  });

  it("clears everything under its prefix", async () => {
    const client = fakeRedis();
    const store = new RedisCacheStore(client as never);
    await store.set("a", entry(), 30);
    await store.set("b", entry(), 30);
    await store.clear();
    expect(client.data.size).toBe(0);
  });

  it("reports unhealthy when the client throws", async () => {
    const failing = {
      ...fakeRedis(),
      async get(): Promise<string | null> {
        throw new Error("connection refused");
      },
    };
    const store = new RedisCacheStore(failing as never);
    expect((await store.health()).ok).toBe(false);
  });
});

describe("MemcachedCacheStore (injected fake client)", () => {
  it("round-trips entries and deletes by key", async () => {
    const client = fakeMemcached();
    const store = new MemcachedCacheStore(client as never);
    expect(store.name).toBe("memcached");
    await store.set("k", entry('{"m":1}'), 30);
    expect(await store.get("k")).toEqual(entry('{"m":1}'));
    await store.delete("k");
    expect(await store.get("k")).toBeNull();
  });

  it("treats missing and malformed payloads as misses", async () => {
    const client = fakeMemcached();
    const store = new MemcachedCacheStore(client as never);
    expect(await store.get("missing")).toBeNull();
    client.data.set("broken", "not json at all");
    expect(await store.get("broken")).toBeNull();
  });

  it("reports zero for prefix deletes (no server-side support)", async () => {
    const client = fakeMemcached();
    const store = new MemcachedCacheStore(client as never);
    await store.set(EVENT_CACHE_PREFIX + "a", entry(), 30);
    expect(await store.deleteByPrefix(EVENT_CACHE_PREFIX)).toBe(0);
    // Entry survives: callers must fall back to key-level invalidation.
    expect(await store.get(EVENT_CACHE_PREFIX + "a")).not.toBeNull();
  });

  it("flushes on clear and reports health from the client", async () => {
    const client = fakeMemcached();
    const store = new MemcachedCacheStore(client as never);
    await store.set("k", entry(), 30);
    await store.clear();
    expect(client.flushed).toBe(true);
    expect(await store.get("k")).toBeNull();
    expect((await store.health()).ok).toBe(true);
  });

  it("reports unhealthy when the client throws", async () => {
    const failing = {
      ...fakeMemcached(),
      async get(): Promise<unknown> {
        throw new Error("no servers available");
      },
    };
    const store = new MemcachedCacheStore(failing as never);
    expect((await store.health()).ok).toBe(false);
  });
});

describe("warmEventCache / invalidateEventCache", () => {
  it("pre-fills entries under the prefix with defaults applied", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_700_000_000_000);
    const store = new MemoryCacheStore();
    const warmed = await warmEventCache(store, [
      { key: "/v1/events", value: '{"data":[]}' },
      { key: "/v1/stats", value: "{}", contentType: "text/plain", ttlSeconds: 5 },
    ]);
    expect(warmed).toBe(2);
    const first = await store.get(EVENT_CACHE_PREFIX + "/v1/events");
    expect(first?.value).toBe('{"data":[]}');
    expect(first?.contentType).toBe("application/json; charset=utf-8");
    expect(first?.createdAt).toBe(1_700_000_000_000);
    const second = await store.get(EVENT_CACHE_PREFIX + "/v1/stats");
    expect(second?.contentType).toBe("text/plain");
    // The per-entry TTL wins over the default.
    vi.advanceTimersByTime(5_000);
    expect(await store.get(EVENT_CACHE_PREFIX + "/v1/stats")).toBeNull();
    expect(await store.get(EVENT_CACHE_PREFIX + "/v1/events")).not.toBeNull();
  });

  it("warms zero entries for an empty list", async () => {
    expect(await warmEventCache(new MemoryCacheStore(), [])).toBe(0);
  });

  it("propagates backend failures instead of swallowing them", async () => {
    const broken: CacheStore = {
      name: "broken",
      get: async () => null,
      set: async () => {
        throw new Error("write failed");
      },
      delete: async () => {},
      deleteByPrefix: async () => 0,
      clear: async () => {},
      health: async () => ({ ok: false, latencyMs: 0 }),
    };
    await expect(
      warmEventCache(broken, [{ key: "k", value: "{}" }])
    ).rejects.toThrow("write failed");
  });

  it("invalidates the whole event cache by default", async () => {
    const store = new MemoryCacheStore();
    await warmEventCache(store, [{ key: "a", value: "1" }, { key: "b", value: "2" }]);
    await store.set("unrelated", entry(), 60);
    expect(await invalidateEventCache(store)).toBe(2);
    expect(await store.get("unrelated")).not.toBeNull();
  });

  it("invalidates only the requested sub-prefix", async () => {
    const store = new MemoryCacheStore();
    await warmEventCache(store, [
      { key: "/v1/events", value: "1" },
      { key: "/v1/stats", value: "2" },
    ]);
    expect(
      await invalidateEventCache(store, EVENT_CACHE_PREFIX + "/v1/events")
    ).toBe(1);
    expect(await store.get(EVENT_CACHE_PREFIX + "/v1/stats")).not.toBeNull();
  });
});

describe("createCacheBackedMiddleware", () => {
  function buildApp(store: CacheStore) {
    const app = express();
    app.use(createCacheBackedMiddleware(store));
    app.get("/v1/events", (_req, res) => res.json({ data: ["fresh"] }));
    app.get("/v1/events/:index", (req, res) =>
      res.json({ index: req.params.index })
    );
    app.post("/v1/events", (_req, res) => res.json({ created: true }));
    app.get("/unrelated", (_req, res) => res.json({ ok: true }));
    app.use(
      (
        err: Error,
        _req: express.Request,
        res: express.Response,
        _next: express.NextFunction
      ) => {
        res.status(500).json({ error: err.message });
      }
    );
    return app;
  }

  it("serves MISS then HIT for cacheable GET routes", async () => {
    const app = buildApp(new MemoryCacheStore());
    const first = await request(app).get("/v1/events");
    expect(first.status).toBe(200);
    expect(first.headers["x-cache-status"]).toBe("MISS");
    expect(first.headers["cache-control"]).toContain("max-age=30");
    expect(first.body).toEqual({ data: ["fresh"] });

    const second = await request(app).get("/v1/events");
    expect(second.headers["x-cache-status"]).toBe("HIT");
    expect(second.body).toEqual({ data: ["fresh"] });
  });

  it("uses the longer TTL for single-event routes", async () => {
    const app = buildApp(new MemoryCacheStore());
    const res = await request(app).get("/v1/events/7");
    expect(res.headers["x-cache-status"]).toBe("MISS");
    expect(res.headers["cache-control"]).toContain("max-age=300");
    expect(res.body).toEqual({ index: "7" });
  });

  it("bypasses non-GET requests and unmatched routes", async () => {
    const app = buildApp(new MemoryCacheStore());
    const post = await request(app).post("/v1/events");
    expect(post.status).toBe(200);
    expect(post.headers["x-cache-status"]).toBeUndefined();
    const other = await request(app).get("/unrelated");
    expect(other.status).toBe(200);
    expect(other.headers["x-cache-status"]).toBeUndefined();
  });

  it("marks BYPASS and forwards the error when the backend fails", async () => {
    const broken: CacheStore = {
      name: "broken",
      get: async () => {
        throw new Error("backend down");
      },
      set: async () => {},
      delete: async () => {},
      deleteByPrefix: async () => 0,
      clear: async () => {},
      health: async () => ({ ok: false, latencyMs: 0 }),
    };
    const res = await request(buildApp(broken)).get("/v1/events");
    expect(res.status).toBe(500);
    expect(res.headers["x-cache-status"]).toBe("BYPASS");
    expect(res.body).toEqual({ error: "backend down" });
  });
});
