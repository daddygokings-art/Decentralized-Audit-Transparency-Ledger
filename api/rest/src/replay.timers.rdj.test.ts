import { describe, it, expect, vi, afterEach } from "vitest";
import express from "express";
import request from "supertest";
import { createReplayRouter, clearReplayState } from "./replay";

describe("replay timer cleanup", () => {
  afterEach(() => {
    clearReplayState();
    vi.useRealTimers();
  });

  it("leaves no pending timers after clearReplayState", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const app = express();
    app.use(express.json());
    app.use("/v1", createReplayRouter());
    for (let i = 0; i < 3; i++) {
      await request(app).post("/v1/replay").send({ fromLedger: 1, toLedger: 5 });
    }
    expect(vi.getTimerCount()).toBeGreaterThan(0);
    clearReplayState();
    expect(vi.getTimerCount()).toBe(0);
  });
});
