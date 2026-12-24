import "server-only";
import dns from "node:dns/promises";
import os from "node:os";
import { config } from "./config";

export type ServerAddress = {
  domain: string | null;
  ip: string | null;
};

let cache: { addr: ServerAddress; expires: number } | null = null;
const TTL_MS = 5 * 60 * 1000;

export async function getServerAddress(): Promise<ServerAddress> {
  const now = Date.now();
  if (cache && cache.expires > now) return cache.addr;

  const addr = await resolveServerAddress();
  cache = { addr, expires: now + TTL_MS };
  return addr;
}

async function resolveServerAddress(): Promise<ServerAddress> {
  let host: string;
  try {
    host = config.panelHost;
  } catch {
    return { domain: null, ip: null };
  }

  if (!host) return { domain: null, ip: null };

  if (!looksLikeIp(host)) {
    let named: string[] = [];
    try {
      named = (await dns.resolve4(host)).filter(isPublicIpv4);
    } catch {
    }
    let ip = pickServerIpv4(named, interfaceIpv4s());
    if (!ip) ip = await fetchPublicIp();
    return { domain: host, ip };
  }

  const domain = await reverseLookup(host);
  if (host.includes(":") || isPublicIpv4(host)) return { domain, ip: host };
  return { domain, ip: pickServerIpv4([], interfaceIpv4s()) ?? (await fetchPublicIp()) };
}

function interfaceIpv4s(): string[] {
  return Object.values(os.networkInterfaces())
    .flat()
    .filter((a) => a && a.family === "IPv4" && !a.internal)
    .map((a) => a!.address);
}

export function pickServerIpv4(named: string[], local: string[]): string | null {
  return named.find((a) => local.includes(a)) ?? local.find(isPublicIpv4) ?? named[0] ?? null;
}

function looksLikeIp(s: string): boolean {
  return /^\d{1,3}(\.\d{1,3}){3}$/.test(s) || s.includes(":");
}

function isPublicIpv4(ip: string): boolean {
  return !/^(0|10|127)\.|^169\.254\.|^192\.168\.|^172\.(1[6-9]|2\d|3[01])\.|^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(
    ip,
  );
}

async function fetchPublicIp(): Promise<string | null> {
  try {
    const res = await fetch("https://api.ipify.org", {
      signal: AbortSignal.timeout(2000),
      cache: "no-store",
    });
    if (!res.ok) return null;
    const txt = (await res.text()).trim();
    return looksLikeIp(txt) ? txt : null;
  } catch {
    return null;
  }
}

async function reverseLookup(ip: string): Promise<string | null> {
  try {
    const names = await dns.reverse(ip);
    const pick = names.find((n) => n.includes(".") && !/^\d/.test(n));
    return pick ?? null;
  } catch {
    return null;
  }
}
