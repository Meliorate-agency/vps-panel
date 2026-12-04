import "server-only";
import { isIP } from "node:net";
import { serverGeoEnabled } from "../privacy";
import { peerHosts } from "./dns";

export type ServerLocation = {
  label: string;
  detail: string;
};

type Entry = { at: number; loc: ServerLocation | null };

const FOUND_TTL_MS = 24 * 3600_000;
const FAILED_TTL_MS = 10 * 60_000;
const TIMEOUT_MS = 5_000;

const g = globalThis as { __networksGeo?: { cache: Map<string, Entry>; pending: Set<string> } };
const state = (g.__networksGeo ??= { cache: new Map(), pending: new Set() });

const countryNames = new Intl.DisplayNames(["en"], { type: "region" });

export function serverLocations(urls: string[]): Map<string, ServerLocation | null> {
  const now = Date.now();
  const out = new Map<string, ServerLocation | null>();
  if (!serverGeoEnabled()) return out;
  for (const url of urls) {
    const host = hostOf(url);
    if (!host) continue;
    const e = state.cache.get(host);
    out.set(url, e?.loc ?? null);
    const fresh = e && now - e.at < (e.loc ? FOUND_TTL_MS : FAILED_TTL_MS);
    if (fresh || state.pending.has(host)) continue;
    state.pending.add(host);
    void locate(host)
      .catch(() => null)
      .then((loc) => {
        state.cache.set(host, { at: Date.now(), loc: loc ?? e?.loc ?? null });
      })
      .finally(() => state.pending.delete(host));
  }
  return out;
}

function hostOf(url: string): string | null {
  try {
    return new URL(url).hostname.replace(/^\[|\]$/g, "").toLowerCase() || null;
  } catch {
    return null;
  }
}

async function locate(host: string): Promise<ServerLocation | null> {
  const ip = isIP(host) ? host : await resolve(host);
  if (!ip || isPrivate(ip)) return null;
  return (await fromIpinfo(ip)) ?? (await fromGeojs(ip));
}

async function resolve(host: string): Promise<string | null> {
  try {
    const addresses = await peerHosts().resolve(host, AbortSignal.timeout(TIMEOUT_MS));
    return (addresses.find((a) => a.family === 4) ?? addresses[0]).address;
  } catch {
    return null;
  }
}

function isPrivate(ip: string): boolean {
  if (isIP(ip) === 4) {
    const [a, b] = ip.split(".").map(Number);
    return (
      a === 10 ||
      a === 127 ||
      a === 0 ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      (a === 100 && b >= 64 && b <= 127)
    );
  }
  const v6 = ip.toLowerCase();
  return v6 === "::1" || v6.startsWith("fc") || v6.startsWith("fd") || v6.startsWith("fe80:");
}

async function getJson(url: string): Promise<Record<string, unknown> | null> {
  if (!serverGeoEnabled()) return null;
  const res = await fetch(url, {
    headers: { Accept: "application/json" },
    signal: AbortSignal.timeout(TIMEOUT_MS),
    cache: "no-store",
  });
  if (!res.ok) return null;
  return (await res.json()) as Record<string, unknown>;
}

function str(v: unknown): string {
  return typeof v === "string" ? v.trim() : "";
}

function build(ip: string, city: string, region: string, country: string, org: string): ServerLocation | null {
  const label = [city, country].filter(Boolean).join(", ");
  if (!label) return null;
  const place = [city, region !== city ? region : "", country].filter(Boolean).join(", ");
  return { label, detail: [place, org, ip].filter(Boolean).join(" · ") };
}

function countryName(code: string): string {
  try {
    return code ? (countryNames.of(code.toUpperCase()) ?? code) : "";
  } catch {
    return code;
  }
}

async function fromIpinfo(ip: string): Promise<ServerLocation | null> {
  const j = await getJson(`https://ipinfo.io/${encodeURIComponent(ip)}/json`).catch(() => null);
  if (!j || j.bogon) return null;
  return build(ip, str(j.city), str(j.region), countryName(str(j.country)), str(j.org));
}

async function fromGeojs(ip: string): Promise<ServerLocation | null> {
  const j = await getJson(`https://get.geojs.io/v1/ip/geo/${encodeURIComponent(ip)}.json`).catch(() => null);
  if (!j) return null;
  const country = countryName(str(j.country_code)) || str(j.country);
  return build(ip, str(j.city), str(j.region), country, str(j.organization_name));
}
