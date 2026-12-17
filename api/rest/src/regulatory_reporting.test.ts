import { describe, it, expect, vi } from "vitest";
import express from "express";
import request from "supertest";
import {
  mountRegulatoryReporting,
  regulatoryReportingErrorHandler,
  type RegulatoryAuthority,
} from "./regulatory_reporting";

function makeApp() {
  const app = express();
  app.use(express.json());
  mountRegulatoryReporting(app, "/regulatory-reports");
  return app;
}

let seq = 0;
function validPayload(overrides: Record<string, unknown> = {}) {
  seq += 1;
  return {
    format: "FINRA_OATS",
    entity: `Entity-${seq}`,
    lei: "5493006KJTIEM0ZWV18", // 20 uppercase alphanumerics
    periodStart: "2026-01-01T00:00:00.000Z",
    periodEnd: "2026-03-31T00:00:00.000Z",
    deadline: "2999-04-15T00:00:00.000Z",
    content: { mpid: "MPID", orderCount: 10, routeCount: 2 },
    ...overrides,
  };
}

async function generate(app: express.Express, overrides: Record<string, unknown> = {}) {
  const res = await request(app).post("/regulatory-reports/generate").send(validPayload(overrides));
  expect(res.status).toBe(201);
  return res.body.report;
}

describe("authorities", () => {
  it("lists all seven authorities with jurisdictions and forms", async () => {
    const res = await request(makeApp()).get("/regulatory-reports/authorities");
    expect(res.status).toBe(200);
    const names = res.body.authorities.map((a: any) => a.authority) as RegulatoryAuthority[];
    expect(names.sort()).toEqual(["BaFin", "CFTC", "FCA", "FINRA", "MAS", "MiCA", "SEC"]);
    const finra = res.body.authorities.find((a: any) => a.authority === "FINRA");
    expect(finra.jurisdiction).toBe("US");
    expect(finra.forms).toContain("FINRA_OATS");
  });
});

describe("report generation", () => {
  it("generates a draft report deriving the authority from the format", async () => {
    const report = await generate(makeApp(), { format: "SEC_FORM_ADV" });
    expect(report.authority).toBe("SEC");
    expect(report.status).toBe("draft");
    expect(report.id).toMatch(/^rpt-/);
    expect(report.reportHash).toMatch(/^[0-9a-f]{64}$/);
  });

  it("rejects missing required fields with 400", async () => {
    const res = await request(makeApp())
      .post("/regulatory-reports/generate")
      .send({ format: "FINRA_OATS" });
    expect(res.status).toBe(400);
    expect(res.body.error).toMatch(/Missing required fields/);
  });

  it("rejects an unsupported format with 400", async () => {
    const res = await request(makeApp())
      .post("/regulatory-reports/generate")
      .send(validPayload({ format: "NOPE_FORMAT" }));
    expect(res.status).toBe(400);
    expect(res.body.error).toMatch(/Unsupported format/);
  });
});

describe("listing and fetching", () => {
  it("filters by entity and paginates", async () => {
    const app = makeApp();
    const report = await generate(app);
    const res = await request(app)
      .get("/regulatory-reports")
      .query({ entity: report.entity, limit: "1", offset: "0" });
    expect(res.status).toBe(200);
    expect(res.body.total).toBe(1);
    expect(res.body.reports[0].id).toBe(report.id);
    expect(res.body.limit).toBe(1);
  });

  it("fetches by id and 404s for unknown ids", async () => {
    const app = makeApp();
    const report = await generate(app);
    const found = await request(app).get(`/regulatory-reports/${report.id}`);
    expect(found.body.report.id).toBe(report.id);

    const missing = await request(app).get("/regulatory-reports/rpt-does-not-exist");
    expect(missing.status).toBe(404);
  });
});

describe("validation", () => {
  it("validates a well-formed report and moves it to validated/pending", async () => {
    const app = makeApp();
    const report = await generate(app);
    const res = await request(app).post(`/regulatory-reports/${report.id}/validate`).send({});
    expect(res.status).toBe(200);
    expect(res.body.validation.passed).toBe(true);
    expect(res.body.report.status).toBe("validated");

    const pending = await request(app).get("/regulatory-reports/pending");
    expect(pending.body.reports.map((r: any) => r.id)).toContain(report.id);
  });

  it("reports LEI, period and required-field errors without validating", async () => {
    const app = makeApp();
    const report = await generate(app, {
      lei: "too-short",
      periodStart: "2026-03-31T00:00:00.000Z",
      periodEnd: "2026-01-01T00:00:00.000Z",
      content: {},
    });
    const res = await request(app).post(`/regulatory-reports/${report.id}/validate`).send({});
    expect(res.body.validation.passed).toBe(false);
    const codes = res.body.validation.errors.map((e: any) => e.code);
    expect(codes).toContain("INVALID_LEI");
    expect(codes).toContain("INVALID_PERIOD");
    expect(codes).toContain("MISSING_REQUIRED_FIELD");
    expect(res.body.report.status).toBe("draft");
  });

  it("404s when validating an unknown report", async () => {
    const res = await request(makeApp()).post("/regulatory-reports/nope/validate").send({});
    expect(res.status).toBe(404);
  });
});

describe("submission and acknowledgment lifecycle", () => {
  it("rejects submission of a draft report with 409", async () => {
    const app = makeApp();
    const report = await generate(app);
    const res = await request(app).post(`/regulatory-reports/${report.id}/submit`).send({});
    expect(res.status).toBe(409);
  });

  it("submits a validated report and accepts an acknowledgment", async () => {
    const app = makeApp();
    const report = await generate(app);
    await request(app).post(`/regulatory-reports/${report.id}/validate`).send({});

    const submitted = await request(app).post(`/regulatory-reports/${report.id}/submit`).send({});
    expect(submitted.status).toBe(202);
    expect(submitted.body.submission.attempt).toBe(1);
    expect(submitted.body.report.status).toBe("submitted");

    const noRef = await request(app)
      .post(`/regulatory-reports/${report.id}/acknowledge`)
      .send({ accepted: true });
    expect(noRef.status).toBe(400);

    const ack = await request(app)
      .post(`/regulatory-reports/${report.id}/acknowledge`)
      .send({ referenceNumber: "REF-1", accepted: true });
    expect(ack.status).toBe(200);
    expect(ack.body.report.status).toBe("accepted");
    expect(ack.body.acknowledgment.referenceNumber).toBe("REF-1");

    const subs = await request(app).get(`/regulatory-reports/${report.id}/submissions`);
    expect(subs.body.total).toBe(1);
    expect(subs.body.submissions[0].status).toBe("accepted");
  });

  it("supports rejection followed by resubmission", async () => {
    const app = makeApp();
    const report = await generate(app);
    await request(app).post(`/regulatory-reports/${report.id}/validate`).send({});
    await request(app).post(`/regulatory-reports/${report.id}/submit`).send({});
    const ack = await request(app)
      .post(`/regulatory-reports/${report.id}/acknowledge`)
      .send({ referenceNumber: "REF-2", accepted: false, rejectionReason: "bad data", errorCodes: ["E1"] });
    expect(ack.body.report.status).toBe("rejected");

    const resubmitted = await request(app).post(`/regulatory-reports/${report.id}/submit`).send({});
    expect(resubmitted.status).toBe(202);
    expect(resubmitted.body.submission.attempt).toBe(2);
  });

  it("rejects acknowledgment before submission with 409", async () => {
    const app = makeApp();
    const report = await generate(app);
    const res = await request(app)
      .post(`/regulatory-reports/${report.id}/acknowledge`)
      .send({ referenceNumber: "REF-3", accepted: true });
    expect(res.status).toBe(409);
  });
});

describe("cancel, overdue and audit trail", () => {
  it("cancels a draft and refuses to cancel terminal reports", async () => {
    const app = makeApp();
    const report = await generate(app);
    const cancelled = await request(app).post(`/regulatory-reports/${report.id}/cancel`).send({});
    expect(cancelled.body.report.status).toBe("cancelled");

    const again = await request(app).post(`/regulatory-reports/${report.id}/cancel`).send({});
    expect(again.status).toBe(409);
  });

  it("marks past-deadline reports overdue", async () => {
    const app = makeApp();
    const report = await generate(app, {
      periodStart: "2019-01-01T00:00:00.000Z",
      periodEnd: "2019-03-31T00:00:00.000Z",
      deadline: "2019-04-15T00:00:00.000Z",
    });
    const res = await request(app).get("/regulatory-reports/overdue");
    const found = res.body.reports.find((r: any) => r.id === report.id);
    expect(found).toBeTruthy();
    expect(found.status).toBe("overdue");
  });

  it("returns a hash-chained audit trail", async () => {
    const app = makeApp();
    const report = await generate(app);
    await request(app).post(`/regulatory-reports/${report.id}/validate`).send({});
    const res = await request(app).get(`/regulatory-reports/${report.id}/audit-trail`);
    expect(res.status).toBe(200);
    expect(res.body.chainIntegrity).toBe("valid");
    expect(res.body.trail.map((e: any) => e.action)).toEqual(["generated", "validated"]);
    expect(res.body.trail[1].prevEntryHash).toBe(res.body.trail[0].entryHash);
  });

  it("404s for submissions/audit-trail of unknown reports", async () => {
    const app = makeApp();
    expect((await request(app).get("/regulatory-reports/nope/submissions")).status).toBe(404);
    expect((await request(app).get("/regulatory-reports/nope/audit-trail")).status).toBe(404);
  });
});

describe("regulatoryReportingErrorHandler", () => {
  it("responds 500 with the error detail", () => {
    const res: any = {
      statusCode: 0,
      body: undefined,
      status(code: number) {
        res.statusCode = code;
        return res;
      },
      json(payload: unknown) {
        res.body = payload;
        return res;
      },
    };
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    regulatoryReportingErrorHandler(new Error("boom"), {} as any, res, (() => {}) as any);
    expect(res.statusCode).toBe(500);
    expect(res.body).toEqual({ error: "Internal server error", detail: "boom" });
    spy.mockRestore();
  });
});
