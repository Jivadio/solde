// SPDX-License-Identifier: AGPL-3.0-or-later
/**
 * The per-session network policy: which hosts a browser session may reach.
 *
 * A helper that knows no bank cannot know either where a bank's login lives, so
 * the connector that opens a session declares the hosts it expects instead. Two
 * lists, because the two questions are not the same:
 *
 * - `documents` bounds the pages that may become the session's main document. A
 *   redirect must not carry the filled identifier, or the cookie jar, off the
 *   bank's own hosts.
 * - `resources` bounds everything else a page loads: subresources, XHR and
 *   subframe documents. A bank keeps its anti-fraud payloads on distributions of
 *   its own, which is why a page and its assets may differ.
 *
 * `autoAdmit` covers what a pin cannot: a CDN whose hostnames rotate without
 * notice. A first-sight `https` host under one of those suffixes joins the
 * session's list, up to `autoAdmitMax`, and every admission is logged. A
 * top-level document and a WebSocket are never auto-admitted: one would take the
 * session elsewhere, the other is an egress channel this service does not need
 * to open.
 *
 * The rules are enforced twice, because neither layer sees everything: the
 * context route stops the requests Playwright reports, and a page-scoped CDP
 * guard stops every hop of a redirect, which the route handler never sees (see
 * [`SessionManager`](./sessions.ts)). The same `HostGuard` answers both, so an
 * admitted host is admitted once for the whole session.
 */

import { RequestError, transportAllowed } from "./actions.js";
import { redactUrl, type Logger } from "./log.js";

/**
 * Host suffixes a session may reach, and how many first-sight hosts its CDN
 * suffixes may add.
 */
export interface NetworkPolicy {
  /** Suffixes of hosts that may become the main document. */
  readonly documents: readonly string[];
  /** Suffixes of hosts any other request may reach. */
  readonly resources: readonly string[];
  /** Suffixes whose `https` subdomains join `resources` on first sight. */
  readonly autoAdmit: readonly string[];
  /** Cap on the hosts a session may auto-admit; `0` disables it. */
  readonly autoAdmitMax: number;
}

/** Used when a caller declares `auto_admit` but no cap. */
export const DEFAULT_AUTO_ADMIT_MAX = 3;
/** Upper bound of a cap a caller may declare. */
export const MAX_AUTO_ADMIT_MAX = 16;

/** One DNS label: letters, digits and inner hyphens, 1 to 63 characters. */
const LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

/**
 * Whether `value` is a host suffix a policy may carry: lowercase labels, at
 * least two of them, no wildcard, no scheme, no port, no trailing dot.
 *
 * Two labels is the floor on purpose: admitting `com` would admit the internet,
 * and a single-label host has no subdomain to distinguish. Loopback and other
 * addresses are written as labels too (`127.0.0.1`), so a test fixture is
 * declarable.
 */
export function isHostSuffix(value: string): boolean {
  if (value.length === 0 || value.length > 253) return false;
  const labels = value.split(".");
  if (labels.length < 2) return false;
  return labels.every((label) => LABEL.test(label));
}

function readSuffixes(raw: unknown, field: string): readonly string[] {
  if (raw === undefined) return [];
  if (!Array.isArray(raw)) throw new RequestError(`${field} must be an array of host suffixes`);
  return raw.map((entry: unknown, index: number) => {
    if (typeof entry !== "string" || !isHostSuffix(entry)) {
      throw new RequestError(
        `${field}[${index}] must be a lowercase host suffix of two or more labels, such as example.com`,
      );
    }
    return entry;
  });
}

/**
 * Validates the `network` member of `POST /v1/sessions`.
 *
 * Absent or `null` means no policy: the transport rule alone applies, as it did
 * before sessions could declare one. Anything else must name its two lists.
 * Throws [`RequestError`], whose message never carries a value from the body.
 */
export function parseNetworkPolicy(raw: unknown): NetworkPolicy | null {
  if (raw === undefined || raw === null) return null;
  if (typeof raw !== "object" || Array.isArray(raw)) {
    throw new RequestError("network must be an object or null");
  }
  const body = raw as Record<string, unknown>;
  const rawMax = body["auto_admit_max"] ?? DEFAULT_AUTO_ADMIT_MAX;
  if (
    typeof rawMax !== "number" ||
    !Number.isInteger(rawMax) ||
    rawMax < 0 ||
    rawMax > MAX_AUTO_ADMIT_MAX
  ) {
    throw new RequestError(
      `network.auto_admit_max must be an integer between 0 and ${MAX_AUTO_ADMIT_MAX}`,
    );
  }
  return {
    documents: readSuffixes(body["documents"], "network.documents"),
    resources: readSuffixes(body["resources"], "network.resources"),
    autoAdmit: readSuffixes(body["auto_admit"], "network.auto_admit"),
    autoAdmitMax: rawMax,
  };
}

/** What a request may become: the session's page, or something it loads. */
export type RequestKind = "document" | "resource";

function normaliseHost(hostname: string): string {
  const lowered = hostname.toLowerCase();
  return lowered.endsWith(".") ? lowered.slice(0, -1) : lowered;
}

function matches(host: string, suffixes: readonly string[]): boolean {
  return suffixes.some((suffix) => host === suffix || host.endsWith(`.${suffix}`));
}

/** The schemes a page synthesises itself: no host, so nothing to admit. */
function isInPageScheme(protocol: string): boolean {
  return protocol === "data:" || protocol === "blob:" || protocol === "about:";
}

/**
 * The decision for every request of one session, with the hosts it admitted.
 *
 * One instance per session: an admission dies with the session that made it.
 */
export class HostGuard {
  readonly #policy: NetworkPolicy;
  readonly #log: Logger;
  /** Hosts admitted on first sight, as normalised hostnames. */
  readonly #admitted = new Set<string>();

  constructor(policy: NetworkPolicy, log: Logger) {
    this.#policy = policy;
    this.#log = log;
  }

  /** Hosts this session admitted so far (for tests and logs). */
  get admitted(): readonly string[] {
    return [...this.#admitted];
  }

  /**
   * Whether a request to `url` may proceed.
   *
   * `resourceType` is the CDP or Playwright name (`script`, `xhr`, `Document`,
   * `websocket`...): a WebSocket is always refused, and no other name changes
   * the answer, so an unknown one is safe.
   */
  allows(url: string, kind: RequestKind, resourceType: string): boolean {
    let parsed: URL;
    try {
      parsed = new URL(url);
    } catch {
      return this.#block(url, kind, resourceType, "malformed");
    }
    if (isInPageScheme(parsed.protocol)) return true;
    if (!transportAllowed(parsed.href)) return this.#block(url, kind, resourceType, "transport");
    // A login needs no socket, and a socket is an egress channel of its own:
    // a session that declared a policy opens none, on any host.
    if (resourceType.toLowerCase() === "websocket") {
      return this.#block(url, kind, resourceType, "websocket");
    }

    const host = normaliseHost(parsed.hostname);
    const listed = kind === "document" ? this.#policy.documents : this.#policy.resources;
    if (matches(host, listed)) return true;
    if (kind === "document") return this.#block(url, kind, resourceType, "host");
    if (this.#admitted.has(host)) return true;
    if (this.#admit(host, parsed)) return true;
    return this.#block(url, kind, resourceType, "host");
  }

  /**
   * Adds a first-sight `https` host under an `autoAdmit` suffix.
   *
   * The suffix itself is not enough: a distribution is reached by a hostname of
   * its own (`d111111abcdef8.cloudfront.net`), and admitting the bare suffix
   * would admit a page sized for a different customer of the same CDN. No
   * credentials in the URL, and the cap holds.
   */
  #admit(host: string, parsed: URL): boolean {
    if (this.#policy.autoAdmitMax <= 0 || this.#admitted.size >= this.#policy.autoAdmitMax) {
      return false;
    }
    if (parsed.protocol !== "https:") return false;
    if (parsed.username !== "" || parsed.password !== "") return false;
    const under = this.#policy.autoAdmit.some(
      (suffix) => host.length > suffix.length && host.endsWith(`.${suffix}`),
    );
    if (!under) return false;
    this.#admitted.add(host);
    this.#log.info("host admitted", {
      host,
      url: redactUrl(parsed.href),
    });
    return true;
  }

  #block(url: string, kind: RequestKind, resourceType: string, reason: string): false {
    // Never the query string or the fragment: that is where a token lives.
    this.#log.warn("request blocked", {
      reason,
      kind,
      resource: resourceType,
      url: redactUrl(url),
    });
    return false;
  }
}
