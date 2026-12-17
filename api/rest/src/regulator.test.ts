import { describe, it, expect, vi } from "vitest";
import express from "express";
import request from "supertest";
import { createRegulatorRoutes, regulatorAuthMiddleware } from "./regulator";

type Role = "auditor" | "officer" | "admin";

function appWithContext(role?: Role) {
  const app = express();
  app.use(express.json());
  if (role) {
    app.use((req: any, _res, next) => {
      req.regulatorContext = {
        regulatorId: "REG_TEST",
        role,
        standards: ["ISA3000", "SOC2"],
      };
      next();
    });
  }
  app.use(createRegulatorRoutes());
  app.use((err: Error, _req: express.Request, res: express.Response, _next: express.NextFunction) => {
    res.status(500).json({ error: err.message });
  });
  return app;
}

describe("regulatorAuthMiddleware", () => {
  it("rejects requests without a bearer token", async () => {
    const app = express();
    app.use(regulatorAuthMiddleware);
    app.get("/x", (_req, res) => res.json({ ok: true }));
    const res = await request(app).get("/x");
    expect(res.status).toBe(401);
    expect(res.body.error).toMatch(/Missing authorization/);
  });

  it("attaches a regulator context and calls next with a bearer token", async () => {
    const app = express();
    app.use(regulatorAuthMiddleware);
    app.get("/x", (req: any, res) => res.json(req.regulatorContext));
    const res = await request(app).get("/x").set("Authorization", "Bearer test-token");
    expect(res.status).toBe(200);
    expect(res.body).toMatchObject({ regulatorId: "REG_001", role: "auditor" });
    expect(res.body.standards).toContain("ISA3000");
  });
});

describe("audit trail routes", () => {
  it("returns 401 without a regulator context", async () => {
    const res = await request(appWithContext()).get("/regulator/audit-trails");
    expect(res.status).toBe(401);
  });

  it("returns entries and echoes parsed query parameters", async () => {
    const res = await request(appWithContext("auditor"))
      .get("/regulator/audit-trails")
      .query({ limit: "5000", offset: "10", onlyControlEvents: "true", eventTypes: "access_control" });
    expect(res.status).toBe(200);
    expect(res.body.regulatorId).toBe("REG_TEST");
    expect(res.body.query.limit).toBe(1000); // clamped
    expect(res.body.query.offset).toBe(10);
    expect(res.body.query.onlyControlEvents).toBe(true);
    expect(res.body.query.eventTypes).toEqual(["access_control"]);
    expect(res.body.entries).toHaveLength(1);
    expect(res.body.hasMore).toBe(false);
  });

  it("defaults query values when omitted", async () => {
    const res = await request(appWithContext("auditor")).get("/regulator/audit-trails");
    expect(res.body.query.limit).toBe(100);
    expect(res.body.query.offset).toBe(0);
    expect(res.body.query.minSensitivity).toBe("public");
  });

  it("returns a single entry, with disclosure proof only when requested", async () => {
    const plain = await request(appWithContext("auditor")).get("/regulator/audit-trails/7");
    expect(plain.status).toBe(200);
    expect(plain.body.eventIndex).toBe(7);
    expect(plain.body.disclosure).toBeUndefined();

    const proof = await request(appWithContext("auditor"))
      .get("/regulator/audit-trails/7")
      .query({ proof: "true" });
    expect(proof.body.disclosure.eventIndex).toBe(7);
    expect(proof.body.disclosure.disclosedFields).toContain("timestamp");
    expect(proof.body.metadata).toBeUndefined();
  });

  it("generates a selective disclosure proof", async () => {
    const res = await request(appWithContext("auditor"))
      .post("/regulator/selective-disclosure")
      .send({ eventIndex: 3, allowedFields: ["timestamp"], regulatorId: "REG_TEST" });
    expect(res.status).toBe(200);
    expect(res.body).toMatchObject({ eventIndex: 3, disclosedFields: ["timestamp"], verified: true });
  });

  it("verifies tamper evidence for an event", async () => {
    const res = await request(appWithContext("auditor")).get("/regulator/tamper-evidence/9");
    expect(res.status).toBe(200);
    expect(res.body).toMatchObject({ eventIndex: 9, chainValid: true, hashAlgorithm: "SHA256" });
  });
});

describe("data sharing agreements", () => {
  const payload = {
    dataProvider: "GPROVIDER",
    regulatorAddress: "GREGULATOR",
    standards: ["ISA3000"],
    allowedEventTypes: ["access_control"],
    role: "auditor",
    effectiveLedger: 1000,
  };

  it("forbids auditors from creating a DSA", async () => {
    const res = await request(appWithContext("auditor"))
      .post("/regulator/data-sharing-agreements")
      .send(payload);
    expect(res.status).toBe(403);
  });

  it("allows officers to create a draft DSA", async () => {
    const res = await request(appWithContext("officer"))
      .post("/regulator/data-sharing-agreements")
      .send(payload);
    expect(res.status).toBe(201);
    expect(res.body).toMatchObject({
      dataProvider: "GPROVIDER",
      status: "draft",
      active: true,
      expiryLedger: 0,
      createdBy: "REG_TEST",
    });
    expect(res.body.id).toBeTruthy();
  });

  it("lists DSAs and fetches one by id", async () => {
    const list = await request(appWithContext("auditor")).get("/regulator/data-sharing-agreements");
    expect(list.status).toBe(200);
    expect(Array.isArray(list.body)).toBe(true);

    const one = await request(appWithContext("auditor")).get(
      "/regulator/data-sharing-agreements/dsa-123",
    );
    expect(one.body.id).toBe("dsa-123");
    expect(one.body.status).toBe("executed");
  });
});

describe("compliance reports, export, access requests, statistics", () => {
  it("creates and lists compliance reports", async () => {
    const created = await request(appWithContext("officer"))
      .post("/regulator/compliance-reports")
      .send({
        standard: "SOC2",
        auditSubject: "Acme",
        eventsExamined: 10,
        objectivesTested: ["CC6.1"],
        controlsOperating: 4,
        controlsDeficient: 1,
      });
    expect(created.status).toBe(201);
    expect(created.body).toMatchObject({ standard: "SOC2", status: "draft", issuer: "REG_TEST" });

    const list = await request(appWithContext("auditor"))
      .get("/regulator/compliance-reports")
      .query({ standard: "SOC2", status: "draft" });
    expect(list.body[0]).toMatchObject({ standard: "SOC2", status: "draft" });

    const one = await request(appWithContext("auditor")).get(
      "/regulator/compliance-reports/report-1",
    );
    expect(one.body.id).toBe("report-1");
    expect(one.body.findings).toHaveLength(1);
  });

  it("exports with a download disposition and format-aware content type", async () => {
    const csv = await request(appWithContext("auditor"))
      .post("/regulator/export")
      .send({});
    expect(csv.status).toBe(200);
    expect(csv.headers["content-disposition"]).toMatch(/attachment; filename="audit_export_\d+\.csv"/);
    expect(csv.body.format).toBe("csv");

    const json = await request(appWithContext("auditor"))
      .post("/regulator/export")
      .send({ format: "json" });
    expect(json.headers["content-type"]).toMatch(/application\/json/);
    expect(json.body.format).toBe("json");
  });

  it("lists access requests for the current regulator", async () => {
    const res = await request(appWithContext("auditor")).get("/regulator/access-requests");
    expect(res.status).toBe(200);
    expect(res.body[0]).toMatchObject({ requester: "REG_TEST", status: "pending" });
  });

  it("returns audit statistics", async () => {
    const res = await request(appWithContext("auditor")).post("/regulator/statistics").send({});
    expect(res.status).toBe(200);
    expect(res.body.totalEventsAudited).toBeGreaterThan(0);
    expect(res.body.complianceScore).toBeGreaterThan(0);
    expect(res.body.complianceScore).toBeLessThanOrEqual(1);
  });

  it("forwards handler errors to the error middleware", async () => {
    // No context: DSA creation dereferences context.role and must surface via next(error).
    const res = await request(appWithContext())
      .post("/regulator/data-sharing-agreements")
      .send({});
    expect(res.status).toBe(500);
  });
});
