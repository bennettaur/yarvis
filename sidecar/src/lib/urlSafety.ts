import type { LookupAddress } from "node:dns";
import dns from "node:dns/promises";
import net from "node:net";

/**
 * Shared SSRF / outbound-URL guard, used by the URL ingest path and by
 * custom-provider `baseUrl` validation. Both flows send authenticated
 * outbound requests from the sidecar (which sits on the user's loopback
 * with the user's network access), so anything that gates the URL is
 * also gating credential exfiltration to attacker-controlled hosts.
 *
 * Two checks are exposed:
 *   - `validateOutboundUrl(url)`        static checks only (scheme, userinfo,
 *                                       literal-IP ranges). Cheap; safe to use
 *                                       at CRUD time when DNS may not be set
 *                                       up yet.
 *   - `assertResolvableOutbound(url)`   the static checks PLUS a DNS lookup
 *                                       that rejects any host whose A/AAAA
 *                                       resolves into private / loopback /
 *                                       link-local space. Must be used
 *                                       immediately before the actual fetch.
 */

export class UrlSafetyError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "UrlSafetyError";
  }
}

function isPrivateIPv4(addr: string): boolean {
  // Handles classful private ranges plus loopback, link-local, multicast, and
  // the IETF-reserved 0.0.0.0/8 catch-all.
  const parts = addr.split(".").map(Number);
  if (parts.length !== 4 || parts.some((n) => Number.isNaN(n) || n < 0 || n > 255)) {
    return true;
  }
  const [a, b] = parts as [number, number, number, number];
  if (a === 0) return true;
  if (a === 10) return true;
  if (a === 127) return true;
  if (a === 169 && b === 254) return true;
  if (a === 172 && b >= 16 && b <= 31) return true;
  if (a === 192 && b === 168) return true;
  if (a === 100 && b >= 64 && b <= 127) return true;
  // IETF protocol assignments 192.0.0.0/24 and benchmarking 198.18.0.0/15.
  if (a === 192 && b === 0 && parts[2] === 0) return true;
  if (a === 198 && (b === 18 || b === 19)) return true;
  if (a >= 224) return true;
  return false;
}

/**
 * Extracts the embedded IPv4 from an IPv4-mapped IPv6 address (::ffff:0:0/96),
 * returning it as a dotted quad — or null if `addr` is not IPv4-mapped. Two
 * spellings must be handled: the human dotted form `::ffff:1.2.3.4`, and the
 * hex form `::ffff:xxxx:xxxx` that Node's `URL` parser normalizes literals to
 * (e.g. `[::ffff:169.254.169.254]` → `::ffff:a9fe:a9fe`). Missing the hex form
 * would let a mapped literal skip every IPv4 range check.
 */
function mappedIPv4(addr: string): string | null {
  const lower = addr.toLowerCase();
  const dotted = lower.match(/^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$/);
  if (dotted) return dotted[1]!;
  const hex = lower.match(/^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/);
  if (hex) {
    const hi = Number.parseInt(hex[1]!, 16);
    const lo = Number.parseInt(hex[2]!, 16);
    return `${(hi >> 8) & 0xff}.${hi & 0xff}.${(lo >> 8) & 0xff}.${lo & 0xff}`;
  }
  return null;
}

/** An IPv6 address as its eight 16-bit groups, or null if it doesn't parse. */
function ipv6Groups(addr: string): number[] | null {
  let text = addr.toLowerCase();
  // A trailing dotted quad is the last two groups.
  const dotted = text.match(/^(.*:)(\d{1,3}(?:\.\d{1,3}){3})$/);
  if (dotted) {
    const octets = dotted[2]!.split(".").map(Number);
    if (octets.some((n) => n > 255)) return null;
    const [a, b, c, d] = octets as [number, number, number, number];
    text = `${dotted[1]}${((a << 8) | b).toString(16)}:${((c << 8) | d).toString(16)}`;
  }
  const halves = text.split("::");
  if (halves.length > 2) return null;
  const parse = (part: string) => (part === "" ? [] : part.split(":"));
  const head = parse(halves[0]!);
  const tail = halves.length === 2 ? parse(halves[1]!) : [];
  const missing = 8 - head.length - tail.length;
  if (halves.length === 2 ? missing < 1 : missing !== 0) return null;
  const groups = [...head, ...Array<string>(missing).fill("0"), ...tail];
  if (groups.some((g) => !/^[0-9a-f]{1,4}$/.test(g))) return null;
  return groups.map((g) => Number.parseInt(g, 16));
}

function dottedQuad(hi: number, lo: number): string {
  return `${(hi >> 8) & 0xff}.${hi & 0xff}.${(lo >> 8) & 0xff}.${lo & 0xff}`;
}

/**
 * The IPv4 address an IPv6 one carries and routes to, or null. Each of these
 * would otherwise skip every IPv4 range check: IPv4-mapped `::ffff:0:0/96`,
 * IPv4-compatible `::/96`, NAT64 `64:ff9b::/96` and 6to4 `2002::/16`.
 */
function embeddedIPv4(groups: number[]): string | null {
  const [g0, g1, g2, g3, g4, g5, g6, g7] = groups as [
    number,
    number,
    number,
    number,
    number,
    number,
    number,
    number,
  ];
  const zeroTo = (n: number) => groups.slice(0, n).every((g) => g === 0);
  if (zeroTo(5) && g5 === 0xffff) return dottedQuad(g6, g7);
  if (zeroTo(6)) return dottedQuad(g6, g7);
  if (g0 === 0x64 && g1 === 0xff9b && g2 === 0 && g3 === 0 && g4 === 0 && g5 === 0) {
    return dottedQuad(g6, g7);
  }
  if (g0 === 0x2002) return dottedQuad(g1, g2);
  return null;
}

function isPrivateIPv6(addr: string): boolean {
  const groups = ipv6Groups(addr);
  if (!groups) return true;
  // The unspecified address :: and loopback ::1.
  if (groups.slice(0, 7).every((g) => g === 0) && groups[7]! <= 1) return true;
  const embedded = embeddedIPv4(groups);
  if (embedded) return isPrivateIPv4(embedded);
  const first = groups[0]!;
  // Unique-local fc00::/7, link-local fe80::/10 and deprecated site-local fec0::/10.
  return (first & 0xfe00) === 0xfc00 || (first & 0xffc0) === 0xfe80 || (first & 0xffc0) === 0xfec0;
}

function isPrivateAddress(addr: string): boolean {
  const family = net.isIP(addr);
  if (family === 4) return isPrivateIPv4(addr);
  if (family === 6) return isPrivateIPv6(addr);
  return false;
}

/**
 * Loopback is the narrow subset of private space that lives on the caller's own
 * machine: 127.0.0.0/8 and IPv6 ::1 (including IPv4-mapped loopback). Callers
 * that opt into `allowLoopback` — user-configured local providers such as a
 * local Ollama server — carve this out while every other private range stays
 * blocked.
 */
function isLoopbackAddress(addr: string): boolean {
  const family = net.isIP(addr);
  if (family === 4) return addr.split(".")[0] === "127";
  if (family === 6) {
    const lower = addr.toLowerCase();
    if (lower === "::1") return true;
    const mapped = mappedIPv4(lower);
    if (mapped) return mapped.split(".")[0] === "127";
  }
  return false;
}

/** Names that always resolve to this machine. */
function isLoopbackHostname(host: string): boolean {
  return (
    host === "localhost" ||
    host === "ip6-localhost" ||
    host === "ip6-loopback" ||
    // `.localhost` is guaranteed to resolve to loopback (RFC 6761).
    host.endsWith(".localhost")
  );
}

/**
 * True when a URL's host is this machine, judged without DNS: a loopback
 * literal or a name that always resolves to one. Any other name counts as
 * remote, even one that happens to resolve to 127.0.0.1.
 */
export function isLoopbackUrl(input: string): boolean {
  let host: string;
  try {
    host = new URL(input).hostname.toLowerCase();
  } catch {
    return false;
  }
  const bareHost = host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;
  return isLoopbackAddress(bareHost) || isLoopbackHostname(host);
}

export interface OutboundUrlOptions {
  /**
   * Permit loopback destinations (127.0.0.0/8, ::1, localhost, *.localhost).
   * Set only for user-configured local providers (e.g. a local Ollama server),
   * which legitimately live on loopback. Other private/LAN ranges stay blocked.
   */
  allowLoopback?: boolean;
}

/**
 * Performs the cheap, synchronous half of the SSRF guard: scheme, userinfo,
 * literal-IP host checks, and a hostname denylist. DNS is *not* resolved —
 * call `assertResolvableOutbound` for that, immediately before the fetch.
 */
export function validateOutboundUrl(input: string, options: OutboundUrlOptions = {}): URL {
  let parsed: URL;
  try {
    parsed = new URL(input);
  } catch {
    throw new UrlSafetyError("invalid url");
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new UrlSafetyError("only http(s) urls are allowed");
  }
  if (parsed.username || parsed.password) {
    throw new UrlSafetyError("urls with embedded credentials are not allowed");
  }
  const host = parsed.hostname.toLowerCase();
  if (!host) throw new UrlSafetyError("url must have a host");

  // URL.hostname wraps IPv6 literals in `[…]`; strip the brackets before
  // running the IP-family check so the literal-private detection sees a
  // plain address.
  const bareHost = host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;

  const allowLoopback = options.allowLoopback === true;

  // Literal IPs: check directly, ignoring DNS. Loopback literals pass when the
  // caller opted in; every other private range is still refused.
  if (net.isIP(bareHost) && isPrivateAddress(bareHost)) {
    if (!(allowLoopback && isLoopbackAddress(bareHost))) {
      throw new UrlSafetyError("refusing to reach a private address");
    }
  }

  // Hostname denylist for the common non-IP forms that resolve to loopback.
  if (isLoopbackHostname(host) && !allowLoopback) {
    throw new UrlSafetyError("refusing to reach a private address");
  }
  // `.local` is mDNS / link-local discovery — another machine, not loopback —
  // so it stays blocked even when loopback is allowed.
  if (host.endsWith(".local")) {
    throw new UrlSafetyError("refusing to reach a private address");
  }

  return parsed;
}

/** Resolves a hostname to every address it has, the way `dns.lookup(host, { all: true })` does. */
export type Resolver = (hostname: string) => Promise<LookupAddress[]>;

const resolveAll: Resolver = (hostname) => dns.lookup(hostname, { all: true });

type LookupCallback = (
  err: NodeJS.ErrnoException | null,
  address: string | LookupAddress[],
  family?: number,
) => void;

/**
 * A `lookup` for `node:http(s)` that refuses a host when any of its addresses is
 * private, and otherwise hands back exactly the addresses it checked.
 *
 * This is what closes DNS rebinding. `assertResolvableOutbound` resolves the
 * host, and then `fetch` resolves it again on its own, so a host with a zero TTL
 * can answer the check with a public address and the connection with a private
 * one. Checking inside the lookup the connection itself uses leaves no second
 * resolution to race.
 */
export function createSafeLookup(options: OutboundUrlOptions & { resolve?: Resolver } = {}) {
  const resolve = options.resolve ?? resolveAll;
  const allowLoopback = options.allowLoopback === true;
  return (hostname: string, lookupOptions: { all?: boolean }, callback: LookupCallback): void => {
    resolve(hostname).then(
      (records) => {
        if (records.length === 0) {
          callback(new UrlSafetyError(`dns lookup returned no addresses for ${hostname}`), []);
          return;
        }
        for (const r of records) {
          if (isPrivateAddress(r.address) && !(allowLoopback && isLoopbackAddress(r.address))) {
            callback(new UrlSafetyError("refusing to reach a private address"), []);
            return;
          }
        }
        if (lookupOptions?.all) callback(null, records);
        else callback(null, records[0]!.address, records[0]!.family);
      },
      () => callback(new UrlSafetyError(`dns lookup failed for ${hostname}`), []),
    );
  };
}

/**
 * Full guard: static checks plus DNS resolution. Use immediately before the
 * actual outbound fetch so a DNS-rebinding host can't slip past a CRUD-time
 * check. Returns the parsed URL on success.
 */
export async function assertResolvableOutbound(
  input: string,
  options: OutboundUrlOptions = {},
): Promise<URL> {
  const parsed = validateOutboundUrl(input, options);
  const host = parsed.hostname;
  const bareHost = host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;
  const allowLoopback = options.allowLoopback === true;

  if (net.isIP(bareHost)) {
    // Already validated literally above.
    return parsed;
  }

  let records: LookupAddress[];
  try {
    records = await dns.lookup(bareHost, { all: true });
  } catch {
    throw new UrlSafetyError(`dns lookup failed for ${bareHost}`);
  }
  if (records.length === 0) {
    throw new UrlSafetyError(`dns lookup returned no addresses for ${bareHost}`);
  }
  for (const r of records) {
    if (isPrivateAddress(r.address) && !(allowLoopback && isLoopbackAddress(r.address))) {
      throw new UrlSafetyError("refusing to reach a private address");
    }
  }
  return parsed;
}
