import { describe, it, expect, beforeEach } from "vitest";
import express from "express";
import request from "supertest";
import { createComplianceRouter, clearComplianceState, type RightsRequest, type TransferAssessment } from "./compliance";

const app = express();
app.use(express.json());
app.use(createComplianceRouter());

const rightsBody = { subjectId: "subject-1", right: "access", verificationToken: "token-token-token-1" };
const transferBody = {
  destination: "EEA", mechanism: "adequacy", dataCategories: ["audit-events"],
  supplementaryMeasures: ["encryption"], risk: "low", reviewedBy: "privacy-team",
};

describe("compliance router", () => {
  beforeEach(() => clearComplianceState());

  it("creates, fetches and transitions a rights request with audit trail", async () => {
    const created = await request(app).post("/privacy/requests").send(rightsBody);
    expect(created.status).toBe(201);
    const req: RightsRequest = created.body.data;
    expect(req).toMatchObject({ subjectId: "subject-1", right: "access", status: "received" });
    expect(req.auditTrail).toEqual([expect.objectContaining({ action: "request_received", actor: "api" })]);

    const got = await request(app).get(`/privacy/requests/${req.id}`);
    expect(got.body.data.id).toBe(req.id);

    for (const status of ["in_progress", "fulfilled"] as const) {
      const patched = await request(app).patch(`/privacy/requests/${req.id}`).send({ status });
      expect(patched.status).toBe(200);
      expect(patched.body.data.status).toBe(status);
    }
    const final = await request(app).get(`/privacy/requests/${req.id}`);
    expect(final.body.data.auditTrail.map((a: any) => a.action)).toEqual([
      "request_received", "request_in_progress", "request_fulfilled",
    ]);
  });

  it("accepts every data-subject right and optional details", async () => {
    for (const right of ["access", "rectification", "erasure", "portability", "restriction", "objection"]) {
      const res = await request(app).post("/privacy/requests").send({ ...rightsBody, right, details: "please" });
      expect(res.status).toBe(201);
      expect(res.body.data.right).toBe(right);
    }
  });

  it.each([
    {}, { ...rightsBody, subjectId: "" }, { ...rightsBody, right: "deletion" },
    { ...rightsBody, verificationToken: "short" }, { ...rightsBody, details: "x".repeat(4097) },
  ])("rejects malformed rights payload %j", async (body) => {
    expect((await request(app).post("/privacy/requests").send(body)).status).toBe(400);
  });

  it("404s unknown rights requests and rejects invalid status transitions", async () => {
    expect((await request(app).get("/privacy/requests/missing")).status).toBe(404);
    expect((await request(app).patch("/privacy/requests/missing").send({ status: "fulfilled" })).status).toBe(404);
    const created = await request(app).post("/privacy/requests").send(rightsBody);
    for (const status of ["received", "done", "", 42]) {
      const res = await request(app).patch(`/privacy/requests/${created.body.data.id}`).send({ status });
      expect(res.status).toBe(400);
    }
    expect((await request(app).patch(`/privacy/requests/${created.body.data.id}`).send({})).status).toBe(400);
  });

  it("approves low-risk transfers with measures, flags high risk or no measures", async () => {
    const ok = await request(app).post("/compliance/transfers/assess").send(transferBody);
    expect(ok.status).toBe(201);
    const assessment: TransferAssessment = ok.body.data;
    expect(assessment.status).toBe("approved");

    const high = await request(app).post("/compliance/transfers/assess").send({ ...transferBody, risk: "high" });
    expect(high.body.data.status).toBe("review_required");
    const bare = await request(app).post("/compliance/transfers/assess")
      .send({ ...transferBody, supplementaryMeasures: [] });
    expect(bare.body.data.status).toBe("review_required");
    const omitted = { ...transferBody } as Record<string, unknown>;
    delete omitted.supplementaryMeasures;
    const defaulted = await request(app).post("/compliance/transfers/assess").send(omitted);
    expect(defaulted.body.data.supplementaryMeasures).toEqual([]);
    expect(defaulted.body.data.status).toBe("review_required");

    const list = await request(app).get("/compliance/transfers");
    expect(list.body.data).toHaveLength(4);
  });

  it.each([
    {}, { ...transferBody, destination: "X" }, { ...transferBody, mechanism: "waiver" },
    { ...transferBody, dataCategories: [] }, { ...transferBody, risk: "critical" },
    { ...transferBody, reviewedBy: "" },
  ])("rejects malformed transfer payload %j", async (body) => {
    expect((await request(app).post("/compliance/transfers/assess").send(body)).status).toBe(400);
  });

  it("generates, lists and fetches a regulatory report with proofs", async () => {
    const res = await request(app).post("/compliance/reports/generate").send({
      regulation: "GDPR", timeRange: { from: 0, to: 100 },
    });
    expect(res.status).toBe(201);
    expect(res.body.data).toMatchObject({
      regulation: "GDPR", jurisdiction: "US", status: "verified", retentionCompliant: true,
    });
    expect(res.body.data.id).toMatch(/^rep-gdpr-/);
    expect(res.body.data.immutabilityProof).toMatch(/^[0-9a-f]{64}$/);
    expect(res.body.data.merkleRoot).toMatch(/^[0-9a-f]{64}$/);
    expect(res.body.data.findings.length).toBeGreaterThan(0);

    const list = await request(app).get("/compliance/reports");
    expect(list.body.data).toHaveLength(1);
    const got = await request(app).get(`/compliance/reports/${res.body.data.id}`);
    expect(got.body.data.id).toBe(res.body.data.id);
    expect((await request(app).get("/compliance/reports/rep-missing")).status).toBe(404);
  });

  it.each([
    {}, { regulation: "HIPAA", timeRange: { from: 0, to: 1 } },
    { regulation: "SOX", timeRange: { from: 10, to: 5 } },
    { regulation: "SOX", timeRange: { from: -1, to: 5 } },
    { regulation: "SOX", jurisdiction: "U", timeRange: { from: 0, to: 1 } },
    { regulation: "SOX", timeRange: { from: 0, to: 1 }, dataClassification: "secret" },
  ])("rejects malformed report payload %j", async (body) => {
    expect((await request(app).post("/compliance/reports/generate").send(body)).status).toBe(400);
  });

  it("issues erasure certificates and lists them", async () => {
    const res = await request(app).post("/compliance/erasure/request").send({
      subjectId: "subject-9", eventIndexes: [3, 7], reason: "GDPR Art. 17",
      operatorSignature: "signature-signature-1",
    });
    expect(res.status).toBe(201);
    expect(res.body.data.certificate).toMatchObject({ subjectId: "subject-9", eventIndexes: [3, 7] });
    expect(res.body.data.certificate.erasureCertificate).toMatch(/^GDPR-ART17-[0-9a-f]{16}$/);
    expect(res.body.data.message).toContain("preserved");
    const list = await request(app).get("/compliance/erasure/certificates");
    expect(list.body.data).toHaveLength(1);
  });

  it.each([
    {}, { subjectId: "s", eventIndexes: [], reason: "r", operatorSignature: "s".repeat(16) },
    { subjectId: "s", eventIndexes: [-1], reason: "r", operatorSignature: "s".repeat(16) },
    { subjectId: "s", eventIndexes: [1], reason: "", operatorSignature: "s".repeat(16) },
    { subjectId: "s", eventIndexes: [1], reason: "r", operatorSignature: "short" },
  ])("rejects malformed erasure payload %j", async (body) => {
    expect((await request(app).post("/compliance/erasure/request").send(body)).status).toBe(400);
  });

  it("serves default retention policies", async () => {
    const res = await request(app).get("/compliance/retention/policies");
    expect(res.status).toBe(200);
    const byReg = Object.fromEntries(res.body.data.map((p: any) => [p.regulation, p]));
    expect(byReg.GDPR).toMatchObject({ retentionDays: 730, legalHoldExempt: true });
    expect(byReg.SOX.retentionDays).toBe(2555);
    expect(res.body.data.length).toBeGreaterThanOrEqual(5);
  });

  it("clearComplianceState empties every store", async () => {
    const created = await request(app).post("/privacy/requests").send(rightsBody);
    await request(app).post("/compliance/transfers/assess").send(transferBody);
    await request(app).post("/compliance/reports/generate").send({ regulation: "SEC", timeRange: { from: 0, to: 1 } });
    clearComplianceState();
    expect((await request(app).get(`/privacy/requests/${created.body.data.id}`)).status).toBe(404);
    expect((await request(app).get("/compliance/transfers")).body.data).toEqual([]);
    expect((await request(app).get("/compliance/reports")).body.data).toEqual([]);
    expect((await request(app).get("/compliance/erasure/certificates")).body.data).toEqual([]);
  });
});
