import { describe, it, expect, vi } from "vitest";
import { validationErrorResponse, validateQuery, validateParams, validateBody, errorHandler } from "./validation";

function mockRes() {
  const res: any = { statusCode: 200, body: undefined, locals: {},
    status: vi.fn(function (c: number) { res.statusCode = c; return res; }),
    json: vi.fn(function (b: unknown) { res.body = b; return res; }) };
  return res;
}

describe("validationErrorResponse", () => {
  it("maps ajv errors to field/message details", () => {
    const out = validationErrorResponse("Bad", [
      { instancePath: "/limit", keyword: "type", params: {}, message: "must be integer" } as any,
      { instancePath: "", keyword: "required", params: { missingProperty: "type" }, message: "must have required property" } as any,
    ]);
    expect(out.error.code).toBe("VALIDATION_ERROR");
    expect(out.error.details).toEqual([
      { field: "limit", message: "must be integer" },
      { field: "type", message: "must have required property" },
    ]);
  });
  it("handles null/undefined errors and custom codes", () => {
    expect(validationErrorResponse("X", null).error.details).toEqual([]);
    expect(validationErrorResponse("X", undefined, "CUSTOM").error.code).toBe("CUSTOM");
  });
  it("defaults missing messages", () => {
    const out = validationErrorResponse("Bad", [{ instancePath: "/a/b", keyword: "type", params: {} } as any]);
    expect(out.error.details![0]).toEqual({ field: "a.b", message: "is invalid" });
  });
});

describe("validateQuery", () => {
  it("accepts a valid query and stores it in locals", () => {
    const res = mockRes(); const next = vi.fn();
    validateQuery("eventListQuery")({ query: {} } as any, res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(res.locals.validatedQuery).toEqual({});
  });
  it("rejects unknown query properties with 400", () => {
    const res = mockRes(); const next = vi.fn();
    validateQuery("eventListQuery")({ query: { bogus: "1" } } as any, res, next);
    expect(res.statusCode).toBe(400); expect(next).not.toHaveBeenCalled();
    expect(res.body.error.message).toMatch(/Invalid query/);
  });
});

describe("validateParams", () => {
  it("accepts a valid event type param", () => {
    const res = mockRes(); const next = vi.fn();
    validateParams("eventTypeParams")({ params: { type: "payment" } } as any, res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(res.locals.validatedParams).toEqual({ type: "payment" });
  });
  it("rejects malformed params", () => {
    const res = mockRes();
    validateParams("eventTypeParams")({ params: { type: "Bad Type!" } } as any, res, vi.fn());
    expect(res.statusCode).toBe(400);
  });
  it("rejects missing required params", () => {
    const res = mockRes();
    validateParams("eventTypeParams")({ params: {} } as any, res, vi.fn());
    expect(res.statusCode).toBe(400);
    expect(res.body.error.details.length).toBeGreaterThan(0);
  });
});

describe("validateBody", () => {
  it("accepts a valid body", () => {
    const res = mockRes(); const next = vi.fn();
    validateBody("eventFilter")({ body: { type: "payment" } } as any, res, next);
    expect(next).toHaveBeenCalledOnce();
    expect(res.locals.validatedBody).toEqual({ type: "payment" });
  });
  it("rejects wrong-typed fields and non-object bodies", () => {
    const res1 = mockRes();
    validateBody("eventFilter")({ body: { type: 123 } } as any, res1, vi.fn());
    expect(res1.statusCode).toBe(400);
    const res2 = mockRes();
    validateBody("eventFilter")({ body: "nope" } as any, res2, vi.fn());
    expect(res2.statusCode).toBe(400);
  });
});

describe("errorHandler", () => {
  it("returns a generic 500 without leaking internals", () => {
    const res = mockRes();
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    errorHandler(new Error("secret detail"), {} as any, res, vi.fn());
    expect(res.statusCode).toBe(500);
    expect(res.body.error.code).toBe("INTERNAL_ERROR");
    expect(JSON.stringify(res.body)).not.toContain("secret detail");
    spy.mockRestore();
  });
});
