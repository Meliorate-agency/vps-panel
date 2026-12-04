import { NextRequest } from "next/server";
import http from "node:http";
import { relayBody } from "@/lib/agent";
import { config } from "@/lib/config";
import { getSession } from "@/lib/auth";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

export async function GET(req: NextRequest) {
  const session = await getSession();
  if (!session || session.needsTotp) {
    return new Response("unauthorized", { status: 401 });
  }
  if (session.role !== "admin") {
    return new Response("forbidden", { status: 403 });
  }

  const sp = req.nextUrl.searchParams;
  const root = sp.get("root");
  const path = sp.get("path");
  if (!root || !path) {
    return new Response("root and path are required", { status: 400 });
  }

  const query = new URLSearchParams({ root, path });
  if (sp.get("inline") === "1") query.set("inline", "true");

  return new Promise<Response>((resolve) => {
    const upstream = http.request(
      {
        socketPath: config.agentSocket,
        method: "GET",
        path: `/files/download?${query.toString()}`,
        headers: { Authorization: `Bearer ${config.agentToken}` },
      },
      (res) => {
        const status = res.statusCode ?? 500;
        if (status >= 400) {
          const chunks: Buffer[] = [];
          res.on("data", (c: Buffer) => chunks.push(c));
          res.on("end", () =>
            resolve(
              new Response(Buffer.concat(chunks).toString("utf8") || "download failed", {
                status,
                headers: { "Content-Type": "application/json" },
              }),
            ),
          );
          return;
        }

        const body = relayBody(res);

        const headers = new Headers();
        for (const h of [
          "content-type",
          "content-length",
          "content-disposition",
          "x-content-type-options",
        ]) {
          const v = res.headers[h];
          if (typeof v === "string") headers.set(h, v);
        }
        headers.set("Cache-Control", "private, no-store");
        resolve(new Response(body, { status, headers }));
      },
    );
    upstream.on("error", (e) =>
      resolve(new Response(`agent unreachable: ${e.message}`, { status: 502 })),
    );
    upstream.end();
  });
}
