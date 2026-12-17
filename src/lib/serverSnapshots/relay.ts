import "server-only";
import http from "node:http";
import { relayBody } from "@/lib/agent";
import { config } from "@/lib/config";

export const SNAPSHOT_NAME = /^[a-z0-9][a-z0-9-]{0,40}-\d{8}-\d{6}Z$/;

const PASS_HEADERS = [
  "content-type",
  "content-length",
  "content-range",
  "accept-ranges",
  "etag",
  "content-disposition",
  "x-content-type-options",
];

export function relaySnapshotFile(opts: {
  name: string;
  agentPath?: string;
  method: "GET" | "HEAD";
  range: string | null;
  ifRange: string | null;
  onBytes?: (n: number) => void;
  onEnd?: () => void;
}): Promise<Response> {
  const headers: Record<string, string> = { Authorization: `Bearer ${config.agentToken}` };
  if (opts.range) headers.Range = opts.range;
  if (opts.ifRange) headers["If-Range"] = opts.ifRange;
  return new Promise<Response>((resolve) => {
    const upstream = http.request(
      {
        socketPath: config.agentSocket,
        method: opts.method,
        path: opts.agentPath ?? `/server-snapshots/${encodeURIComponent(opts.name)}/file`,
        headers,
      },
      (res) => {
        const status = res.statusCode ?? 500;
        const out = new Headers();
        for (const h of PASS_HEADERS) {
          const v = res.headers[h];
          if (typeof v === "string") out.set(h, v);
        }
        out.set("Cache-Control", "private, no-store, no-transform");
        if (status >= 400 && status !== 416) {
          const chunks: Buffer[] = [];
          res.on("data", (c: Buffer) => chunks.push(c));
          res.on("end", () =>
            resolve(
              new Response(Buffer.concat(chunks).toString("utf8") || "download failed", {
                status,
                headers: { "Content-Type": "application/json", "Cache-Control": "no-store" },
              }),
            ),
          );
          return;
        }
        if (opts.method === "HEAD" || status === 416) {
          res.resume();
          resolve(new Response(null, { status, headers: out }));
          return;
        }
        if (!opts.onBytes && !opts.onEnd) {
          resolve(new Response(relayBody(res), { status, headers: out }));
          return;
        }
        let ended = false;
        const end = () => {
          if (ended) return;
          ended = true;
          opts.onEnd?.();
        };
        res.on("close", end);
        const counted = relayBody(res, end).pipeThrough(
          new TransformStream<Uint8Array, Uint8Array>({
            transform(chunk, controller) {
              opts.onBytes?.(chunk.byteLength);
              controller.enqueue(chunk);
            },
            flush() {
              end();
            },
          }),
        );
        resolve(new Response(counted, { status, headers: out }));
      },
    );
    upstream.on("error", (e) => resolve(new Response(`agent unreachable: ${e.message}`, { status: 502 })));
    upstream.end();
  });
}
