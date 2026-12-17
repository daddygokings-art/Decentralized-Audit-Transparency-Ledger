import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import express from "express";
import request from "supertest";
import daoGovernanceRouter from "./dao-governance";

/**
 * Companion suite for dao-governance.ts (#1216).
 *
 * The router's contract calls are still TODO stubs returning deterministic
 * payloads, so the suite pins the HTTP surface: status codes, response
 * shapes, id parsing, and the 500 error branches taken when the upstream
 * auth middleware has not populated `req.user`. No network or wall-clock
 * dependency: the health timestamp is asserted under a fixed system time.
 */

const ADDRESS = "GABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGHIJKLMNOPQRSTUV";

function buildApp() {
  const app = express();
  app.use(express.json());
  // Stand-in for the auth middleware: only requests carrying the test
  // header get a populated req.user, mirroring production wiring.
  app.use((req, _res, next) => {
    if (req.header("x-test-user")) {
      req.user = { address: ADDRESS };
    }
    next();
  });
  app.use(daoGovernanceRouter);
  return app;
}

const app = buildApp();
const authed = (req: request.Test) => req.set("x-test-user", "1");

beforeEach(() => {
  vi.spyOn(console, "error").mockImplementation(() => {});
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("proposals", () => {
  it("creates a proposal echoing the submitted fields and proposer", async () => {
    const res = await authed(request(app).post("/governance/proposals")).send({
      proposal_type: "ParameterChange",
      title: "Raise quorum",
      description: "Raise quorum to 10%",
      quorum_bps: 1000,
      approval_threshold_bps: 5000,
    });
    expect(res.status).toBe(201);
    expect(res.body.data).toMatchObject({
      proposal_id: 1,
      proposal_type: "ParameterChange",
      proposer: ADDRESS,
      title: "Raise quorum",
      status: "Active",
      votes_for: 0,
      votes_against: 0,
      votes_abstain: 0,
    });
    expect(res.body.data.end_ledger).toBeGreaterThan(res.body.data.start_ledger);
  });

  it("still creates a proposal from an empty body, omitting unset fields", async () => {
    const res = await authed(request(app).post("/governance/proposals")).send({});
    expect(res.status).toBe(201);
    expect(res.body.data.proposal_id).toBe(1);
    expect(res.body.data.title).toBeUndefined();
    expect(res.body.data.proposer).toBe(ADDRESS);
  });

  it("returns 500 when no authenticated user is attached", async () => {
    const res = await request(app)
      .post("/governance/proposals")
      .send({ title: "x" });
    expect(res.status).toBe(500);
    expect(res.body).toEqual({ error: "Failed to create proposal" });
  });

  it("lists proposals with a count, with or without query filters", async () => {
    for (const path of [
      "/governance/proposals",
      "/governance/proposals?status=Active&sort_by=oldest&limit=5",
    ]) {
      const res = await request(app).get(path);
      expect(res.status).toBe(200);
      expect(res.body).toEqual({ data: [], count: 0 });
    }
  });

  it("fetches a proposal by id with vote tallies", async () => {
    const res = await request(app).get("/governance/proposals/42");
    expect(res.status).toBe(200);
    expect(res.body.data.proposal_id).toBe(42);
    expect(res.body.data.votes_for).toBeGreaterThan(res.body.data.votes_against);
    expect(res.body.data.status).toBe("Active");
  });

  it("serialises a non-numeric proposal id as null instead of crashing", async () => {
    const res = await request(app).get("/governance/proposals/not-a-number");
    expect(res.status).toBe(200);
    expect(res.body.data.proposal_id).toBeNull();
  });

  it.each(["for", "against", "abstain"])(
    "records a %s vote for the authenticated voter",
    async (choice) => {
      const res = await authed(
        request(app).post("/governance/proposals/7/vote")
      ).send({ choice });
      expect(res.status).toBe(200);
      expect(res.body.data).toMatchObject({
        proposal_id: 7,
        voter: ADDRESS,
        choice,
        message: "Vote recorded",
      });
      expect(res.body.data.voting_power).toBeGreaterThan(0);
    }
  );

  it("returns 500 voting without an authenticated user", async () => {
    const res = await request(app)
      .post("/governance/proposals/7/vote")
      .send({ choice: "for" });
    expect(res.status).toBe(500);
    expect(res.body).toEqual({ error: "Failed to cast vote" });
  });

  it("cancels a proposal by id", async () => {
    const res = await authed(request(app).post("/governance/proposals/9/cancel"));
    expect(res.status).toBe(200);
    expect(res.body).toEqual({ message: "Proposal cancelled", proposal_id: 9 });
  });
});

describe("delegation and voting power", () => {
  it("delegates to the requested address", async () => {
    const res = await authed(request(app).post("/governance/delegation")).send({
      delegate_to: "GDELEGATE",
    });
    expect(res.status).toBe(200);
    expect(res.body.data).toMatchObject({
      delegator: ADDRESS,
      delegate_to: "GDELEGATE",
      message: "Delegation set",
    });
    expect(res.body.data.power_delegated).toBeGreaterThan(0);
  });

  it("returns 500 delegating without an authenticated user", async () => {
    const res = await request(app)
      .post("/governance/delegation")
      .send({ delegate_to: "GDELEGATE" });
    expect(res.status).toBe(500);
    expect(res.body).toEqual({ error: "Failed to delegate" });
  });

  it("revokes delegation for the authenticated user", async () => {
    const res = await authed(request(app).post("/governance/delegation/revoke"));
    expect(res.status).toBe(200);
    expect(res.body).toEqual({ message: "Delegation revoked", user: ADDRESS });
  });

  it("returns 500 revoking without an authenticated user", async () => {
    const res = await request(app).post("/governance/delegation/revoke");
    expect(res.status).toBe(500);
    expect(res.body).toEqual({ error: "Failed to revoke delegation" });
  });

  it("reports voting power whose total is base plus delegated", async () => {
    const res = await request(app).get("/governance/voting-power/GUSER123");
    expect(res.status).toBe(200);
    expect(res.body.data.user).toBe("GUSER123");
    expect(res.body.data.total_power).toBe(
      res.body.data.base_power + res.body.data.delegated_power
    );
  });
});

describe("treasury", () => {
  it("creates a fund with zero balance and usage", async () => {
    const res = await authed(request(app).post("/governance/treasury/funds")).send({
      fund_name: "grants",
      budget_limit: 250000,
      period_ledgers: 52560,
    });
    expect(res.status).toBe(201);
    expect(res.body.data).toEqual({
      name: "grants",
      balance: 0,
      budget_limit: 250000,
      budget_used: 0,
      period_ledgers: 52560,
    });
  });

  it("lists funds with a matching count and sane budgets", async () => {
    const res = await request(app).get("/governance/treasury/funds");
    expect(res.status).toBe(200);
    expect(res.body.count).toBe(res.body.data.length);
    expect(res.body.count).toBeGreaterThan(0);
    for (const fund of res.body.data) {
      expect(fund.budget_used).toBeLessThanOrEqual(fund.budget_limit);
      expect(fund.period_ledgers).toBeGreaterThan(0);
    }
  });

  it("requests an allocation pending multi-sig approval", async () => {
    const res = await authed(
      request(app).post("/governance/treasury/allocations")
    ).send({
      recipient: "GRECIPIENT",
      fund_name: "operations",
      amount: 12000,
      purpose: "Q1 audit",
    });
    expect(res.status).toBe(201);
    expect(res.body.data).toMatchObject({
      recipient: "GRECIPIENT",
      fund_name: "operations",
      amount: 12000,
      approved: false,
      approval_count: 0,
    });
    expect(res.body.data.required_approvals).toBeGreaterThan(1);
  });

  it("approves an allocation as the authenticated signer", async () => {
    const res = await authed(
      request(app).post("/governance/treasury/allocations/3/approve")
    );
    expect(res.status).toBe(200);
    expect(res.body).toMatchObject({
      message: "Allocation approved",
      allocation_id: 3,
      signer: ADDRESS,
    });
  });

  it("returns 500 approving without an authenticated user", async () => {
    const res = await request(app).post(
      "/governance/treasury/allocations/3/approve"
    );
    expect(res.status).toBe(500);
    expect(res.body).toEqual({ error: "Failed to approve allocation" });
  });

  it("executes an allocation and returns a transaction hash", async () => {
    const res = await authed(
      request(app).post("/governance/treasury/allocations/3/execute")
    );
    expect(res.status).toBe(200);
    expect(res.body.message).toBe("Allocation executed");
    expect(res.body.allocation_id).toBe(3);
    expect(res.body.transaction_hash).toBeTruthy();
  });
});

describe("disputes", () => {
  it("files a dispute with the authenticated plaintiff", async () => {
    const res = await authed(request(app).post("/governance/disputes")).send({
      defendant: "GDEFENDANT",
      description: "Unauthorized access claim",
      evidence_uri: "ipfs://evidence",
      stake_amount: 500,
    });
    expect(res.status).toBe(201);
    expect(res.body.data).toMatchObject({
      dispute_id: 1,
      plaintiff: ADDRESS,
      defendant: "GDEFENDANT",
      status: "Filed",
      votes_for: 0,
      votes_against: 0,
      votes_abstain: 0,
    });
  });

  it("returns 500 filing without an authenticated user", async () => {
    const res = await request(app)
      .post("/governance/disputes")
      .send({ defendant: "GDEFENDANT", description: "x" });
    expect(res.status).toBe(500);
    expect(res.body).toEqual({ error: "Failed to file dispute" });
  });

  it("fetches a dispute by id", async () => {
    const res = await request(app).get("/governance/disputes/11");
    expect(res.status).toBe(200);
    expect(res.body.data.dispute_id).toBe(11);
    expect(res.body.data.status).toBe("Voting");
  });

  it("records a juror vote", async () => {
    const res = await authed(request(app).post("/governance/disputes/11/vote")).send({
      outcome: "for",
    });
    expect(res.status).toBe(200);
    expect(res.body).toMatchObject({
      message: "Vote recorded",
      dispute_id: 11,
      juror: ADDRESS,
      outcome: "for",
    });
  });

  it("accepts submitted evidence", async () => {
    const res = await authed(
      request(app).post("/governance/disputes/11/evidence")
    ).send({ evidence_uri: "ipfs://proof", is_plaintiff: true });
    expect(res.status).toBe(200);
    expect(res.body).toMatchObject({
      message: "Evidence submitted",
      dispute_id: 11,
      evidence_uri: "ipfs://proof",
    });
  });

  it("files an appeal against a dispute", async () => {
    const res = await authed(
      request(app).post("/governance/disputes/11/appeals")
    ).send({ reason: "New evidence" });
    expect(res.status).toBe(201);
    expect(res.body).toMatchObject({
      message: "Appeal filed",
      dispute_id: 11,
      appeal_id: 1,
    });
  });
});

describe("health", () => {
  it("reports all subsystems connected with a deterministic timestamp", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-01-01T00:00:00.000Z"));
    const res = await request(app).get("/governance/health");
    expect(res.status).toBe(200);
    expect(res.body).toEqual({
      status: "healthy",
      governance_connected: true,
      treasury_connected: true,
      dispute_resolution_connected: true,
      timestamp: "2026-01-01T00:00:00.000Z",
    });
  });

  it("404s unknown governance routes", async () => {
    const res = await request(app).get("/governance/nope");
    expect(res.status).toBe(404);
  });
});
