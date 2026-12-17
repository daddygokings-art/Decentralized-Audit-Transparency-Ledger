import { describe, expect, it, vi } from "vitest";
import { DataLoader } from "../src/dataloader";

describe("DataLoader", () => {
  it("batches and deduplicates keys while preserving order", async () => {
    const batches: string[][] = [];
    const loader = new DataLoader<string, number>(async (keys) => {
      batches.push([...keys]);
      return keys.map((key) => Number(key) * 2);
    });
    const values = await Promise.all([loader.load("1"), loader.load("2"), loader.load("1")]);
    expect(values).toEqual([2, 4, 2]);
    expect(batches).toEqual([["1", "2"]]);
  });

  it("caches successful loads and supports explicit invalidation", async () => {
    let calls = 0;
    const loader = new DataLoader<string, string>(async (keys) => {
      calls += 1;
      return keys.map((key) => `${key}-${calls}`);
    });
    expect(await loader.load("event-1")).toBe("event-1-1");
    expect(await loader.load("event-1")).toBe("event-1-1");
    expect(calls).toBe(1);
    loader.clear("event-1");
    expect(await loader.load("event-1")).toBe("event-1-2");
    expect(calls).toBe(2);
  });

  it("rejects failed loads and allows a retry", async () => {
    let attempt = 0;
    const loader = new DataLoader<string, string>(async (keys) => {
      attempt += 1;
      if (attempt === 1) return [new Error("temporary failure")];
      return keys.map((key) => key);
    });
    await expect(loader.load("event-1")).rejects.toThrow("temporary failure");
    expect(await loader.load("event-1")).toBe("event-1");
    expect(attempt).toBe(2);
  });

  it("loadMany resolves per-key errors instead of rejecting the whole batch", async () => {
    const loader = new DataLoader<string, string>(async (keys) =>
      keys.map((key) => (key === "bad" ? new Error("missing") : key.toUpperCase())),
    );
    const results = await loader.loadMany(["ok", "bad", "also-ok"]);
    expect(results[0]).toBe("OK");
    expect(results[1]).toBeInstanceOf(Error);
    expect((results[1] as Error).message).toBe("missing");
    expect(results[2]).toBe("ALSO-OK");
  });

  it("loadMany with no keys resolves empty without calling the batch function", async () => {
    const batch = vi.fn(async (keys: readonly string[]) => keys.map((k) => k));
    const loader = new DataLoader<string, string>(batch);
    await expect(loader.loadMany([])).resolves.toEqual([]);
    expect(batch).not.toHaveBeenCalled();
  });

  it("rejects every queued key when the batch function throws, then recovers", async () => {
    let attempt = 0;
    const loader = new DataLoader<string, string>(async (keys) => {
      attempt += 1;
      if (attempt === 1) throw new Error("upstream down");
      return keys.map((key) => key);
    });
    const first = loader.load("a");
    const second = loader.load("b");
    await expect(first).rejects.toThrow("upstream down");
    await expect(second).rejects.toThrow("upstream down");
    await expect(loader.load("a")).resolves.toBe("a");
  });

  it("rejects when the batch returns the wrong number of values", async () => {
    const loader = new DataLoader<string, string>(async () => ["only-one"]);
    const first = loader.load("a");
    const second = loader.load("b");
    await expect(first).rejects.toThrow("returned 1 values for 2 keys");
    await expect(second).rejects.toThrow("returned 1 values for 2 keys");
  });

  it("clearAll drops every cached value", async () => {
    let calls = 0;
    const loader = new DataLoader<string, number>(async (keys) => {
      calls += 1;
      return keys.map(() => calls);
    });
    await loader.loadMany(["a", "b"]);
    loader.clearAll();
    await expect(loader.load("a")).resolves.toBe(2);
    expect(calls).toBe(2);
  });

  it("dispatches separate batches for loads in separate microtasks", async () => {
    const batches: string[][] = [];
    const loader = new DataLoader<string, string>(async (keys) => {
      batches.push([...keys]);
      return keys.map((key) => key);
    });
    await loader.load("first");
    await loader.load("second");
    expect(batches).toEqual([["first"], ["second"]]);
  });

  it("supports non-string keys by identity", async () => {
    const key = { id: 1 };
    const batch = vi.fn(async (keys: readonly object[]) => keys.map(() => "value"));
    const loader = new DataLoader<object, string>(batch);
    await expect(loader.load(key)).resolves.toBe("value");
    await expect(loader.load(key)).resolves.toBe("value");
    expect(batch).toHaveBeenCalledTimes(1);
  });
});
