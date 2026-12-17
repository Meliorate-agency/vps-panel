import { NextRequest } from "next/server";
import { agent, type TransferBundleInfo } from "@/lib/agent";
import { writeAudit } from "@/lib/audit";
import { blocked, clientIp, noteFailure, overLimit } from "@/lib/networks/peer";
import {
  LINK_ID,
  addServed,
  bindClient,
  completeLink,
  getLink,
  linkState,
  noteWrongSecret,
  revokeLink,
  secretMatches,
  type LinkRow,
} from "@/lib/serverSnapshots/links";
import { relaySnapshotFile } from "@/lib/serverSnapshots/relay";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

const CLIENT_ID = /^[A-Za-z0-9_-]{16,64}$/;
const BUNDLE = /^xfer-[a-z0-9]{20}$/;
const PER_MINUTE = 60;
const MAX_SERVED_FACTOR = 3;
const COUNT_STEP = 64 * 1024 * 1024;

function plain(status: number, message: string): Response {
  return Response.json({ error: message }, { status, headers: { "cache-control": "no-store" } });
}

type Authorized = { row: LinkRow; bundle: TransferBundleInfo; ip: string };

async function authorize(req: NextRequest, id: string): Promise<Authorized | Response> {
  const ip = clientIp(req);
  if (blocked(ip)) return plain(429, "too many bad requests from this address; try again in a few minutes");
  if (overLimit("transfer-pull", ip, PER_MINUTE, 60_000)) return plain(429, "too many requests");
  const notFound = () => plain(404, "no such link");
  if (!LINK_ID.test(id)) return notFound();
  const auth = req.headers.get("authorization") ?? "";
  const secret = auth.startsWith("Bearer ") ? auth.slice(7).trim() : "";
  const row = getLink(id);
  if (!row || !BUNDLE.test(row.snapshot) || !secret || !secretMatches(row, secret)) {
    noteFailure(ip);
    if (row && secret && BUNDLE.test(row.snapshot) && noteWrongSecret(id)) {
      writeAudit({
        actorId: null,
        action: "transfer.link.locked",
        target: row.snapshot,
        result: "error",
        message: `link ${id} revoked after repeated wrong secrets; last from ip=${ip}`,
      });
    }
    return notFound();
  }
  const state = linkState(row);
  if (state === "revoked" || state === "done") return plain(410, "this link is no longer valid");
  if (state === "expired") return plain(410, "this link has expired; send the transfer again");
  const clientId = req.headers.get("x-snapshot-client") ?? "";
  if (!CLIENT_ID.test(clientId)) return plain(400, "missing or invalid X-Snapshot-Client");
  const bound = bindClient(id, clientId, ip);
  if (bound === "other") return plain(409, "another server is already pulling with this link");
  const bundle = await agent.transfers.bundle(row.snapshot).catch(() => null);
  if (!bundle || !bundle.sha256) {
    revokeLink(id);
    return plain(410, "the transfer this link was for is gone");
  }
  if (row.bytes_served >= MAX_SERVED_FACTOR * bundle.size) {
    return plain(410, "this link has served the file three times over; send the transfer again");
  }
  return { row, bundle, ip };
}

function bundleHeaders(res: Response, b: TransferBundleInfo): Response {
  const headers = new Headers(res.headers);
  headers.set("X-Snapshot-Name", b.name);
  headers.set("X-Snapshot-Size", String(b.size));
  headers.set("X-Snapshot-Sha256", b.sha256);
  headers.set("X-Snapshot-Format", String(b.format));
  headers.set("X-Snapshot-Panel-Commit", b.panel_commit);
  return new Response(res.body, { status: res.status, headers });
}

function agentPath(name: string): string {
  return `/transfers/bundles/${encodeURIComponent(name)}/file`;
}

export async function HEAD(req: NextRequest, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const a = await authorize(req, id);
  if (a instanceof Response) return a;
  const res = await relaySnapshotFile({ name: a.bundle.name, agentPath: agentPath(a.bundle.name), method: "HEAD", range: null, ifRange: null });
  return bundleHeaders(res, a.bundle);
}

export async function GET(req: NextRequest, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const a = await authorize(req, id);
  if (a instanceof Response) return a;
  let pending = 0;
  const res = await relaySnapshotFile({
    name: a.bundle.name,
    agentPath: agentPath(a.bundle.name),
    method: "GET",
    range: req.headers.get("range"),
    ifRange: req.headers.get("if-range"),
    onBytes: (n) => {
      pending += n;
      if (pending >= COUNT_STEP) {
        addServed(id, pending);
        pending = 0;
      }
    },
    onEnd: () => {
      addServed(id, pending);
      pending = 0;
    },
  });
  return bundleHeaders(res, a.bundle);
}

export async function DELETE(req: NextRequest, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const a = await authorize(req, id);
  if (a instanceof Response) return a;
  completeLink(id);
  return Response.json({ ok: true }, { headers: { "cache-control": "no-store" } });
}
