import { NextRequest } from "next/server";
import http from "node:http";
import { Readable, Transform, pipeline } from "node:stream";
import { config } from "@/lib/config";
import { getSession } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { originRefusal } from "@/lib/csrf";
import { uploadLimitMb } from "@/lib/uploadLimit";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

type Relayed = { code: number; body: string };

export async function POST(req: NextRequest) {
  const refused = originRefusal(req.headers);
  if (refused) return new Response(refused.message, { status: refused.status });

  const session = await getSession();
  if (!session || session.needsTotp) {
    return new Response("unauthorized", { status: 401 });
  }
  if (session.role !== "admin") {
    return new Response("forbidden", { status: 403 });
  }

  const sp = req.nextUrl.searchParams;
  const root = sp.get("root");
  const name = sp.get("name");
  if (!root || !name) {
    return new Response("root and name are required", { status: 400 });
  }
  if (!req.body) {
    return new Response("empty request body", { status: 400 });
  }

  const limitMb = uploadLimitMb();
  const limit = limitMb * 1024 * 1024;
  const tooLarge: Relayed = {
    code: 413,
    body: JSON.stringify({
      error: `larger than the ${limitMb} MB upload limit (Settings > Panel > Uploads)`,
    }),
  };
  const lengthHeader = req.headers.get("content-length");
  const declared = lengthHeader !== null && /^\d+$/.test(lengthHeader) ? Number(lengthHeader) : null;

  const query = new URLSearchParams({ root, path: sp.get("path") ?? "", name });
  if (sp.get("overwrite") === "1") query.set("overwrite", "true");

  const status: Relayed =
    declared !== null && declared > limit
      ? tooLarge
      : await new Promise<Relayed>((resolve) => {
          let stopped: Relayed | null = null;
          const finish = (r: Relayed) => resolve(stopped ?? r);
          let answering = false;
          let sending = false;

          let received = 0;
          const counter = new Transform({
            transform(chunk: Buffer, _enc, cb) {
              received += chunk.length;
              if (received > limit) {
                stopped = tooLarge;
                return cb(new Error("over the upload limit"));
              }
              cb(null, chunk);
            },
            flush(cb) {
              if (declared !== null && received !== declared) {
                stopped = {
                  code: 400,
                  body: JSON.stringify({
                    error: `the upload was cut short: ${received} of ${declared} bytes arrived`,
                  }),
                };
                return cb(new Error("body ended early"));
              }
              cb();
            },
          });

          const upstream = http.request(
            {
              socketPath: config.agentSocket,
              method: "POST",
              path: `/files/upload?${query.toString()}`,
              headers: {
                Authorization: `Bearer ${config.agentToken}`,
                "Content-Type": "application/octet-stream",
                Expect: "100-continue",
              },
            },
            (res) => {
              answering = true;
              clearTimeout(unasked);
              const chunks: Buffer[] = [];
              res.on("data", (c: Buffer) => chunks.push(c));
              res.on("end", () => {
                finish({
                  code: res.statusCode ?? 500,
                  body: Buffer.concat(chunks).toString("utf8"),
                });
                if (!sending) {
                  upstream.destroy();
                  req.body?.cancel().catch(() => {});
                }
              });
              res.on("error", () => {
                const code = res.statusCode ?? 502;
                finish({
                  code: code >= 400 ? code : 502,
                  body: Buffer.concat(chunks).toString("utf8") || "the agent's answer was cut off",
                });
              });
            },
          );
          let browserFailed = false;
          const mb = () => `${(received / (1024 * 1024)).toFixed(received < 10 * 1024 * 1024 ? 1 : 0)} MB`;
          const broken = (): Relayed =>
            browserFailed
              ? {
                  code: 400,
                  body: JSON.stringify({
                    error: `the upload was cut short: the connection from the browser closed after ${mb()}`,
                  }),
                }
              : {
                  code: 502,
                  body: JSON.stringify({
                    error:
                      `the upload stopped after ${mb()}: the agent closed the connection without giving a reason. ` +
                      "Most often the disk filled up, or the agent was restarted (a panel update restarts it). " +
                      "The file was not saved. Check the free space on the Dashboard, then upload it again.",
                  }),
                };
          upstream.on("error", (e) => {
            clearTimeout(unasked);
            if (answering && !stopped) return;
            finish(sending ? broken() : { code: 502, body: `agent unreachable: ${e.message}` });
          });
          const send = () => {
            if (sending || answering) return;
            sending = true;
            clearTimeout(unasked);
            const source = Readable.fromWeb(req.body as Parameters<typeof Readable.fromWeb>[0]);
            source.once("error", () => {
              browserFailed = true;
            });
            pipeline(source, counter, upstream, (err) => {
              if (!err || (answering && !stopped)) return;
              finish(broken());
            });
          };
          upstream.once("continue", send);
          const unasked = setTimeout(send, 3000);
        });

  writeAudit({
    actorId: session.userId,
    action: "files.upload",
    target: `${root}:${sp.get("path") ?? ""}/${name}`,
    result: status.code < 400 ? "ok" : "error",
    message: status.code < 400 ? undefined : status.body.slice(0, 300),
  });

  return new Response(status.body || (status.code < 400 ? "{}" : "upload failed"), {
    status: status.code,
    headers: { "Content-Type": "application/json" },
  });
}
