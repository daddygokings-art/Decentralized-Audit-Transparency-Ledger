import { describe, it, expect } from "vitest";
import express from "express";
import request from "supertest";
import { createAggregationRouter, type MaterializedWindowData, type StoredAggregationView } from "./aggregation";

const app = express();
app.use(express.json());
app.use(createAggregationRouter());

let seq = 0;
const uid = () => `view-${++seq}-${Math.random().toString(36).slice(2, 8)}`;
async function createView(overrides: Record<string, unknown> = {}) {
  const viewId = uid();
  const res = await request(app).post("/aggregation/views").send({
    viewId, eventType: "transfer", windowType: { type: "Tumbling", windowSizeSeconds: 60 }, ...overrides,
  });
  return { viewId, res };
}

describe("aggregation router", () => {
  it("creates a view with defaults and lists/gets it", async () => {
    const { viewId, res } = await createView();
    expect(res.status).toBe(201);
    expect(res.body).toMatchObject({ status: "created", viewId, version: 1 });
    expect(res.body.config.metric).toBe("All");

    const list = await request(app).get("/aggregation/views");
    expect(list.status).toBe(200);
    expect(list.body.views.some((v: any) => v.viewId === viewId && v.activeWindows === 0)).toBe(true);

    const got = await request(app).get(`/aggregation/views/${viewId}`);
    expect(got.status).toBe(200);
    expect(got.body.totalWindows).toBe(0);
    expect(got.body.config.eventType).toBe("transfer");
  });

  it("rejects duplicate view ids with 409", async () => {
    const { viewId } = await createView();
    const dup = await request(app).post("/aggregation/views").send({
      viewId, eventType: "x", windowType: { type: "Session", inactivityGapSeconds: 30 },
    });
    expect(dup.status).toBe(409);
    expect(dup.body.error).toContain(viewId);
  });

  it.each([
    [{}, "empty body"],
    [{ viewId: "", eventType: "x", windowType: { type: "Tumbling", windowSizeSeconds: 60 } }, "empty viewId"],
    [{ viewId: "v", eventType: "x", metric: "Median", windowType: { type: "Tumbling", windowSizeSeconds: 60 } }, "bad metric"],
    [{ viewId: "v", eventType: "x", windowType: { type: "Tumbling", windowSizeSeconds: 0 } }, "non-positive window"],
    [{ viewId: "v", eventType: "x", windowType: { type: "Hopping", windowSizeSeconds: 60 } }, "hopping missing hop"],
    [{ viewId: "v", eventType: "x", windowType: { type: "Sliding", windowSizeSeconds: 60 } }, "unknown window type"],
    [{ viewId: "v", eventType: "x", version: 0, windowType: { type: "Session", inactivityGapSeconds: 5 } }, "bad version"],
  ])("rejects malformed create payload (%s)", async (body) => {
    const res = await request(app).post("/aggregation/views").send(body as object);
    expect(res.status).toBe(400);
    expect(res.body.error).toBeDefined();
  });

  it("404s unknown views on get, record, query and migrate", async () => {
    expect((await request(app).get("/aggregation/views/nope")).status).toBe(404);
    expect((await request(app).post("/aggregation/views/nope/events").send({ value: 1 })).status).toBe(404);
    expect((await request(app).get("/aggregation/views/nope/query")).status).toBe(404);
    const mig = await request(app).post("/aggregation/views/nope/migrate").send({
      newVersion: 2, newConfig: { viewId: "nope", eventType: "x", windowType: { type: "Tumbling", windowSizeSeconds: 60 } },
    });
    expect(mig.status).toBe(404);
  });

  it("materializes tumbling windows with count/sum/min/max/avg", async () => {
    const { viewId } = await createView();
    for (const [value, timestamp] of [[10, 61], [20, 90], [-5, 119]] as const) {
      const r = await request(app).post(`/aggregation/views/${viewId}/events`).send({ value, timestamp });
      expect(r.status).toBe(200);
      expect(r.body.windowStart).toBe(60);
      expect(r.body.windowEnd).toBe(120);
    }
    const q = await request(app).get(`/aggregation/views/${viewId}/query`);
    expect(q.body.results).toHaveLength(1);
    const w: MaterializedWindowData = q.body.results[0];
    expect(w).toMatchObject({ windowStart: 60, windowEnd: 120, count: 3, sum: 25, min: -5, max: 20, version: 1 });
    expect(w.avg).toBeCloseTo(25 / 3);
    expect(w.lastUpdatedAt).toBe(119);
  });

  it("separates events into distinct windows and filters/sorts query ranges", async () => {
    const { viewId } = await createView();
    for (const ts of [180, 0, 60]) {
      await request(app).post(`/aggregation/views/${viewId}/events`).send({ value: 1, timestamp: ts });
    }
    const all = await request(app).get(`/aggregation/views/${viewId}/query`);
    expect(all.body.results.map((r: any) => r.windowStart)).toEqual([0, 60, 180]);
    const ranged = await request(app).get(`/aggregation/views/${viewId}/query?from=60&to=60`);
    expect(ranged.body.results.map((r: any) => r.windowStart)).toEqual([60]);
    const empty = await request(app).get(`/aggregation/views/${viewId}/query?from=1000&to=2000`);
    expect(empty.body.results).toEqual([]);
  });

  it("computes hopping and session window boundaries", async () => {
    const hop = await createView({ windowType: { type: "Hopping", windowSizeSeconds: 120, hopSizeSeconds: 30 } });
    const hr = await request(app).post(`/aggregation/views/${hop.viewId}/events`).send({ value: 2, timestamp: 95 });
    expect(hr.body).toMatchObject({ windowStart: 90, windowEnd: 210 });

    const ses = await createView({ windowType: { type: "Session", inactivityGapSeconds: 45 } });
    const sr = await request(app).post(`/aggregation/views/${ses.viewId}/events`).send({ value: 2, timestamp: 100 });
    expect(sr.body).toMatchObject({ windowStart: 90, windowEnd: 135 });
  });

  it.each([{}, { value: "5" }, { value: 1, timestamp: -1 }, { value: 1, timestamp: 1.5 }])(
    "rejects malformed event payload %j", async (body) => {
      const { viewId } = await createView();
      const res = await request(app).post(`/aggregation/views/${viewId}/events`).send(body);
      expect(res.status).toBe(400);
    });

  it("migrates to a higher version and restamps windows", async () => {
    const { viewId } = await createView({ version: 2 });
    await request(app).post(`/aggregation/views/${viewId}/events`).send({ value: 4, timestamp: 10 });
    const mig = await request(app).post(`/aggregation/views/${viewId}/migrate`).send({
      newVersion: 3,
      newConfig: { viewId, eventType: "transfer", metric: "Sum", windowType: { type: "Tumbling", windowSizeSeconds: 30 } },
    });
    expect(mig.status).toBe(200);
    expect(mig.body).toMatchObject({ status: "migrated", viewId, newVersion: 3 });
    const q = await request(app).get(`/aggregation/views/${viewId}/query`);
    expect(q.body.version).toBe(3);
    expect(q.body.results[0].version).toBe(3);
  });

  it("rejects non-increasing migration versions and malformed migrate bodies", async () => {
    const { viewId } = await createView({ version: 2 });
    const cfg = { viewId, eventType: "transfer", windowType: { type: "Tumbling", windowSizeSeconds: 60 } };
    for (const newVersion of [2, 1]) {
      const res = await request(app).post(`/aggregation/views/${viewId}/migrate`).send({ newVersion, newConfig: cfg });
      expect(res.status).toBe(400);
      expect(res.body.error).toContain("greater");
    }
    expect((await request(app).post(`/aggregation/views/${viewId}/migrate`).send({})).status).toBe(400);
    expect((await request(app).post(`/aggregation/views/${viewId}/migrate`).send({ newVersion: 3 })).status).toBe(400);
  });

  it("StoredAggregationView shape holds config, windows map and createdAt", () => {
    const view: StoredAggregationView = {
      config: { viewId: "v", eventType: "e", metric: "All", windowType: { type: "Tumbling", windowSizeSeconds: 60 }, version: 1 },
      windows: new Map(), createdAt: "2026-01-01T00:00:00.000Z",
    };
    expect(view.windows.size).toBe(0);
    expect(view.config.metric).toBe("All");
  });
});
