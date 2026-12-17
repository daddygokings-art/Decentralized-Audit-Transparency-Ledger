import { describe, it, expect, vi } from "vitest";
import {
  encodeCursor,
  decodeCursor,
  setPaginationHeaders,
  MAX_PAGE_SIZE,
  DEFAULT_PAGE_SIZE,
} from "./pagination";

function mockRes() {
  const headers = new Map<string, string | number>();
  return {
    headers,
    setHeader: vi.fn((name: string, value: string | number) => {
      headers.set(name, value);
    }),
  };
}

describe("encodeCursor / decodeCursor", () => {
  it("round-trips an index", () => {
    expect(decodeCursor(encodeCursor(42))).toEqual({ index: 42 });
  });

  it("round-trips zero and large indexes", () => {
    expect(decodeCursor(encodeCursor(0))).toEqual({ index: 0 });
    expect(decodeCursor(encodeCursor(1_000_000))).toEqual({ index: 1_000_000 });
  });

  it("produces url-safe output without padding characters that need escaping", () => {
    expect(encodeCursor(12345)).not.toMatch(/[+/=]/);
  });

  it("returns null for malformed base64 / non-JSON payloads", () => {
    expect(decodeCursor("!!!not-a-cursor!!!")).toBeNull();
    expect(decodeCursor(Buffer.from("not json").toString("base64url"))).toBeNull();
    expect(decodeCursor("")).toBeNull();
  });

  it("returns null when index is missing or not a number", () => {
    expect(decodeCursor(Buffer.from(JSON.stringify({})).toString("base64url"))).toBeNull();
    expect(
      decodeCursor(Buffer.from(JSON.stringify({ index: "5" })).toString("base64url")),
    ).toBeNull();
    expect(
      decodeCursor(Buffer.from(JSON.stringify({ index: null })).toString("base64url")),
    ).toBeNull();
  });
});

describe("setPaginationHeaders", () => {
  it("always sets total count and page size", () => {
    const res = mockRes();
    setPaginationHeaders(res, "/items", 10, 5, 0, null, null);
    expect(res.headers.get("X-Total-Count")).toBe(10);
    expect(res.headers.get("X-Page-Size")).toBe(5);
  });

  it("emits next and last links on the first page", () => {
    const res = mockRes();
    setPaginationHeaders(res, "/items", 100, 10, 0, encodeCursor(10), null);
    const link = String(res.headers.get("Link"));
    expect(link).toContain(`</items?cursor=${encodeCursor(10)}&limit=10>; rel="next"`);
    expect(link).toContain(`</items?cursor=${encodeCursor(90)}&limit=10>; rel="last"`);
    expect(link).not.toContain('rel="prev"');
    expect(link).not.toContain('rel="first"');
  });

  it("emits prev and first links on a middle page", () => {
    const res = mockRes();
    setPaginationHeaders(res, "/items", 100, 10, 50, encodeCursor(60), encodeCursor(40));
    const link = String(res.headers.get("Link"));
    expect(link).toContain('rel="prev"');
    expect(link).toContain(`</items?cursor=${encodeCursor(0)}&limit=10>; rel="first"`);
    expect(link).toContain('rel="next"');
    expect(link).toContain('rel="last"');
  });

  it("omits last link when already on the last page", () => {
    const res = mockRes();
    setPaginationHeaders(res, "/items", 100, 10, 90, null, encodeCursor(80));
    const link = String(res.headers.get("Link"));
    expect(link).not.toContain('rel="last"');
    expect(link).not.toContain('rel="next"');
    expect(link).toContain('rel="prev"');
  });

  it("omits the Link header entirely for a single page", () => {
    const res = mockRes();
    setPaginationHeaders(res, "/items", 3, 10, 0, null, null);
    expect(res.headers.has("Link")).toBe(false);
  });

  it("handles an empty collection", () => {
    const res = mockRes();
    setPaginationHeaders(res, "/items", 0, 10, 0, null, null);
    expect(res.headers.get("X-Total-Count")).toBe(0);
    expect(res.headers.has("Link")).toBe(false);
  });
});

describe("page size constants", () => {
  it("exposes sane bounds", () => {
    expect(MAX_PAGE_SIZE).toBe(1000);
    expect(DEFAULT_PAGE_SIZE).toBe(50);
    expect(DEFAULT_PAGE_SIZE).toBeLessThan(MAX_PAGE_SIZE);
  });
});
