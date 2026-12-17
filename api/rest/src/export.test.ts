import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { createHash } from "crypto";

/**
 * Companion suite for export.ts (#1219).
 *
 * The GraphQL resolver store is replaced with a deterministic in-memory
 * fake via vi.mock, so filtering/pagination arguments, CSV escaping,
 * field projection, integrity proofs, and streaming behaviour are all
 * asserted offline with a fixed clock.
 */

type FakeEvent = Record<string, unknown>;

const store = vi.hoisted(() => ({
  events: [] as Array<Record<string, unknown>>,
  calls: [] as Array<Record<string, unknown>>,
  failOnCall: -1,
}));

vi.mock("../../graphql/src/resolvers", () => ({
  resolvers: {
    Query: {
      events: (
        _parent: unknown,
        args: {
          limit?: number;
          offset?: number;
          filter?: {
            startTime?: number;
            endTime?: number;
            type?: string;
            submitter?: string;
          };
        }
      ) => {
        store.calls.push({ ...args });
        if (store.calls.length === store.failOnCall) {
          throw new Error("resolver exploded");
        }
        const { limit = 50, offset = 0, filter } = args;
        return store.events
          .filter((e) => {
            if (!filter) return true;
            if (filter.startTime !== undefined && (e.timestamp as number) < filter.startTime) return false;
            if (filter.endTime !== undefined && (e.timestamp as number) > filter.endTime) return false;
            if (filter.type !== undefined && e.event_type !== filter.type) return false;
            if (filter.submitter !== undefined && e.submitter !== filter.submitter) return false;
            return true;
          })
          .slice(offset, offset + limit);
      },
    },
  },
}));

import {
  DEFAULT_FIELDS,
  export_events,
  exportCsv,
  exportJson,
  createStreamingExporter,
} from "./export";

const FIXED_NOW = 1_700_000_000_000;

function seed(events: FakeEvent[]) {
  store.events = events;
}

function sampleEvents(): FakeEvent[] {
  return [
    {
      index: 0,
      timestamp: 1000,
      event_type: "payment",
      submitter: "GALICE",
      metadata: "plain",
      event_hash: "hash0",
      prev_hash: "0".repeat(64),
    },
    {
      index: 1,
      timestamp: 2000,
      event_type: "audit",
      submitter: "GBOB",
      metadata: 'needs, "escaping"\nand newlines',
      event_hash: "hash1",
      prev_hash: "hash0",
    },
    {
      index: 2,
      timestamp: 3000,
      event_type: "payment",
      submitter: "GALICE",
      metadata: "",
      event_hash: "hash2",
      prev_hash: "hash1",
    },
  ];
}

beforeEach(() => {
  store.events = [];
  store.calls = [];
  store.failOnCall = -1;
  vi.useFakeTimers();
  vi.setSystemTime(FIXED_NOW);
});

afterEach(() => {
  vi.useRealTimers();
});

describe("DEFAULT_FIELDS", () => {
  it("lists the canonical export columns in order", () => {
    expect(DEFAULT_FIELDS).toEqual([
      "index",
      "timestamp",
      "event_type",
      "submitter",
      "metadata",
      "event_hash",
      "prev_hash",
    ]);
  });
});

describe("exportCsv", () => {
  it("emits a header plus one row per event", () => {
    seed(sampleEvents());
    const result = exportCsv({ format: "csv" });
    const lines = result.data.split("\n");
    expect(lines[0]).toBe(DEFAULT_FIELDS.join(","));
    expect(lines[1]).toBe(
      `0,1000,payment,GALICE,plain,hash0,${"0".repeat(64)}`
    );
    expect(result.contentType).toBe("text/csv; charset=utf-8");
    expect(result.filename).toBe(`audit-events-${FIXED_NOW}.csv`);
    expect(result.progress).toMatchObject({
      total: 3,
      exported: 3,
      percentage: 100,
      status: "completed",
    });
    expect(result.proof).toBeUndefined();
  });

  it("quotes fields containing commas, quotes, and newlines", () => {
    seed(sampleEvents());
    const result = exportCsv({ format: "csv" });
    expect(result.data).toContain('"needs, ""escaping""\nand newlines"');
  });

  it("exports only the header for an empty store", () => {
    const result = exportCsv({ format: "csv" });
    expect(result.data).toBe(DEFAULT_FIELDS.join(","));
    expect(result.progress).toMatchObject({ total: 0, exported: 0 });
  });

  it("honours a field subset and renders missing values as empty", () => {
    seed([{ index: 5, event_hash: "h5" }]);
    const result = exportCsv({
      format: "csv",
      fields: ["index", "submitter", "event_hash"],
    });
    expect(result.data).toBe("index,submitter,event_hash\n5,,h5");
  });

  it("passes filter, limit, and offset through to the resolver", () => {
    seed(sampleEvents());
    const filter = { startTime: 1500, endTime: 2500, type: "audit" };
    const result = exportCsv({ format: "csv", filter, limit: 10, offset: 0 });
    expect(store.calls).toEqual([{ limit: 10, offset: 0, filter }]);
    expect(result.progress.total).toBe(1);
    expect(result.data).toContain("GBOB");
    expect(result.data).not.toContain("GALICE");
  });

  it("defaults to an unbounded fetch when no limit is given", () => {
    seed(sampleEvents());
    exportCsv({ format: "csv" });
    expect(store.calls[0]).toMatchObject({ limit: 1_000_000, offset: 0 });
  });

  it("appends an integrity proof comment when requested", () => {
    seed(sampleEvents());
    const filter = { type: "payment" };
    const result = exportCsv({ format: "csv", filter, includeProof: true });
    const expectedHash = createHash("sha256")
      .update("hash0")
      .update("hash2")
      .digest("hex");
    expect(result.proof).toEqual({
      eventCount: 2,
      exportHash: expectedHash,
      generatedAt: FIXED_NOW,
      appliedFilter: filter,
    });
    expect(result.data).toContain("# integrity_proof,");
    expect(result.data).toContain(expectedHash);
  });
});

describe("exportJson", () => {
  it("wraps projected events with a total", () => {
    seed(sampleEvents());
    const result = exportJson({ format: "json" });
    const payload = JSON.parse(result.data);
    expect(payload.total).toBe(3);
    expect(payload.data[0]).toEqual(sampleEvents()[0]);
    expect(payload.integrity_proof).toBeUndefined();
    expect(result.contentType).toBe("application/json; charset=utf-8");
    expect(result.filename).toBe(`audit-events-${FIXED_NOW}.json`);
    expect(result.progress.status).toBe("completed");
  });

  it("projects only the requested fields", () => {
    seed(sampleEvents());
    const result = exportJson({
      format: "json",
      fields: ["index", "event_hash"],
    });
    const payload = JSON.parse(result.data);
    expect(payload.data).toEqual([
      { index: 0, event_hash: "hash0" },
      { index: 1, event_hash: "hash1" },
      { index: 2, event_hash: "hash2" },
    ]);
  });

  it("filters by submitter and time range", () => {
    seed(sampleEvents());
    const result = exportJson({
      format: "json",
      filter: { submitter: "GALICE", startTime: 2500 },
    });
    const payload = JSON.parse(result.data);
    expect(payload.total).toBe(1);
    expect(payload.data[0].index).toBe(2);
  });

  it("embeds the integrity proof when requested", () => {
    seed(sampleEvents());
    const result = exportJson({ format: "json", includeProof: true });
    const payload = JSON.parse(result.data);
    const expectedHash = createHash("sha256")
      .update("hash0hash1hash2")
      .digest("hex");
    expect(payload.integrity_proof).toMatchObject({
      eventCount: 3,
      exportHash: expectedHash,
      generatedAt: FIXED_NOW,
    });
    expect(result.proof?.exportHash).toBe(expectedHash);
  });

  it("hashes an empty export deterministically", () => {
    const result = exportJson({ format: "json", includeProof: true });
    expect(result.proof).toMatchObject({
      eventCount: 0,
      exportHash: createHash("sha256").digest("hex"),
    });
    expect(JSON.parse(result.data)).toMatchObject({ data: [], total: 0 });
  });
});

describe("export_events dispatch", () => {
  it("dispatches to CSV and JSON by format", () => {
    seed(sampleEvents());
    expect(export_events({ format: "csv" }).contentType).toContain("text/csv");
    expect(export_events({ format: "json" }).contentType).toContain(
      "application/json"
    );
  });

  it("returns streaming metadata without buffered data when stream=true", () => {
    seed(sampleEvents());
    const result = export_events({ format: "json", stream: true });
    expect(result.data).toBe("");
    expect(result.filename).toBe(`audit-events-${FIXED_NOW}.json`);
    expect(result.progress.status).toBe("running");
    // Nothing was fetched yet: streaming is lazy.
    expect(store.calls).toEqual([]);
  });
});

describe("createStreamingExporter", () => {
  async function collect(options: Parameters<typeof createStreamingExporter>[0]) {
    const exporter = createStreamingExporter(options);
    const chunks: string[] = [];
    for await (const chunk of exporter.generate()) {
      chunks.push(chunk);
    }
    return { exporter, text: chunks.join("") };
  }

  it("streams CSV with header, rows, and completed progress", async () => {
    seed(sampleEvents());
    const { exporter, text } = await collect({ format: "csv" });
    const lines = text.trimEnd().split("\n");
    expect(lines[0]).toBe(DEFAULT_FIELDS.join(","));
    expect(text).toContain('"needs, ""escaping""\nand newlines"');
    expect(exporter.progress).toMatchObject({
      exported: 3,
      percentage: 100,
      status: "completed",
      completedAt: FIXED_NOW,
    });
  });

  it("streams JSON that parses back to the buffered shape", async () => {
    seed(sampleEvents());
    const { text } = await collect({ format: "json" });
    const payload = JSON.parse(text);
    expect(payload.total).toBe(3);
    expect(payload.data.map((e: FakeEvent) => e.index)).toEqual([0, 1, 2]);
  });

  it("streams an empty JSON export", async () => {
    const { exporter, text } = await collect({ format: "json" });
    expect(JSON.parse(text)).toEqual({ data: [], total: 0 });
    expect(exporter.progress).toMatchObject({ exported: 0, status: "completed" });
  });

  it("respects the streaming limit and offset", async () => {
    seed(sampleEvents());
    const { exporter, text } = await collect({
      format: "json",
      limit: 1,
      offset: 1,
    });
    const payload = JSON.parse(text);
    expect(payload.data).toHaveLength(1);
    expect(payload.data[0].index).toBe(1);
    expect(exporter.progress.exported).toBe(1);
  });

  it("appends streaming integrity proofs in both formats", async () => {
    seed(sampleEvents());
    const expectedHash = createHash("sha256")
      .update("hash0hash1hash2")
      .digest("hex");

    const json = await collect({ format: "json", includeProof: true });
    expect(JSON.parse(json.text).integrity_proof).toMatchObject({
      eventCount: 3,
      exportHash: expectedHash,
      generatedAt: FIXED_NOW,
    });

    const csv = await collect({ format: "csv", includeProof: true });
    expect(csv.text).toContain("# integrity_proof,");
    expect(csv.text).toContain(expectedHash);
  });

  it("marks progress failed and rethrows when the resolver errors", async () => {
    seed(sampleEvents());
    store.failOnCall = 1;
    const exporter = createStreamingExporter({ format: "json" });
    await expect(async () => {
      for await (const _chunk of exporter.generate()) {
        // drain
      }
    }).rejects.toThrow("resolver exploded");
    expect(exporter.progress.status).toBe("failed");
    expect(exporter.progress.error).toBe("resolver exploded");
  });
});
