// S2 spike, remote-browser page. Throwaway: a headless Chromium on this machine logs in to
// Banque Populaire; the page relays screenshots out and the user's clicks and keys in.
// The identifier and keypad digits are typed by the user in the page: this process never
// reads, logs or stores them (events go straight to the browser, nothing is logged, frames
// live in memory only). After login it hands the session to the Rust probe on its stdin.
// LAN only, plain HTTP, one-time token: see README.md. Never expose it.
import http from "node:http";
import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright";

const here = path.dirname(fileURLToPath(import.meta.url));
const PUBLIC = path.join(here, "public");
const SUFFIX = ".banquepopulaire.fr";
const LOGIN_URL = "https://www.icgauth.banquepopulaire.fr/se-connecter/sso?service=cyber";
const VIEWPORT = { width: 1000, height: 760 };
const IDLE_MS = 30 * 60 * 1000;
const LOGIN_MS = 15 * 60 * 1000;
const GRACE_MS = 10 * 60 * 1000;
const REGIONS = {
  ALSACE_LORRAINE_CHAMPAGNE: "ALSACE LORRAINE CHAMPAGNE",
  AQUITAINE_CENTRE_ATLANTIQUE: "AQUITAINE CENTRE ATLANTIQUE",
  AUVERGNE_RHONE_ALPES: "AUVERGNE RHONE ALPES",
  BOURGOGNE_FRANCHE_COMTE: "BOURGOGNE FRANCHE-COMTÉ",
  BRED: "BRED",
  GRAND_OUEST: "GRAND OUEST",
  MEDITERRANEE: "MEDITERRANEE",
  NORD: "NORD",
  OCCITANE: "OCCITANE",
  RIVES_DE_PARIS: "RIVES DE PARIS",
  SUD: "SUD",
  VAL_DE_FRANCE: "VAL DE FRANCE",
};
const PRESETS = { short: "5,30", full: "5,30,120,480,1440" };

/** Hosts the remote browser may reach: https, no port, a subdomain of banquepopulaire.fr. */
export function hostAllowed(url, testOrigin) {
  try {
    const u = new URL(url);
    if (testOrigin && u.origin === testOrigin) return true;
    return (
      u.protocol === "https:" && u.port === "" && !u.username && !u.password &&
      u.hostname.length > SUFFIX.length && u.hostname.endsWith(SUFFIX) && !u.hostname.startsWith(".")
    );
  } catch {
    return false;
  }
}

/** Refuses wildcard binds: the page must only be reachable on one LAN address. */
export function checkBindHost(host) {
  if (!host || host === "0.0.0.0" || host === "::" || host === "::0" || host === "") {
    throw new Error("refusing to listen on a wildcard address; pass the LAN IP with --host");
  }
}

export function parseProbes(text) {
  const list = String(text).split(",").map((s) => s.trim()).filter(Boolean);
  if (list.length === 0 || list.length > 8) return null;
  const nums = list.map((s) => (/^\d{1,5}$/.test(s) ? Number(s) : NaN));
  if (nums.some((n) => !(n >= 1 && n <= 4320))) return null;
  return nums.sort((a, b) => a - b).join(",");
}

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}

function lanAddress() {
  for (const list of Object.values(os.networkInterfaces())) {
    for (const a of list ?? []) {
      if (a.family === "IPv4" && !a.internal && a.address.startsWith("192.168.")) return a.address;
    }
  }
  return undefined;
}

export function createApp(opts) {
  const sessionCookie = crypto.randomBytes(24).toString("hex");
  let token = opts.token; // single use
  let claimed = false;
  let browser = null;
  let page = null;
  let frame = null;
  let frameAt = 0;
  let ready = false;
  let phase = "idle"; // idle | login | probing | done | error
  let errorCode = null;
  let probeChild = null;
  let startedProbeMs = 0;
  let lastInput = Date.now();
  let probeMinutes = "";
  let stopping = false;
  let onStop = () => {};
  const authorizeUrls = [];

  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const touch = () => { lastInput = Date.now(); };

  async function closeBrowser() {
    const b = browser;
    browser = null;
    page = null;
    frame = null;
    if (b) await b.close().catch(() => {});
  }

  async function startLogin(regionCode, probes) {
    await closeBrowser();
    authorizeUrls.length = 0;
    ready = false;
    errorCode = null;
    phase = "login";
    probeMinutes = probes;
    touch();
    try {
      const launch = { headless: true };
      if (opts.proxy) launch.proxy = { server: opts.proxy };
      browser = await chromium.launch(launch);
      const context = await browser.newContext({ locale: "fr-FR", viewport: VIEWPORT, serviceWorkers: "block" });
      page = await context.newPage();
      await page.route("**/*", (route) =>
        hostAllowed(route.request().url(), opts.testOrigin) ? route.continue() : route.abort());
      page.on("request", (req) => {
        try {
          const u = new URL(req.url());
          if (u.pathname === "/api/oauth/v2/authorize" && hostAllowed(req.url(), opts.testOrigin) &&
              new URL(page.url()).pathname.startsWith("/espace-client")) authorizeUrls.push(req.url());
        } catch { /* ignore */ }
      });
      await page.goto(opts.loginUrl, { waitUntil: "domcontentloaded", timeout: 30000 });
      await page.locator("#no_consent_btn").click({ timeout: 4000 }).catch(() => {});
      await page.locator('neo-select-simple button[role="combobox"]').click({ timeout: 15000 });
      await page.locator('neo-select-simple-option[role="option"]', { hasText: REGIONS[regionCode] })
        .first().click({ timeout: 10000 });
      ready = true;
      watchLogin(page, regionCode).catch(() => {});
    } catch (e) {
      await fail(e && e.name === "TimeoutError" ? "TIMEOUT" : "LOGIN_FAILED");
    }
  }

  async function fail(code) {
    errorCode = code;
    phase = "error";
    await closeBrowser();
  }

  async function watchLogin(p, regionCode) {
    const t0 = Date.now();
    while (page === p && phase === "login") {
      if (Date.now() - t0 > LOGIN_MS) return fail("LOGIN_TIMEOUT");
      if (new URL(p.url()).pathname.startsWith("/espace-client")) break;
      await sleep(500);
    }
    if (page !== p || phase !== "login") return;
    try {
      await p.reload({ waitUntil: "domcontentloaded" });
      for (let i = 0; i < 40 && authorizeUrls.length === 0; i++) await sleep(250);
      if (authorizeUrls.length === 0) return fail("NO_AUTHORIZE_CAPTURED");
      const params = {};
      for (const [k, v] of new URL(authorizeUrls[0]).searchParams) {
        if (!["code_challenge", "code_challenge_method", "nonce"].includes(k) && !(k in params)) params[k] = v;
      }
      const cookies = (await p.context().cookies())
        .filter((c) => hostAllowed("https://" + c.domain.replace(/^\./, "") + "/", opts.testOrigin) ||
          (opts.testOrigin && new URL(opts.testOrigin).hostname === c.domain.replace(/^\./, "")))
        .map((c) => ({ name: c.name, value: c.value, domain: c.domain }));
      await closeBrowser();
      launchProbe(regionCode, { cookies, authorize_params: params });
    } catch {
      await fail("LOGIN_FAILED");
    }
  }

  function launchProbe(regionCode, state) {
    try { fs.rmSync(opts.report, { force: true }); } catch { /* ignore */ }
    const args = ["--state-stdin", "--region", regionCode, "--probe-minutes", probeMinutes, "--out", opts.report];
    const child = spawn(opts.probeBin, args, { stdio: ["pipe", "ignore", "ignore"] });
    probeChild = child;
    phase = "probing";
    startedProbeMs = Date.now();
    child.on("error", () => { errorCode = "PROBE_SPAWN"; phase = "error"; });
    child.on("exit", (code) => {
      probeChild = null;
      if (phase === "probing") phase = code === 0 ? "done" : "error";
      if (phase === "error" && !errorCode) errorCode = "PROBE_FAILED";
      setTimeout(() => stop("finished"), GRACE_MS).unref();
    });
    child.stdin.on("error", () => {});
    child.stdin.end(JSON.stringify(state) + "\n");
  }

  async function stop() {
    if (stopping) return;
    stopping = true;
    if (probeChild) probeChild.kill("SIGTERM");
    await closeBrowser();
    onStop();
  }

  function readReport() {
    try { return JSON.parse(fs.readFileSync(opts.report, "utf8")); } catch { return null; }
  }

  function authorized(req) {
    const cookie = /(?:^|; )s2=([0-9a-f]+)/.exec(req.headers.cookie ?? "")?.[1];
    if (!cookie) return false;
    const a = Buffer.from(cookie);
    const b = Buffer.from(sessionCookie);
    return a.length === b.length && crypto.timingSafeEqual(a, b);
  }

  const securityHeaders = {
    "cache-control": "no-store",
    "x-content-type-options": "nosniff",
    "referrer-policy": "no-referrer",
    "content-security-policy": "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
  };

  const send = (res, status, body, type = "text/plain; charset=utf-8", extra = {}) => {
    res.writeHead(status, { ...securityHeaders, "content-type": type, ...extra });
    res.end(body);
  };

  const readBody = (req) => new Promise((resolve, reject) => {
    const chunks = [];
    let n = 0;
    req.on("data", (c) => { n += c.length; if (n > 8192) { reject(new Error("big")); req.destroy(); } else chunks.push(c); });
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });

  async function handle(req, res) {
    // No access log, no body logging: events carry the identifier and keypad clicks.
    const host = req.headers.host ?? "";
    if (!opts.allowedHosts.includes(host)) return send(res, 400, "bad host");
    const url = new URL(req.url, "http://x");
    if (req.method === "POST" && req.headers.origin && req.headers.origin !== `http://${host}`) {
      return send(res, 403, "bad origin");
    }
    if (url.pathname === "/" && url.searchParams.has("t")) {
      const given = Buffer.from(url.searchParams.get("t"));
      const want = Buffer.from(token ?? "");
      if (!claimed && token && given.length === want.length && crypto.timingSafeEqual(given, want)) {
        claimed = true;
        token = null;
        return send(res, 302, "", "text/plain", {
          location: "/", "set-cookie": `s2=${sessionCookie}; HttpOnly; SameSite=Strict; Path=/`,
        });
      }
      return send(res, 403, "link already used or invalid");
    }
    if (!authorized(req)) return send(res, 403, "forbidden");

    if (req.method === "GET") {
      if (url.pathname === "/") return send(res, 200, fs.readFileSync(path.join(PUBLIC, "index.html")), "text/html; charset=utf-8");
      if (url.pathname === "/app.js") return send(res, 200, fs.readFileSync(path.join(PUBLIC, "app.js")), "text/javascript; charset=utf-8");
      if (url.pathname === "/style.css") return send(res, 200, fs.readFileSync(path.join(PUBLIC, "style.css")), "text/css; charset=utf-8");
      if (url.pathname === "/api/status") {
        return send(res, 200, JSON.stringify({
          phase, errorCode, probes: probeMinutes, viewport: VIEWPORT,
          probeElapsedS: startedProbeMs ? Math.floor((Date.now() - startedProbeMs) / 1000) : 0,
          idleLeftS: Math.max(0, Math.floor((IDLE_MS - (Date.now() - lastInput)) / 1000)),
          report: readReport(),
        }), "application/json");
      }
      if (url.pathname === "/api/frame") {
        if (!page || !ready || phase !== "login") return send(res, 204, "");
        if (!frame || Date.now() - frameAt > 150) {
          try { frame = await page.screenshot({ type: "jpeg", quality: 60 }); frameAt = Date.now(); }
          catch { return send(res, 204, ""); }
        }
        return send(res, 200, frame, "image/jpeg");
      }
      return send(res, 404, "not found");
    }

    if (req.method === "POST") {
      let body;
      try { body = JSON.parse((await readBody(req)) || "{}"); } catch { return send(res, 400, "bad body"); }
      if (url.pathname === "/api/start") {
        if (phase === "login" || phase === "probing") return send(res, 409, "already running");
        const probes = parseProbes(PRESETS[body.preset] ?? body.probes ?? "");
        if (!REGIONS[body.region] || !probes) return send(res, 400, "bad region or probes");
        startLogin(body.region, probes);
        return send(res, 202, "{}", "application/json");
      }
      if (url.pathname === "/api/stop") {
        send(res, 200, "{}", "application/json");
        stop();
        return;
      }
      if (url.pathname === "/api/input") {
        if (!page || !ready || phase !== "login") return send(res, 409, "no browser");
        touch();
        frameAt = 0;
        try {
          if (body.type === "click") {
            await page.mouse.click(clampNum(body.x, VIEWPORT.width), clampNum(body.y, VIEWPORT.height));
          } else if (body.type === "text" && typeof body.text === "string") {
            await page.keyboard.type(body.text.slice(0, 64));
          } else if (body.type === "key" && typeof body.key === "string" && /^[A-Za-z0-9+]{1,24}$/.test(body.key)) {
            await page.keyboard.press(body.key);
          } else if (body.type === "scroll") {
            await page.mouse.wheel(0, clampNum(body.dy, 2000, -2000));
          } else {
            return send(res, 400, "bad input");
          }
        } catch { return send(res, 500, "input failed"); }
        return send(res, 200, "{}", "application/json");
      }
    }
    return send(res, 404, "not found");
  }

  function clampNum(v, max, min = 0) {
    const n = Number(v);
    return Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : 0;
  }

  const server = http.createServer((req, res) => {
    handle(req, res).catch(() => { try { send(res, 500, "error"); } catch { /* ignore */ } });
  });

  const timer = setInterval(() => {
    if (phase !== "probing" && phase !== "done" && Date.now() - lastInput > IDLE_MS) stop("idle");
  }, 5000);
  timer.unref();

  return {
    server,
    listen: () => new Promise((resolve) => {
      server.listen(opts.port, opts.host, () => {
        const port = server.address().port;
        opts.allowedHosts.push(`${opts.host}:${port}`);
        resolve(port);
      });
    }),
    onStop: (fn) => { onStop = () => { clearInterval(timer); server.close(); server.closeAllConnections?.(); fn(); }; },
    stop,
    state: () => ({ phase, errorCode }),
  };
}

async function main() {
  const host = arg("--host", lanAddress());
  checkBindHost(host);
  const token = process.env.S2_WEB_TOKEN;
  delete process.env.S2_WEB_TOKEN;
  if (!token || token.length < 32) throw new Error("S2_WEB_TOKEN (>= 32 chars) is required");
  const proxy = process.env.HTTPS_PROXY || process.env.https_proxy;
  const app = createApp({
    host, port: Number(arg("--port", "0")), token, proxy,
    loginUrl: arg("--login-url", LOGIN_URL),
    testOrigin: arg("--allow-test-origin", undefined),
    probeBin: arg("--probe-bin", "s2-banque-populaire"),
    report: arg("--report", path.join(os.homedir(), ".hermes/cache/scratch/s2-report.json")),
    allowedHosts: [],
  });
  app.onStop(() => { console.log("stopped"); process.exit(0); });
  const port = await app.listen();
  console.log(`listening on ${host}:${port} (plain HTTP, LAN only, one-time link)`);
  for (const sig of ["SIGINT", "SIGTERM"]) process.on(sig, () => app.stop());
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((e) => { console.error(String(e.message ?? e)); process.exit(1); });
}
