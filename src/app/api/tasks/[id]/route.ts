import { NextRequest } from "next/server";
import { agent, AgentError } from "@/lib/agent";
import { getSession } from "@/lib/auth";

export const dynamic = "force-dynamic";
export const runtime = "nodejs";

export async function GET(
  _req: NextRequest,
  { params }: { params: Promise<{ id: string }> },
) {
  const session = await getSession();
  if (!session || session.needsTotp)
    return new Response("unauthorized", { status: 401 });
  if (session.role !== "admin") return new Response("admins only", { status: 403 });
  const { id } = await params;
  if (!/^[a-zA-Z0-9-]{1,64}$/.test(id)) {
    return new Response("invalid id", { status: 400 });
  }
  try {
    const task = await agent.tasks.get(id);
    return Response.json(task);
  } catch (e) {
    if (e instanceof AgentError) {
      return new Response(e.body || "agent error", { status: e.status });
    }
    return new Response(e instanceof Error ? e.message : String(e), {
      status: 502,
    });
  }
}
