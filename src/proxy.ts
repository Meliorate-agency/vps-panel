import { NextResponse } from "next/server";
import type { NextRequest } from "next/server";
import { jwtVerify } from "jose";
import { contentSecurityPolicy, newNonce } from "@/lib/csp";
import { originRefusal } from "@/lib/csrf";

const COOKIE_NAME = "vps_panel_session";
const PUBLIC_PATHS = ["/login", "/totp", "/api/auth/refresh", "/api/mcp"];

export async function proxy(req: NextRequest) {
  const { pathname } = req.nextUrl;

  if (isMutating(req.method)) {
    const refused = originRefusal(req.headers);
    if (refused) return new NextResponse(refused.message, { status: refused.status });
  }

  if ((req.method === "POST" && req.headers.has("next-action")) || pathname.startsWith("/api/")) {
    return NextResponse.next();
  }

  if (PUBLIC_PATHS.includes(pathname)) return page(req);

  const token = req.cookies.get(COOKIE_NAME)?.value;
  if (!token) return redirectToLogin(req);

  const secret = process.env.JWT_SECRET;
  if (!secret) {
    return new NextResponse("server misconfigured: JWT_SECRET missing", { status: 500 });
  }

  try {
    const { payload } = await jwtVerify(token, new TextEncoder().encode(secret));
    if (payload.typ !== "access") return redirectToLogin(req);
    if (payload.needsTotp && pathname !== "/totp") {
      return NextResponse.redirect(new URL("/totp", req.url));
    }
    return page(req);
  } catch {
    return redirectToLogin(req);
  }
}

function page(req: NextRequest): NextResponse {
  const nonce = newNonce();
  const csp = contentSecurityPolicy(nonce);
  const headers = new Headers(req.headers);
  headers.set("x-nonce", nonce);
  headers.set("Content-Security-Policy", csp);
  const res = NextResponse.next({ request: { headers } });
  res.headers.set("Content-Security-Policy", csp);
  return res;
}

function redirectToLogin(req: NextRequest) {
  const url = new URL("/login", req.url);
  url.searchParams.set("from", req.nextUrl.pathname);
  const res = NextResponse.redirect(url);
  res.cookies.delete(COOKIE_NAME);
  return res;
}

function isMutating(method: string): boolean {
  return method === "POST" || method === "PUT" || method === "PATCH" || method === "DELETE";
}

export const config = {
  matcher: [
    "/((?!_next/static|_next/image|favicon.ico|icon.svg|icon/|robots.txt|sitemap.xml|api/files/upload).*)",
  ],
};
