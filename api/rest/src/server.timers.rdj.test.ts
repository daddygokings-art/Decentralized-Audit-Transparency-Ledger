import { describe, it, expect, vi, afterEach } from "vitest";
import { EventEmitter } from "events";
import { app } from "./server";

describe("SSE heartbeat cleanup", () => {
  afterEach(() => vi.useRealTimers());

  it("clears the heartbeat interval when the response closes", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const res = Object.assign(new EventEmitter(), {
      status: vi.fn().mockReturnThis(),
      setHeader: vi.fn(),
      flushHeaders: vi.fn(),
      write: vi.fn(),
      end: vi.fn(),
    });
    const layer = (app as any)._router.stack
      .filter((l: any) => l.name === "router")
      .flatMap((l: any) => l.handle.stack)
      .find((l: any) => l.route?.path === "/events/stream");
    const req = { query: {}, get: () => undefined };
    void layer.route.stack[0].handle(req, res);
    await Promise.resolve();
    expect(vi.getTimerCount()).toBe(1);
    res.emit("close");
    expect(vi.getTimerCount()).toBe(0);
  });
});
