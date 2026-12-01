// Tests against a fake bank page on loopback: no real network, no real data.
import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createApp, hostAllowed, checkBindHost, parseProbes } from "../server.mjs";

const LOGIN = `<!doctype html><body style="margin:0">
<neo-select-simple style="position:absolute;left:50px;top:30px"><button role="combobox" style="width:200px;height:40px">Banque</button></neo-select-simple>
<neo-select-simple-option role="option" style="position:absolute;left:600px;top:600px">RIVES DE PARIS</neo-select-simple-option>
<input type="text" id="neo-input-7" style="position:absolute;left:50px;top:100px;width:300px;height:40px">
<script>
let n = 0;
document.getElementById("neo-input-7").addEventListener("keydown", (e) => {
  if (e.key !== "Enter") return;
  for (let i = 0; i < 10; i++) {
    const b = document.createElement("div");
    b.className = "keyboard-button";
    b.style.cssText = "position:absolute;top:200px;width:50px;height:50px;background:#ccc;left:" + (50 + 60 * i) + "px";
    b.onclick = () => { if (++n === 6) { document.cookie = "sid=fake-sid; path=/"; location.href = "/espace-client/"; } };
    document.body.append(b);
  }
});
</script></body>`;
const SPACE = `<!doctype html><body>space<script>
fetch("/api/oauth/v2/authorize?client_id=fake&scope=s&code_challenge=c&code_challenge_method=S256&nonce=n");
</script></body>`;

function fakeBank() {
  const server = http.createServer((req, res) => {
    if (req.url.startsWith("/se-connecter")) res.writeHead(200, { "content-type": "text/html" }).end(LOGIN);
    else if (req.url.startsWith("/espace-client")) res.writeHead(200, { "content-type": "text/html" }).end(SPACE);
    else res.writeHead(200).end("{}");
  });
  return new Promise((r) => server.listen(0, "127.0.0.1", () => r(server)));
}

function client(port) {
  let cookie = "";
  const call = (method, p, body, headers = {}) => new Promise((resolve, reject) => {
    const req = http.request({ host: "127.0.0.1", port, method, path: p, headers: { cookie, ...headers } }, (res) => {
      const chunks = [];
      res.on("data", (c) => chunks.push(c));
      res.on("end", () => {
        const set = res.headers["set-cookie"]?.[0]?.split(";")[0];
        if (set) cookie = set;
        resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) });
      });
    });
    req.on("error", reject);
    req.end(body ? JSON.stringify(body) : undefined);
  });
  return { call, json: async (m, p, b) => { const r = await call(m, p, b); return { ...r, data: r.body.length ? JSON.parse(r.body.toString()) : null }; } };
}

const until = async (fn, ms = 20000) => {
  const t = Date.now();
  while (Date.now() - t < ms) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 150)); }
  throw new Error("timeout");
};

test("pure helpers", () => {
  assert.ok(hostAllowed("https://www.icgauth.banquepopulaire.fr/x"));
  assert.ok(!hostAllowed("https://banquepopulaire.fr/"));
  assert.ok(!hostAllowed("https://evilbanquepopulaire.fr/"));
  assert.ok(!hostAllowed("https://www.banquepopulaire.fr.evil.example/"));
  assert.ok(!hostAllowed("http://www.banquepopulaire.fr/"));
  assert.ok(!hostAllowed("https://www.banquepopulaire.fr:8443/"));
  assert.ok(!hostAllowed("https://u@www.banquepopulaire.fr/"));
  assert.ok(!hostAllowed("https://www.bpce.fr/"));
  assert.throws(() => checkBindHost("0.0.0.0"));
  assert.throws(() => checkBindHost("::"));
  assert.throws(() => checkBindHost(""));
  assert.equal(parseProbes("30, 5"), "5,30");
  assert.equal(parseProbes("0"), null);
  assert.equal(parseProbes("5;rm"), null);
  assert.equal(parseProbes("1,2,3,4,5,6,7,8,9"), null);
});

test("full flow against a fake bank: one-time link, relayed input, probe handoff", { timeout: 90000 }, async () => {
  const bank = await fakeBank();
  const origin = `http://127.0.0.1:${bank.address().port}`;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "s2web-"));
  const captured = path.join(dir, "captured.json");
  const stub = path.join(dir, "probe.sh");
  // Stands in for the Rust probe: records only shapes of what it got on stdin, writes a report.
  fs.writeFileSync(stub, `#!/bin/sh
read line
echo "$line" | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const j=JSON.parse(s);require("fs").writeFileSync(process.argv[1],JSON.stringify({cookies:j.cookies.length,names:Object.keys(j.authorize_params).sort(),args:process.argv.slice(2)}))})' "${captured}" "$@"
echo '{"spike":"stub","probes":[]}' > "$7"
`, { mode: 0o755 });
  const report = path.join(dir, "report.json");
  const token = "t".repeat(40);
  const app = createApp({
    host: "127.0.0.1", port: 0, token, proxy: undefined, loginUrl: `${origin}/se-connecter/sso`,
    testOrigin: origin, probeBin: stub, report, allowedHosts: [],
  });
  const port = await app.listen();
  const c = client(port);

  assert.equal((await c.call("GET", "/")).status, 403, "no cookie, no page");
  assert.equal((await c.call("GET", `/?t=${token}`, null, { host: "evil.example" })).status, 400, "bad host");
  assert.equal((await c.call("GET", "/?t=wrong")).status, 403);
  const claim = await c.call("GET", `/?t=${token}`);
  assert.equal(claim.status, 302);
  assert.equal((await client(port).call("GET", `/?t=${token}`)).status, 403, "link is single use");
  assert.equal((await c.call("GET", "/")).status, 200);
  assert.equal((await c.call("POST", "/api/start", { region: "RIVES_DE_PARIS", preset: "short" }, { origin: "http://evil.example" })).status, 403);

  assert.equal((await c.call("POST", "/api/start", { region: "RIVES_DE_PARIS", preset: "short" })).status, 202);
  const frame = await until(async () => { const r = await c.call("GET", "/api/frame"); return r.status === 200 ? r : null; });
  assert.equal(frame.body[0], 0xff, "a JPEG frame");

  const click = (x, y) => c.call("POST", "/api/input", { type: "click", x, y });
  await click(100, 120);
  await c.call("POST", "/api/input", { type: "text", text: "a1234567" });
  await c.call("POST", "/api/input", { type: "key", key: "Enter" });
  await new Promise((r) => setTimeout(r, 500));
  for (const i of [3, 1, 4, 1, 5, 9]) await click(75 + 60 * i, 225);

  await until(async () => (await c.json("GET", "/api/status")).data.phase === "done");
  const status = (await c.json("GET", "/api/status")).data;
  assert.deepEqual(status.report, { spike: "stub", probes: [] });
  const got = JSON.parse(fs.readFileSync(captured, "utf8"));
  assert.equal(got.cookies, 1);
  assert.deepEqual(got.names, ["client_id", "scope"], "volatile PKCE params are dropped");
  assert.deepEqual(got.args.slice(0, 5), ["--state-stdin", "--region", "RIVES_DE_PARIS", "--probe-minutes", "5,30"]);
  assert.ok(!got.args.join(" ").includes("fake-sid"), "no cookie value in argv");

  let stopped = false;
  app.onStop(() => { stopped = true; });
  await c.call("POST", "/api/stop", {});
  await until(() => stopped, 5000);
  bank.close();
  fs.rmSync(dir, { recursive: true, force: true });
});
