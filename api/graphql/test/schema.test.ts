import { describe, expect, it } from "vitest";
import { graphql, parse, validate } from "graphql";
import { schema, typeDefs } from "../src/schema";

describe("schema", () => {
  it("parses SDL and exposes core object, input, enum, scalar, and directive definitions", () => {
    const document = parse(typeDefs);
    const names = document.definitions.map((definition: any) => definition.name?.value).filter(Boolean);
    expect(names).toEqual(expect.arrayContaining([
      "Event", "ContractStats", "GovernanceEvent", "RoleAssignment", "CapConfig",
      "EventFilter", "EventInput", "Query", "Mutation", "Subscription", "JSON",
      "key", "external", "requires", "provides",
    ]));
    expect(schema.getQueryType()?.getFields()).toHaveProperty("events");
    expect(schema.getMutationType()?.getFields()).toHaveProperty("logEvent");
    expect(schema.getSubscriptionType()?.getFields()).toHaveProperty("eventLogged");
    expect(schema.getType("Event")?.astNode?.directives?.[0].name.value).toBe("key");
  });

  it("defines Event fields and federation types with expected nullability", () => {
    const event: any = schema.getType("Event");
    expect(Object.keys(event.getFields())).toEqual(expect.arrayContaining([
      "id", "index", "timestamp", "event_type", "submitter", "metadata",
      "event_hash", "prev_hash", "relatedEvents",
    ]));
    expect(String(event.getFields().id.type)).toBe("String!");
    expect(String(event.getFields().relatedEvents.type)).toBe("[Event!]!");
    expect(schema.getType("_Service")).toBeDefined();
    expect(schema.getType("_Entity")).toBeDefined();
  });

  it("exposes enum values and input defaults", () => {
    const role: any = schema.getType("Role");
    expect(role.getValues().map((value: any) => value.name)).toEqual(["Admin", "Operator", "Auditor", "Viewer"]);
    const events = schema.getQueryType()!.getFields().events;
    expect(events.args.find((arg) => arg.name === "limit")?.defaultValue).toBe(50);
    expect(events.args.find((arg) => arg.name === "offset")?.defaultValue).toBe(0);
  });

  it("validates valid operations and reports malformed or unknown fields", () => {
    expect(validate(schema, parse("{ __typename }"))).toEqual([]);
    expect(validate(schema, parse("{ notAField }"))[0].message).toContain("notAField");
    expect(() => parse("{ events( }")).toThrow();
    expect(validate(schema, parse("query { event(index: \"no\") { id } }")).length).toBeGreaterThan(0);
  });

  it("answers introspection without external services", async () => {
    const result = await graphql({
      schema,
      source: "{ __schema { queryType { name } mutationType { name } subscriptionType { name } } }",
    });
    expect(result.errors).toBeUndefined();
    expect(result.data?.__schema).toEqual({
      queryType: { name: "Query" },
      mutationType: { name: "Mutation" },
      subscriptionType: { name: "Subscription" },
    });
  });
});
