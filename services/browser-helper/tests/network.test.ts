// SPDX-License-Identifier: AGPL-3.0-or-later
/**
 * The per-session host policy, as pure rules: no browser, no HTTP.
 *
 * The end-to-end wiring (the context route, the CDP hop guard, the WebSocket
 * route) is covered in `protocol.test.ts`; this file covers the decisions they
 * share, including the ones a fixture cannot reach — a CDN admission, its cap,
 * and what a blocked request is allowed to say in a log line.
 */

import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { createLogger, type Logger } from "../src/log.js";
import { HostGuard, isHostSuffix, parseNetworkPolicy, type NetworkPolicy } from "../src/network.js";

function capture(): { log: Logger; lines: string[] } {
  const lines: string[] = [];
  return {
    log: createLogger({ level: "debug", sink: (line) => lines.push(line) }),
    lines,
  };
}

const POLICY: NetworkPolicy = {
  documents: ["example.com"],
  resources: ["example.com", "assets.example.net"],
  autoAdmit: ["cloudfront.net"],
  autoAdmitMax: 2,
};

function makeGuard(policy: NetworkPolicy = POLICY): { guard: HostGuard; lines: string[] } {
  const { log, lines } = capture();
  return { guard: new HostGuard(policy, log), lines };
}

describe("host suffixes", () => {
  it("accepts lowercase labels, and addresses written as labels", () => {
    for (const suffix of ["example.com", "bank.example.co.uk", "127.0.0.1", "cdn-1.example.io"]) {
      assert.equal(isHostSuffix(suffix), true, suffix);
    }
  });

  it("refuses a suffix that would admit too much or could never match", () => {
    for (const suffix of [
      "",
      "com",
      "Example.com",
      "example.com.",
      ".example.com",
      "example..com",
      "https://example.com",
      "example.com:443",
      "*.example.com",
      "-example.com",
      "example.com/x",
      `${"a".repeat(64)}.com`,
    ]) {
      assert.equal(isHostSuffix(suffix), false, suffix);
    }
  });
});

describe("policy parsing", () => {
  it("keeps a session without a policy as it was", () => {
    assert.equal(parseNetworkPolicy(undefined), null);
    assert.equal(parseNetworkPolicy(null), null);
  });

  it("reads both lists and the admission cap", () => {
    assert.deepEqual(
      parseNetworkPolicy({
        documents: ["example.com"],
        resources: ["example.com", "cdn.example.net"],
        auto_admit: ["cloudfront.net"],
        auto_admit_max: 4,
      }),
      {
        documents: ["example.com"],
        resources: ["example.com", "cdn.example.net"],
        autoAdmit: ["cloudfront.net"],
        autoAdmitMax: 4,
      },
    );
    // The lists this policy omitted are empty, never "everything".
    assert.deepEqual(parseNetworkPolicy({ documents: ["example.com"] }), {
      documents: ["example.com"],
      resources: [],
      autoAdmit: [],
      autoAdmitMax: 3,
    });
  });

  it("refuses a shape it cannot enforce, without echoing the value", () => {
    const cases: unknown[] = [
      "example.com",
      ["example.com"],
      { documents: "example.com", resources: [] },
      { documents: ["Example.com"], resources: [] },
      { documents: ["example.com"], resources: [], auto_admit_max: -1 },
      { documents: ["example.com"], resources: [], auto_admit_max: 1.5 },
      { documents: ["example.com"], resources: [], auto_admit: ["com"] },
    ];
    for (const raw of cases) {
      let error: unknown;
      try {
        parseNetworkPolicy(raw);
      } catch (thrown) {
        error = thrown;
      }
      assert.ok(error instanceof Error, JSON.stringify(raw));
      assert.equal(error.name, "RequestError", JSON.stringify(raw));
      // The message never repeats the offending value: a host is untrusted
      // input, and the shape is what the caller has to fix.
      assert.doesNotMatch(error.message, /Example\.com/, JSON.stringify(raw));
    }
  });
});

describe("host decisions", () => {
  it("admits the declared document hosts and their subdomains only", () => {
    const { guard } = makeGuard();
    assert.equal(guard.allows("https://example.com/login", "document", "Document"), true);
    assert.equal(guard.allows("https://bank.example.com/login", "document", "Document"), true);
    assert.equal(guard.allows("https://evil.test/login", "document", "Document"), false);
    assert.equal(guard.allows("https://example.com.evil.test/login", "document", "Document"), false);
    assert.equal(guard.allows("https://evil-example.com/login", "document", "Document"), false);
  });

  it("holds a subresource to the resource list, never the document one", () => {
    const { guard } = makeGuard();
    assert.equal(guard.allows("https://assets.example.net/app.js", "resource", "Script"), true);
    assert.equal(guard.allows("https://other.test/app.js", "resource", "Script"), false);
    // A subframe document follows the asset rule: a bank keeps its anti-fraud
    // frames on a host of its own.
    assert.equal(
      guard.allows("https://assets.example.net/frame.html", "resource", "Document"),
      true,
    );
    // And a resource host cannot become the page itself.
    assert.equal(guard.allows("https://assets.example.net/page.html", "document", "Document"), false);
  });

  it("refuses a cleartext host off loopback on both paths", () => {
    const { guard } = makeGuard({ documents: ["example.com"], resources: ["example.com"], autoAdmit: [], autoAdmitMax: 0 });
    assert.equal(guard.allows("http://example.com/login", "document", "Document"), false);
    assert.equal(guard.allows("http://127.0.0.1/login", "document", "Document"), false);
    assert.equal(guard.allows("wss://example.com/socket", "resource", "WebSocket"), false);
  });

  it("lets the page synthesise its own data, blob and about URLs", () => {
    const { guard } = makeGuard();
    assert.equal(guard.allows("data:image/png;base64,AAAA", "resource", "Image"), true);
    assert.equal(guard.allows("blob:https://example.com/1234", "resource", "Script"), true);
    assert.equal(guard.allows("about:blank", "document", "Document"), true);
  });

  it("admits a first-sight CDN host once, and never the bare suffix", () => {
    const { guard, lines } = makeGuard();
    assert.equal(guard.allows("https://d1.cloudfront.net/app.js", "resource", "Script"), true);
    assert.deepEqual(guard.admitted, ["d1.cloudfront.net"]);
    // The same host again is not a second admission.
    assert.equal(guard.allows("https://d1.cloudfront.net/other.js", "resource", "Script"), true);
    assert.equal(guard.admitted.length, 1);
    // The bare suffix is not a distribution.
    assert.equal(guard.allows("https://cloudfront.net/app.js", "resource", "Script"), false);
    // Never as the page, never as a socket.
    assert.equal(guard.allows("https://d2.cloudfront.net/x", "document", "Document"), false);
    assert.equal(guard.allows("wss://d2.cloudfront.net/ws", "resource", "WebSocket"), false);
    assert.equal(guard.allows("http://d3.cloudfront.net/x", "resource", "Script"), false);
    assert.equal(
      guard.allows("https://user:pass@d4.cloudfront.net/x", "resource", "Script"),
      false,
      "a URL carrying credentials is never admitted",
    );
    assert.match(lines.join("\n"), /"msg":"host admitted"[^}]*"host":"d1.cloudfront.net"/);
  });

  it("holds the admission cap", () => {
    const { guard } = makeGuard();
    assert.equal(guard.allows("https://a.cloudfront.net/x", "resource", "Script"), true);
    assert.equal(guard.allows("https://b.cloudfront.net/x", "resource", "Script"), true);
    assert.equal(guard.allows("https://c.cloudfront.net/x", "resource", "Script"), false);
    assert.equal(guard.admitted.length, 2);
  });

  it("does not auto-admit when the cap is zero", () => {
    const { guard } = makeGuard({ ...POLICY, autoAdmitMax: 0 });
    assert.equal(guard.allows("https://a.cloudfront.net/x", "resource", "Script"), false);
    assert.deepEqual(guard.admitted, []);
  });

  it("logs a block by host and path, never the query string", () => {
    const { guard, lines } = makeGuard();
    const token = "tok-8f2a4b";
    assert.equal(
      guard.allows(`https://evil.test/app.js?token=${token}#frag`, "resource", "Script"),
      false,
    );
    const output = lines.join("\n");
    assert.match(output, /"msg":"request blocked"[^}]*"reason":"host"/);
    assert.equal(output.includes(token), false, "the query string must not be logged");
    assert.equal(output.includes("frag"), false, "the fragment must not be logged");
  });
});
