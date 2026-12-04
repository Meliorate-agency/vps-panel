import type { LookupAddress } from "node:dns";
import { lookup as osLookup } from "node:dns/promises";
import { isIP } from "node:net";

export type Lookup = (host: string, opts: { all: true }) => Promise<LookupAddress[]>;

export class DnsError extends Error {}

export const DNS_TIMEOUT_MESSAGE =
  "its name did not resolve in time (no DNS answer: are its domain's name servers down?)";
export const DNS_FAILED_MESSAGE = "its name does not resolve (DNS)";

export type HostResolver = {
  resolve(host: string, signal: AbortSignal): Promise<LookupAddress[]>;
  inFlight(): number;
};

export function createHostResolver(lookup: Lookup = osLookup): HostResolver {
  const pending = new Map<string, Promise<LookupAddress[]>>();

  return {
    resolve(host, signal) {
      const name = host.replace(/^\[|\]$/g, "").toLowerCase();
      const family = isIP(name);
      if (family) return Promise.resolve([{ address: name, family }]);
      if (signal.aborted) return Promise.reject(new DnsError(DNS_TIMEOUT_MESSAGE));
      let running = pending.get(name);
      if (!running) {
        const started = lookup(name, { all: true }).finally(() => {
          if (pending.get(name) === started) pending.delete(name);
        });
        started.catch(() => {});
        pending.set(name, started);
        running = started;
      }
      return untilAborted(running, signal);
    },
    inFlight: () => pending.size,
  };
}

function untilAborted(lookup: Promise<LookupAddress[]>, signal: AbortSignal): Promise<LookupAddress[]> {
  if (signal.aborted) return Promise.reject(new DnsError(DNS_TIMEOUT_MESSAGE));
  return new Promise((resolve, reject) => {
    const onAbort = () => reject(new DnsError(DNS_TIMEOUT_MESSAGE));
    signal.addEventListener("abort", onAbort, { once: true });
    lookup.then(
      (addresses) => {
        signal.removeEventListener("abort", onAbort);
        if (addresses.length > 0) resolve(addresses);
        else reject(new DnsError(DNS_FAILED_MESSAGE));
      },
      () => {
        signal.removeEventListener("abort", onAbort);
        reject(new DnsError(DNS_FAILED_MESSAGE));
      },
    );
  });
}

export function peerHosts(): HostResolver {
  const g = globalThis as { __vpsnetHosts?: HostResolver };
  return (g.__vpsnetHosts ??= createHostResolver());
}
