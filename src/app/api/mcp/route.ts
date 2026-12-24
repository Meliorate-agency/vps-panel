import { NextRequest } from "next/server";
import { writeAudit } from "@/lib/audit";
import { getMcpTokenInfo, toolAllowed, verifyMcpToken, type McpCaller } from "@/lib/mcpToken";
import { getTool, listTools } from "@/lib/mcp/registry";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

const PROTOCOL_VERSION = "2025-06-18";

type JsonRpcId = string | number | null;

type JsonRpcRequest = {
  jsonrpc?: string;
  id?: JsonRpcId;
  method?: string;
  params?: unknown;
};

type JsonRpcSuccess = { jsonrpc: "2.0"; id: JsonRpcId; result: unknown };
type JsonRpcError = {
  jsonrpc: "2.0";
  id: JsonRpcId;
  error: { code: number; message: string; data?: unknown };
};

const ERROR_CODES = {
  PARSE_ERROR: -32700,
  INVALID_REQUEST: -32600,
  METHOD_NOT_FOUND: -32601,
  INVALID_PARAMS: -32602,
  INTERNAL_ERROR: -32603,
} as const;

const MAX_BATCH = 20;

function ok(id: JsonRpcId, result: unknown): JsonRpcSuccess {
  return { jsonrpc: "2.0", id, result };
}

function err(id: JsonRpcId, code: number, message: string, data?: unknown): JsonRpcError {
  return { jsonrpc: "2.0", id, error: { code, message, ...(data !== undefined ? { data } : {}) } };
}

type Caller = { key: McpCaller; ip: string };

function clientIp(req: NextRequest): string {
  return (
    req.headers.get("x-real-ip") ||
    req.headers.get("x-forwarded-for")?.split(",")[0]?.trim() ||
    "unknown"
  );
}

const REQUEST_WINDOW_MS = 60_000;
const MAX_REQUESTS = 120;
const FAILURE_WINDOW_MS = 10 * 60_000;
const MAX_AUTH_FAILURES = 10;
type Window = { start: number; count: number };
const requestWindows = new Map<string, Window>();
const failureWindows = new Map<string, Window>();

function countIn(map: Map<string, Window>, key: string, windowMs: number, add: boolean): number {
  const now = Date.now();
  let w = map.get(key);
  if (!w || now - w.start >= windowMs) {
    if (!add) return 0;
    w = { start: now, count: 0 };
    map.set(key, w);
  }
  if (add) w.count += 1;
  if (map.size > 5000) {
    for (const [k, v] of map) if (now - v.start >= windowMs) map.delete(k);
  }
  return w.count;
}

function denyAuth(ip: string, status: number, body: string) {
  countIn(failureWindows, ip, FAILURE_WINDOW_MS, true);
  writeAudit({ actorId: null, action: "mcp.auth", result: "error", message: `via=mcp ip=${ip}; ${body}` });
  return { ok: false as const, status, body };
}

function authorize(
  req: NextRequest,
): ({ ok: true } & Caller) | { ok: false; status: number; body: string } {
  const ip = clientIp(req);
  if (countIn(failureWindows, ip, FAILURE_WINDOW_MS, false) >= MAX_AUTH_FAILURES) {
    return { ok: false, status: 429, body: "too many failed attempts from this address, try again later" };
  }
  if (countIn(requestWindows, ip, REQUEST_WINDOW_MS, true) > MAX_REQUESTS) {
    return { ok: false, status: 429, body: `rate limit: at most ${MAX_REQUESTS} requests per minute` };
  }
  if (!getMcpTokenInfo()) {
    return {
      ok: false,
      status: 503,
      body: "MCP disabled — create a key on the MCP page (Keys tab), or set MCP_TOKEN in /etc/vps-panel/.env.",
    };
  }
  const header = req.headers.get("authorization") ?? "";
  const m = header.match(/^Bearer\s+(.+)$/i);
  if (!m) return denyAuth(ip, 401, "missing bearer token");
  const key = verifyMcpToken(m[1].trim());
  if (!key) return denyAuth(ip, 401, "invalid bearer token");
  return { ok: true, key, ip };
}

function serializeToolsForList(key: McpCaller) {
  return listTools()
    .filter((t) => toolAllowed(key, t))
    .map((t) => ({
    name: t.name,
    description: t.description,
    inputSchema: stripInternalFields(t.inputSchema),
    annotations: t.annotations,
  }));
}

function stripInternalFields<T>(node: T): T {
  if (Array.isArray(node)) {
    return node.map(stripInternalFields) as T;
  }
  if (node && typeof node === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(node as Record<string, unknown>)) {
      if (k === "sensitive") continue;
      out[k] = stripInternalFields(v);
    }
    return out as T;
  }
  return node;
}

async function dispatch(
  message: JsonRpcRequest,
  caller: Caller,
): Promise<JsonRpcSuccess | JsonRpcError | null> {
  const via = `via=mcp ip=${caller.ip} key=${JSON.stringify(caller.key.name)} scope=${caller.key.scope}`;
  const id: JsonRpcId = message.id ?? null;
  if (message.jsonrpc !== "2.0" || typeof message.method !== "string") {
    if (message.id === undefined) return null;
    return err(id, ERROR_CODES.INVALID_REQUEST, "not a valid JSON-RPC 2.0 request");
  }

  const method = message.method;

  if (method === "initialize") {
    return ok(id, {
      protocolVersion: PROTOCOL_VERSION,
      capabilities: { tools: { listChanged: false } },
      serverInfo: { name: "vps-panel", version: "1.0.0" },
    });
  }

  if (method === "notifications/initialized" || method === "initialized") {
    return null;
  }

  if (method === "ping") {
    return ok(id, {});
  }

  if (method === "tools/list") {
    return ok(id, { tools: serializeToolsForList(caller.key) });
  }

  if (method === "tools/call") {
    const params = (message.params ?? {}) as { name?: unknown; arguments?: unknown };
    if (typeof params.name !== "string") {
      return err(id, ERROR_CODES.INVALID_PARAMS, "tools/call: params.name must be a string");
    }
    const tool = getTool(params.name);
    if (!tool) {
      return err(id, ERROR_CODES.METHOD_NOT_FOUND, `unknown tool: ${params.name}`);
    }
    if (!toolAllowed(caller.key, tool)) {
      const reason =
        caller.key.scope === "read" && !tool.readOnly
          ? `${tool.name} needs a full-access MCP key; this key is read-only`
          : `${tool.name} is turned off for this MCP key`;
      writeAudit({
        actorId: null,
        action: "mcp.call",
        target: tool.name,
        result: "error",
        message: `${via}; refused: ${reason}`,
      });
      return err(id, ERROR_CODES.INVALID_REQUEST, reason);
    }
    const args =
      params.arguments && typeof params.arguments === "object" && !Array.isArray(params.arguments)
        ? (params.arguments as Record<string, unknown>)
        : {};

    try {
      const data = await tool.call(args);
      writeAudit({
        actorId: null,
        action: "mcp.call",
        target: tool.name,
        result: "ok",
        message: via,
      });
      return ok(id, {
        content: [
          {
            type: "text",
            text: typeof data === "string" ? data : JSON.stringify(data, null, 2),
          },
        ],
        isError: false,
      });
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      writeAudit({
        actorId: null,
        action: "mcp.call",
        target: tool.name,
        result: "error",
        message: `${via}; ${msg}`,
      });
      return ok(id, {
        content: [{ type: "text", text: msg }],
        isError: true,
      });
    }
  }

  return err(id, ERROR_CODES.METHOD_NOT_FOUND, `unknown method: ${method}`);
}

async function answer(
  message: unknown,
  caller: Caller,
): Promise<JsonRpcSuccess | JsonRpcError | null> {
  if (!message || typeof message !== "object" || Array.isArray(message)) {
    return err(null, ERROR_CODES.INVALID_REQUEST, "not a valid JSON-RPC 2.0 request");
  }
  const request = message as JsonRpcRequest;
  try {
    return await dispatch(request, caller);
  } catch (e) {
    console.error("[mcp] request failed:", e);
    return err(request.id ?? null, ERROR_CODES.INTERNAL_ERROR, "the request could not be finished");
  }
}

export async function POST(req: NextRequest) {
  const auth = authorize(req);
  if (!auth.ok) {
    return new Response(auth.body, {
      status: auth.status,
      headers: { "Content-Type": "text/plain" },
    });
  }

  let payload: unknown;
  try {
    payload = await req.json();
  } catch {
    return Response.json(err(null, ERROR_CODES.PARSE_ERROR, "request body is not valid JSON"), {
      status: 400,
    });
  }

  if (Array.isArray(payload)) {
    if (payload.length > MAX_BATCH) {
      return Response.json(
        err(null, ERROR_CODES.INVALID_REQUEST, `a batch may hold at most ${MAX_BATCH} requests`),
        { status: 400 },
      );
    }
    const out: (JsonRpcSuccess | JsonRpcError)[] = [];
    for (const msg of payload) {
      const r = await answer(msg, auth);
      if (r) out.push(r);
    }
    if (out.length === 0) {
      return new Response(null, { status: 204 });
    }
    return Response.json(out);
  }

  const result = await answer(payload, auth);
  if (!result) {
    return new Response(null, { status: 204 });
  }
  return Response.json(result);
}

export async function GET(req: NextRequest) {
  const auth = authorize(req);
  if (!auth.ok) {
    return new Response(auth.body, {
      status: auth.status,
      headers: { "Content-Type": "text/plain" },
    });
  }
  return new Response("MCP server does not push notifications", {
    status: 405,
    headers: { Allow: "POST" },
  });
}
