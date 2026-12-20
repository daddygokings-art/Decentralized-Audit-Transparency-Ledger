import { describe, it, expect, vi, afterEach } from "vitest";
import { fetchWithTimeout, FetchTimeoutError } from "./fetchWithTimeout";

function hangingFetch() {
  return vi.fn((_url: string, init?: RequestInit) =>
    new Promise<Response>((_resolve, reject) => {
      init?.signal?.addEventListener("abort", () => reject(new Error("aborted")));
    }),
  );
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("fetchWithTimeout", () => {
  it("aborts a hanging request with a timeout error and clears the timer", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("fetch", hangingFetch());
    const p = fetchWithTimeout("http://x/events", {}, { timeoutMs: 50 });
    const assertion = expect(p).rejects.toBeInstanceOf(FetchTimeoutError);
    await vi.advanceTimersByTimeAsync(50);
    await assertion;
    expect(vi.getTimerCount()).toBe(0);
  });

  it("cancels when the caller signal aborts", async () => {
    vi.stubGlobal("fetch", hangingFetch());
    const ctl = new AbortController();
    const p = fetchWithTimeout("http://x/events", {}, { timeoutMs: 10000, signal: ctl.signal });
    ctl.abort();
    await expect(p).rejects.toThrow("aborted");
  });

  it("returns HTTP error responses untouched and clears the timer", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("fetch", vi.fn(async () => new Response("no", { status: 503 })));
    const res = await fetchWithTimeout("http://x/events");
    expect(res.status).toBe(503);
    expect(vi.getTimerCount()).toBe(0);
  });
});
