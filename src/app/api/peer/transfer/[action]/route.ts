import type { NextRequest } from "next/server";
import { peerError, readSignedRequest, signedJson } from "@/lib/networks/peer";
import { TransferError, onAnswer, onPreflight, onProgress, onRequest, onStart, onStatus } from "@/lib/transfers/flow";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

const HANDLERS: Record<string, { perMinute: number; run: (key: string, body: Record<string, unknown>) => Promise<Record<string, unknown>> | Record<string, unknown> }> = {
  preflight: { perMinute: 20, run: onPreflight },
  request: { perMinute: 10, run: onRequest },
  answer: { perMinute: 30, run: onAnswer },
  start: { perMinute: 30, run: onStart },
  status: { perMinute: 120, run: onStatus },
  progress: { perMinute: 60, run: onProgress },
};

export async function POST(req: NextRequest, { params }: { params: Promise<{ action: string }> }) {
  const { action } = await params;
  const h = HANDLERS[action];
  if (!h) return peerError(404, "no such transfer step");
  const r = await readSignedRequest(req, h.perMinute);
  if (r instanceof Response) return r;
  try {
    return signedJson(await h.run(r.key, r.body), r.nonce);
  } catch (e) {
    if (e instanceof TransferError) return peerError(409, e.message);
    console.error(`[transfers] peer ${action}:`, e);
    return peerError(500, "the transfer step failed on this server");
  }
}
