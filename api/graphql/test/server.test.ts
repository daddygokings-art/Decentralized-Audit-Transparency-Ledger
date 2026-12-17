import { describe, expect, it, vi } from "vitest";

vi.mock("../../rest/src/keys", () => ({
  validateKey: vi.fn(() => null),
}));
vi.mock("../../rest/src/webhooks", () => ({
  deliverEvent: vi.fn(async () => []),
}));

import { getServerConfig, graphqlValidation, healthPayload, metricsPayload } from "../src/server";

function runValidation(req: any) {
  const res: any = {
    statusCode: 200,
    body: undefined,
    status(code: number) { this.statusCode = code; return this; },
    json(body: unknown) { this.body = body; return this; },
  };
  const next = vi.fn();
  graphqlValidation(req, res, next);
  return { res, next };
}

describe("server helpers", () => {
  it("uses defaults for missing, malformed, zero, and negative config", () => {
    expect(getServerConfig({})).toEqual({ port: 4000, apiKey: "dev-key", maxWsConnections: 100 });
    expect(getServerConfig({ PORT: "nope", MAX_WS_CONNECTIONS: "0" })).toMatchObject({ port: 4000, maxWsConnections: 100 });
    expect(getServerConfig({ PORT: "-1", MAX_WS_CONNECTIONS: "-5" })).toMatchObject({ port: 4000, maxWsConnections: 100 });
  });

  it("parses explicit config", () => {
    expect(getServerConfig({ PORT: "4100", API_KEY: "secret", MAX_WS_CONNECTIONS: "7" })).toEqual({
      port: 4100,
      apiKey: "secret",
      maxWsConnections: 7,
    });
  });

  it("builds deterministic health and metrics payloads", () => {
    const started = Date.parse("2026-01-01T00:00:00Z");
    const now = started + 65_900;
    expect(healthPayload(started, now)).toEqual({
      status: "ok",
      service: "graphql",
      uptime: 65,
      timestamp: "2026-01-01T00:01:05.900Z",
    });
    expect(metricsPayload(started, now)).toContain("graphql_uptime_seconds 65");
  });

  it("accepts valid GraphQL posts and non-GraphQL requests", () => {
    expect(runValidation({ method: "POST", path: "/graphql", body: { query: "{ __typename }" } }).next).toHaveBeenCalledOnce();
    expect(runValidation({ method: "GET", path: "/healthz", body: undefined }).next).toHaveBeenCalledOnce();
    expect(runValidation({ method: "POST", path: "/other", body: {} }).next).toHaveBeenCalledOnce();
  });

  it("rejects malformed GraphQL posts without calling next", () => {
    for (const body of [undefined, null, "query", {}, { query: 42 }]) {
      const { res, next } = runValidation({ method: "POST", path: "/graphql", body });
      expect(res.statusCode).toBe(400);
      expect(res.body.errors[0].message).toContain("query must be a string");
      expect(next).not.toHaveBeenCalled();
    }
  });
});
