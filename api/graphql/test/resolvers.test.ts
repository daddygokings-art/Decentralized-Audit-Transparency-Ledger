import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../../rest/src/webhooks", () => ({
  deliverEvent: vi.fn(async () => []),
}));

import { Role } from "../src/auth";
import { resetGovernance } from "../src/governance";
import {
  EVENT_LOGGED,
  createEventLoaders,
  pubsub,
  publishEventLogged,
  resetEvents,
  resolvers,
  type EventRecord,
} from "../src/resolvers";

const viewer = { role: Role.Viewer };
const auditor = { role: Role.Auditor };
const admin = { role: Role.Admin, address: "GADMIN" };

function event(overrides: Partial<EventRecord> = {}): EventRecord {
  return {
    id: "0",
    index: 0,
    timestamp: 100,
    event_type: "payment",
    submitter: "GALICE",
    metadata: "invoice-001",
    event_hash: "a".repeat(64),
    prev_hash: "0".repeat(64),
    ...overrides,
  };
}

function log(metadata = "invoice-001", eventType = "payment", submitter = "GALICE") {
  return resolvers.Mutation.logEvent(null, { submitter, eventType, metadata }, { apiKey: "test-key" });
}

describe("resolvers", () => {
  beforeEach(() => {
    resetEvents();
    resetGovernance();
    process.env.API_KEY = "test-key";
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-01-01T00:00:00Z"));
  });

  afterEach(() => {
    vi.useRealTimers();
    delete process.env.API_KEY;
  });

  it("exports the pubsub channel name and publishes deterministically", async () => {
    expect(EVENT_LOGGED).toBe("EVENT_LOGGED");
    const iterator = pubsub.asyncIterableIterator(EVENT_LOGGED);
    const next = iterator.next();
    await publishEventLogged(event());
    await expect(next).resolves.toMatchObject({ value: { eventLogged: { id: "0" } } });
    await iterator.return?.();
  });

  it("creates loaders for present, missing, empty, and grouped keys", async () => {
    const source = [event(), event({ id: "1", index: 1, submitter: "GBOB" }), event({ id: "2", index: 2 })];
    const loaders = createEventLoaders(source);
    await expect(loaders.byId.loadMany(["2", "missing", "0"])).resolves.toEqual([source[2], null, source[0]]);
    await expect(loaders.bySubmitter.loadMany(["GALICE", "GNONE", ""])).resolves.toEqual([
      [source[0], source[2]],
      [],
      [],
    ]);
    const empty = createEventLoaders([]);
    await expect(empty.byId.load("0")).resolves.toBeNull();
    await expect(empty.bySubmitter.load("GALICE")).resolves.toEqual([]);
  });

  it("logs chained events, filters/searches them, and resets the store", () => {
    const first = log();
    const second = log("refund-002", "refund", "GBOB");
    expect(first).toMatchObject({ id: "0", index: 0, timestamp: 1767225600, prev_hash: "0".repeat(64) });
    expect(second.prev_hash).toBe(first.event_hash);
    expect(resolvers.Query.events(null, { limit: 1, offset: 1 })).toEqual([second]);
    expect(resolvers.Query.events(null, { filter: { type: "PAYMENT", submitter: "ali", metadata: "INVOICE", startTime: 1767225600, endTime: 1767225600 } })).toEqual([first]);
    expect(resolvers.Query.events(null, { filter: { type: "missing" } })).toEqual([]);
    expect(resolvers.Query.searchEvents(null, { query: "REFUND" })).toEqual([second]);
    expect(resolvers.Query.searchEvents(null, { query: "" })).toHaveLength(2);
    resetEvents();
    expect(resolvers.Query.events(null, {})).toEqual([]);
  });

  it("enforces roles and returns null for missing events", () => {
    log();
    expect(() => resolvers.Query.event(null, { index: 0 }, {})).toThrow("Forbidden");
    expect(resolvers.Query.event(null, { index: 99 }, viewer)).toBeNull();
    expect(resolvers.Query.eventByType(null, { type: "payment", typeIndex: 0 }, viewer)?.index).toBe(0);
    expect(resolvers.Query.eventByType(null, { type: "payment", typeIndex: 9 }, viewer)).toBeNull();
    expect(() => resolvers.Query.statistics(null, {}, viewer)).toThrow("Forbidden");
    expect(resolvers.Query.statistics(null, {}, auditor)).toEqual({
      totalEvents: 1,
      globalMaxLogs: 0,
      eventsByType: { payment: 1 },
    });
  });

  it("rejects unauthorized logging", () => {
    expect(() => resolvers.Mutation.logEvent(null, { submitter: "G", eventType: "x", metadata: "" }, { apiKey: "wrong" })).toThrow("Unauthorized");
    expect(resolvers.Query.events(null, {})).toEqual([]);
  });

  it("covers governance, roles, and caps through mutations and queries", () => {
    expect(() => resolvers.Mutation.assignRole(null, { address: "GALICE", role: Role.Auditor }, viewer)).toThrow("Forbidden");
    expect(resolvers.Mutation.assignRole(null, { address: "GALICE", role: Role.Auditor }, admin)).toMatchObject({
      address: "GALICE",
      role: Role.Auditor,
      grantedBy: "GADMIN",
    });
    expect(resolvers.Query.roleAssignments(null, {}, admin)).toHaveLength(1);
    expect(resolvers.Mutation.setCap(null, { input: { globalMaxLogs: 100, eventType: "payment", eventMaxLogs: 10 } }, admin)).toEqual({
      globalMaxLogs: 100,
      eventMaxLogs: { payment: 10 },
    });
    expect(resolvers.Query.caps(null, {}, admin).globalMaxLogs).toBe(100);
    expect(resolvers.Mutation.removeEventCap(null, { eventType: "payment" }, admin).eventMaxLogs).toEqual({});
    expect(() => resolvers.Mutation.setCap(null, { input: { globalMaxLogs: -1 } }, admin)).toThrow("non-negative");
    expect(resolvers.Mutation.revokeRole(null, { address: "GALICE" }, admin)).toBe(true);
    expect(resolvers.Mutation.revokeRole(null, { address: "GALICE" }, admin)).toBe(false);
    expect(resolvers.Query.governanceHistory(null, { types: ["assign_role"], limit: 10, offset: 0 })).toHaveLength(1);
    expect(resolvers.Query.governanceRecords(null, { limit: 2, offset: 0 }, auditor)).toHaveLength(2);
  });

  it("records governance event types logged as events", () => {
    log("100", "set_global_max_logs");
    expect(resolvers.Query.governanceHistory(null, { types: ["set_global_max_logs"] })).toMatchObject([
      { action: "set_global_max_logs", caller: "GALICE", newValue: "100" },
    ]);
  });

  it("resolves federation references, entities, service SDL, and related events", async () => {
    const first = log();
    const second = log("invoice-002");
    log("other", "refund", "GBOB");
    expect(resolvers.Query._service().sdl).toContain("type Event");
    expect(resolvers.Query._entities(null, {
      representations: [
        { __typename: "Event", id: "1" },
        { __typename: "Other", id: "0" },
        { __typename: "Event" },
        { __typename: "Event", id: "missing" },
      ],
    })).toEqual([second, null]);
    expect(resolvers.Event.__resolveReference({ id: "0" })).toEqual(first);
    expect(resolvers.Event.__resolveReference({ id: "missing" })).toBeNull();
    await expect(resolvers.Event.relatedEvents(first, { type: "payment", limit: 1 }, {})).resolves.toEqual([second]);
    await expect(resolvers.Event.relatedEvents(first, { limit: -1 }, {})).resolves.toEqual([]);
  });

  it("requires subscription auth when configured", () => {
    const subscribe = resolvers.Subscription.eventLogged.subscribe as any;
    expect(() => subscribe(null, {}, { subscriptionAuthRequired: true })).toThrow("Forbidden");
    const iterator = subscribe(null, {}, { subscriptionAuthRequired: true, role: Role.Viewer });
    expect(iterator).toBeDefined();
    return iterator.return?.();
  });
});
