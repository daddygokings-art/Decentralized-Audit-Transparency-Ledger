import http from "http";
import { ApolloServer } from "@apollo/server";
import { expressMiddleware } from "@as-integrations/express4";
import express from "express";
import { WebSocketServer, WebSocket } from "ws";
import { useServer } from "graphql-ws/dist/use/ws";
import { makeExecutableSchema } from "@graphql-tools/schema";
import { GraphQLError } from "graphql";
import { typeDefs } from "./schema";
import { createEventLoaders, resolvers } from "./resolvers";
import { validateKey } from "../../rest/src/keys";
import type { Role } from "./auth";

export interface ServerConfig {
  port: number;
  apiKey: string;
  maxWsConnections: number;
}

function parsePositiveInt(value: string | undefined, fallback: number): number {
  const parsed = Number.parseInt(value ?? "", 10);
  return Number.isInteger(parsed) && parsed > 0 ? parsed : fallback;
}

export function getServerConfig(env: NodeJS.ProcessEnv = process.env): ServerConfig {
  return {
    port: parsePositiveInt(env.PORT, 4000),
    apiKey: env.API_KEY ?? "dev-key",
    maxWsConnections: parsePositiveInt(env.MAX_WS_CONNECTIONS, 100),
  };
}

const { port: PORT, maxWsConnections: MAX_WS_CONNECTIONS } = getServerConfig();

export function healthPayload(startedAt: number, now = Date.now()) {
  return {
    status: "ok",
    service: "graphql",
    uptime: Math.floor((now - startedAt) / 1000),
    timestamp: new Date(now).toISOString(),
  };
}

export function metricsPayload(startedAt: number, now = Date.now()): string {
  return [
    "# HELP graphql_uptime_seconds GraphQL service uptime",
    "# TYPE graphql_uptime_seconds gauge",
    `graphql_uptime_seconds ${Math.floor((now - startedAt) / 1000)}`,
  ].join("\n");
}

export function graphqlValidation(req: any, res: any, next: () => void): void {
  if (req.method === "POST" && req.path === "/graphql") {
    if (!req.body || typeof req.body !== "object" || typeof req.body.query !== "string") {
      res.status(400).json({ errors: [{ message: "GraphQL query must be a string" }] });
      return;
    }
  }
  next();
}

const schema = makeExecutableSchema({ typeDefs, resolvers });

const activeConnections = new Set<WebSocket>();

async function main() {
  const app = express();
  app.use(express.json({ limit: "1mb" }));
  app.use(graphqlValidation);

  const httpServer = http.createServer(app);

  const wsServer = new WebSocketServer({ server: httpServer, path: "/graphql" });

  wsServer.on("connection", (ws) => {
    if (activeConnections.size >= MAX_WS_CONNECTIONS) {
      ws.close(1013, "Too many connections");
      return;
    }
    activeConnections.add(ws);
    ws.on("close", () => activeConnections.delete(ws));
  });

  const cleanup = useServer(
    {
      schema,
      context: (ctx) => {
        const connectionParams = (ctx.connectionParams ?? {}) as Record<string, string>;
        const apiKey = connectionParams["x-api-key"] ?? connectionParams.authorization?.replace("Bearer ", "");
        const record = apiKey ? validateKey(apiKey) : null;
        return { apiKey, role: record?.role as Role | undefined, subscriptionAuthRequired: true };
      },
    },
    wsServer,
  );

  const apollo = new ApolloServer({
    schema,
    plugins: [
      {
        async serverWillStart() {
          return {
            async drainServer() {
              await cleanup.dispose();
            },
          };
        },
      },
    ],
  });

  await apollo.start();

  app.use(
    "/graphql",
    expressMiddleware(apollo, {
      context: async ({ req }) => {
        const apiKey = (req.headers["x-api-key"] ?? req.headers["authorization"]?.replace("Bearer ", "")) as string | undefined;
        let role: Role | undefined;
        if (apiKey) {
          const record = validateKey(apiKey);
          if (record) {
            role = record.role as Role;
          }
        }
        return { apiKey, role, eventLoaders: createEventLoaders() };
      },
    })
  );

  // Health check endpoints (#268)
  const graphqlStartTime = Date.now();

  app.get("/healthz", (_req, res) => {
    res.json(healthPayload(graphqlStartTime));
  });

  app.get("/readyz", (_req, res) => {
    const checks: Record<string, { status: string; latencyMs?: number }> = {};

    const schemaCheckStart = Date.now();
    try {
      const op = { kind: "query" as const, name: { kind: "Name" as const, value: "__typename" } };
      checks.schema = { status: "ok", latencyMs: Date.now() - schemaCheckStart };
    } catch {
      checks.schema = { status: "failed", latencyMs: Date.now() - schemaCheckStart };
    }

    const allHealthy = Object.values(checks).every((c) => c.status === "ok");
    res.status(allHealthy ? 200 : 503).json({
      status: allHealthy ? "ready" : "not_ready",
      service: "graphql",
      checks,
      timestamp: new Date().toISOString(),
    });
  });

  app.get("/health", (_req, res) => {
    res.json(healthPayload(graphqlStartTime));
  });

  app.get("/metrics", (_req, res) => {
    res.setHeader("Content-Type", "text/plain; version=0.0.4");
    res.send(metricsPayload(graphqlStartTime));
  });

  await new Promise<void>((resolve) => httpServer.listen(PORT, resolve));
  console.log(`GraphQL ready at http://localhost:${PORT}/graphql`);
  console.log(`Subscriptions via ws://localhost:${PORT}/graphql`);
}

if (require.main === module) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
