import { describe, it, expect } from "vitest";
import express from "express";
import request from "supertest";
import { createConfidentialRouter, type StoredConfidentialEvent } from "./confidential";

const app = express();
app.use(express.json());
app.use(createConfidentialRouter());

let seq = 0;
async function logEvent(policy: unknown, overrides: Record<string, unknown> = {}) {
  const n = ++seq;
  return request(app).post("/confidential/events").send({
    submitter: `submitter-${n}`, eventType: "transfer", encryptedPayload: `cipher-${n}`,
    policy, zkProof: "proof-proof-proof-1234", keyId: `key-${n}`, ...overrides,
  });
}
const decrypt = (id: string, body: object) => request(app).post(`/confidential/events/${id}/decrypt`).send(body);

describe("confidential router", () => {
  it("stores an event and returns metadata without the payload", async () => {
    const res = await logEvent({ type: "SubmitterOnly" });
    expect(res.status).toBe(201);
    expect(res.body.status).toBe("stored");
    expect(res.body.eventId).toMatch(/^priv_[0-9a-f]{64}$/);
    expect(res.body.policyType).toBe("SubmitterOnly");

    const meta = await request(app).get(`/confidential/events/${res.body.eventId}`);
    expect(meta.status).toBe(200);
    expect(meta.body).toMatchObject({ id: res.body.eventId, eventType: "transfer" });
    expect(meta.body.encryptedPayload).toBeUndefined();
    expect(meta.body.zkProof).toBeUndefined();
  });

  it("404s unknown event metadata and decrypt", async () => {
    expect((await request(app).get("/confidential/events/priv_missing")).status).toBe(404);
    expect((await decrypt("priv_missing", { requester: "anyone" })).status).toBe(404);
  });

  it.each([
    [{}, "empty body"],
    [{ submitter: "", eventType: "t", encryptedPayload: "c", policy: { type: "Public" }, zkProof: "p".repeat(16), keyId: "k" }, "empty submitter"],
    [{ submitter: "s", eventType: "t", encryptedPayload: "", policy: { type: "Public" }, zkProof: "p".repeat(16), keyId: "k" }, "empty payload"],
    [{ submitter: "s", eventType: "t", encryptedPayload: "c", policy: { type: "Secret" }, zkProof: "p".repeat(16), keyId: "k" }, "unknown policy"],
    [{ submitter: "s", eventType: "t", encryptedPayload: "c", policy: { type: "RoleBased", minRole: 0 }, zkProof: "p".repeat(16), keyId: "k" }, "bad minRole"],
    [{ submitter: "s", eventType: "t", encryptedPayload: "c", policy: { type: "CustomAllowlist", authorizedAddresses: [] }, zkProof: "p".repeat(16), keyId: "k" }, "empty allowlist"],
    [{ submitter: "s", eventType: "t", encryptedPayload: "c", policy: { type: "ThresholdDecryption", threshold: 2, authorizedParties: [] }, zkProof: "p".repeat(16), keyId: "k" }, "empty parties"],
  ])("rejects malformed event payload (%s)", async (body) => {
    expect((await request(app).post("/confidential/events").send(body as object)).status).toBe(400);
  });

  it("rejects short ZK proofs", async () => {
    const res = await logEvent({ type: "Public" }, { zkProof: "short" });
    expect(res.status).toBe(400);
    expect(res.body.error).toContain("zero-knowledge");
  });

  it("authorizes Public and submitter decrypt, denies strangers under SubmitterOnly", async () => {
    const pub = await logEvent({ type: "Public" });
    const okPub = await decrypt(pub.body.eventId, { requester: "stranger" });
    expect(okPub.status).toBe(200);
    expect(okPub.body.authorized).toBe(true);
    expect(okPub.body.encryptedPayload).toBeTruthy();

    const priv = await logEvent({ type: "SubmitterOnly" });
    expect((await decrypt(priv.body.eventId, { requester: "stranger" })).status).toBe(403);
    expect((await decrypt(priv.body.eventId, { requester: priv.body.submitter })).status).toBe(200);
  });

  it("enforces RoleBased minimum role, including missing role", async () => {
    const ev = await logEvent({ type: "RoleBased", minRole: 3 });
    expect((await decrypt(ev.body.eventId, { requester: "auditor" })).status).toBe(403);
    expect((await decrypt(ev.body.eventId, { requester: "auditor", role: 2 })).status).toBe(403);
    expect((await decrypt(ev.body.eventId, { requester: "auditor", role: 3 })).status).toBe(200);
    expect((await decrypt(ev.body.eventId, { requester: "auditor", role: 9 })).status).toBe(200);
  });

  it("enforces CustomAllowlist and ThresholdDecryption membership", async () => {
    const allow = await logEvent({ type: "CustomAllowlist", authorizedAddresses: ["0xAAA", "0xBBB"] });
    expect((await decrypt(allow.body.eventId, { requester: "0xCCC" })).status).toBe(403);
    expect((await decrypt(allow.body.eventId, { requester: "0xBBB" })).status).toBe(200);

    const thr = await logEvent({ type: "ThresholdDecryption", threshold: 2, authorizedParties: ["party-a", "party-b"] });
    expect((await decrypt(thr.body.eventId, { requester: "party-z" })).status).toBe(403);
    expect((await decrypt(thr.body.eventId, { requester: "party-a" })).status).toBe(200);
  });

  it("rejects malformed decrypt requests before lookup", async () => {
    const ev = await logEvent({ type: "Public" });
    expect((await decrypt(ev.body.eventId, {})).status).toBe(400);
    expect((await decrypt(ev.body.eventId, { requester: "" })).status).toBe(400);
    expect((await decrypt(ev.body.eventId, { requester: "x", role: 1.5 })).status).toBe(400);
  });

  it("aggregates found events, skips unknown ids, deterministic proof", async () => {
    const a = await logEvent({ type: "Public" });
    const b = await logEvent({ type: "Public" });
    const body = { eventIds: [a.body.eventId, "priv_unknown", b.body.eventId] };
    const first = await request(app).post("/confidential/aggregate").send(body);
    expect(first.status).toBe(200);
    expect(first.body.totalAggregated).toBe(2);
    expect(first.body.privacyPreserved).toBe(true);
    expect(first.body.zkAggregationProof).toMatch(/^[0-9a-f]{64}$/);
    const second = await request(app).post("/confidential/aggregate").send(body);
    expect(second.body.zkAggregationProof).toBe(first.body.zkAggregationProof);
    const none = await request(app).post("/confidential/aggregate").send({ eventIds: ["priv_unknown"] });
    expect(none.body.totalAggregated).toBe(0);
  });

  it.each([{}, { eventIds: [] }, { eventIds: "x" }, { eventIds: [42] }])(
    "rejects malformed aggregate payload %j", async (body) => {
      expect((await request(app).post("/confidential/aggregate").send(body)).status).toBe(400);
    });

  it("registers, retrieves and rotates keys; 404s unknown owners", async () => {
    const owner = `owner-${++seq}`;
    expect((await request(app).get(`/confidential/keys/${owner}`)).status).toBe(404);
    const reg = await request(app).post("/confidential/keys").send({ owner, publicKey: "pk-1" });
    expect(reg.status).toBe(200);
    expect(reg.body).toMatchObject({ status: "registered", owner });
    const got = await request(app).get(`/confidential/keys/${owner}`);
    expect(got.body).toMatchObject({ owner, publicKey: "pk-1" });
    await request(app).post("/confidential/keys").send({ owner, publicKey: "pk-2" });
    expect((await request(app).get(`/confidential/keys/${owner}`)).body.publicKey).toBe("pk-2");
  });

  it.each([{}, { owner: "", publicKey: "pk" }, { owner: "o", publicKey: "" }])(
    "rejects malformed key payload %j", async (body) => {
      expect((await request(app).post("/confidential/keys").send(body)).status).toBe(400);
    });

  it("StoredConfidentialEvent shape carries policy and proof", () => {
    const ev: StoredConfidentialEvent = {
      id: "priv_x", submitter: "s", eventType: "t", encryptedPayload: "c",
      policy: { type: "Public" }, zkProof: "p".repeat(16), keyId: "k",
      createdAt: "2026-01-01T00:00:00.000Z",
    };
    expect(ev.policy.type).toBe("Public");
  });
});
