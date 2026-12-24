import { describe, it, expect, vi } from "vitest";
import request from "supertest";

/**
 * Companion suite for dastTarget.ts (#1217).
 *
 * The shared header/CSP middleware is mocked with deterministic stand-ins
 * that stamp marker headers, so the suite pins what this module itself
 * owns: the route surface the ZAP crawler visits, its own hardening
 * header stack, CSP-report handling, and error behaviour — fully offline
 * and without binding a port (importing the module must not listen).
 */

const captured = vi.hoisted(() => ({
  cspOptions: undefined as Record<string, unknown> | undefined,
}));

vi.mock("@audit-ledger/security", () => ({
  securityHeaders:
    () =>
    (
      _req: unknown,
      res: { setHeader(name: string, value: string): void },
      next: () => void
    ) => {
      res.setHeader("X-Mock-Security-Headers", "applied");
      next();
    },
  cspMiddleware:
    (options: Record<string, unknown>) =>
    (
      _req: unknown,
      res: { setHeader(name: string, value: string): void },
      next: () => void
    ) => {
      captured.cspOptions = options;
      res.setHeader("Content-Security-Policy", "default-src 'self'");
      next();
    },
}));

vi.mock("./middleware", () => ({
  securityHeadersMiddleware: (
    _req: unknown,
    res: { setHeader(name: string, value: string): void },
    next: () => void
  ) => {
    res.setHeader("X-Mock-Headers-Middleware", "applied");
    next();
  },
}));

import { app } from "./dastTarget";

describe("routes", () => {
  it("serves the root document as JSON", async () => {
    const res = await request(app).get("/");
    expect(res.status).toBe(200);
    expect(res.body).toEqual({
      status: "ok",
      name: "AuditLedger REST API",
      version: "v1",
    });
  });

  it("serves a disallow-all robots.txt as plain text", async () => {
    const res = await request(app).get("/robots.txt");
    expect(res.status).toBe(200);
    expect(res.headers["content-type"]).toContain("text/plain");
    expect(res.text).toBe("User-agent: *\nDisallow: /");
  });

  it("serves an empty sitemap as XML", async () => {
    const res = await request(app).get("/sitemap.xml");
    expect(res.status).toBe(200);
    expect(res.headers["content-type"]).toContain("application/xml");
    expect(res.text).toContain("<urlset");
    expect(res.text).toContain("</urlset>");
  });

  it("serves the health check", async () => {
    const res = await request(app).get("/health");
    expect(res.status).toBe(200);
    expect(res.body).toEqual({ status: "ok" });
  });

  it.each(["/api/events", "/api/v1/events"])(
    "serves an empty event list at %s",
    async (path) => {
      const res = await request(app).get(path);
      expect(res.status).toBe(200);
      expect(res.body).toEqual({ events: [], total: 0 });
    }
  );

  it("serves the favicon as an icon instead of a bare 404", async () => {
    const res = await request(app).get("/favicon.ico");
    expect(res.status).toBe(200);
    expect(res.headers["content-type"]).toContain("image/x-icon");
  });

  it("404s unknown paths", async () => {
    const res = await request(app).get("/definitely-not-a-route");
    expect(res.status).toBe(404);
  });
});

describe("hardening headers", () => {
  it("applies the full no-store / cross-origin header stack", async () => {
    const res = await request(app).get("/");
    expect(res.headers["cache-control"]).toBe(
      "no-store, no-cache, must-revalidate, proxy-revalidate, max-age=0"
    );
    expect(res.headers["pragma"]).toBe("no-cache");
    expect(res.headers["expires"]).toBe("0");
    expect(res.headers["cross-origin-embedder-policy"]).toBe("require-corp");
    expect(res.headers["cross-origin-opener-policy"]).toBe("same-origin");
    expect(res.headers["cross-origin-resource-policy"]).toBe("same-origin");
    expect(res.headers["x-content-type-options"]).toBe("nosniff");
    expect(res.headers["x-frame-options"]).toBe("DENY");
    expect(res.headers["referrer-policy"]).toBe(
      "strict-origin-when-cross-origin"
    );
    expect(res.headers["x-powered-by"]).toBeUndefined();
  });

  it("mounts the shared security-header and CSP middleware", async () => {
    const res = await request(app).get("/health");
    expect(res.headers["x-mock-security-headers"]).toBe("applied");
    expect(res.headers["x-mock-headers-middleware"]).toBe("applied");
    expect(res.headers["content-security-policy"]).toContain("default-src");
  });

  it("configures CSP reporting to /csp-report, enforcing by default", () => {
    expect(captured.cspOptions).toMatchObject({
      reportUri: "/csp-report",
      reportToGroup: "csp-endpoint",
    });
    // Enforcing unless CSP_REPORT_ONLY=true was set before import.
    expect(captured.cspOptions?.reportOnly).toBe(
      process.env.CSP_REPORT_ONLY === "true"
    );
  });

  it("keeps hardening headers on the favicon and 404 responses", async () => {
    for (const path of ["/favicon.ico", "/missing"]) {
      const res = await request(app).get(path);
      expect(res.headers["cache-control"]).toContain("no-store");
      expect(res.headers["x-frame-options"]).toBe("DENY");
      expect(res.headers["content-security-policy"]).toBeTruthy();
    }
  });
});

describe("CSP report endpoint", () => {
  it("accepts a JSON CSP report with 204 and no body", async () => {
    const res = await request(app)
      .post("/csp-report")
      .set("Content-Type", "application/csp-report")
      .send(JSON.stringify({ "csp-report": { "blocked-uri": "inline" } }));
    expect(res.status).toBe(204);
    expect(res.text).toBe("");
  });

  it("accepts an empty report body", async () => {
    const res = await request(app).post("/csp-report").send({});
    expect(res.status).toBe(204);
  });

  it("rejects malformed JSON with 400", async () => {
    const res = await request(app)
      .post("/csp-report")
      .set("Content-Type", "application/json")
      .send("{not json");
    expect(res.status).toBe(400);
  });
});

describe("ZAP 10049 cache policy", () => {
  it.each(["/", "/favicon.ico", "/robots.txt", "/sitemap.xml"])(
    "sends no-store on %s",
    async (path) => {
      const res = await request(app).get(path);
      expect(res.headers["cache-control"]).toContain("no-store");
      expect(res.headers["cache-control"]).not.toContain("public");
      expect(res.headers["pragma"]).toBe("no-cache");
    }
  );
});
