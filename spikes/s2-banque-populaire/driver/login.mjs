// S2 spike login driver (Playwright). Throwaway: speaks JSON lines with the Rust spike.
// Reads the identifier from its stdin (never argv/env), writes nothing to disk but
// keypad pictures into the private shots_dir, and never prints a secret to stderr.
// UNVERIFIED against the live site until a maintainer run: selectors come from the
// protocol notes in docs/spikes/S2-banque-populaire.md.
import { chromium } from "playwright";
import { createInterface } from "node:readline";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";

const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const emit = (o) => process.stdout.write(JSON.stringify(o) + "\n");
const next = async () => JSON.parse((await lines.next()).value);
const fail = (code) => { emit({ event: "error", code }); process.exit(1); };

const start = await next();
const suffix = start.allowed_suffix;
const allowed = (u) => {
  try { const x = new URL(u); return x.protocol === "https:" && x.hostname.endsWith(suffix); }
  catch { return false; }
};
const browser = await chromium.launch({ headless: true });
const context = await browser.newContext({ locale: "fr-FR" });
const page = await context.newPage();
await page.route("**/*", (route) =>
  allowed(route.request().url()) ? route.continue() : route.abort());

const authorizeUrls = [];
page.on("request", (req) => {
  const u = new URL(req.url());
  if (u.pathname === "/api/oauth/v2/authorize" && allowed(req.url())
      && new URL(page.url()).pathname.startsWith("/espace-client")) {
    authorizeUrls.push(req.url());
  }
});

try {
  await page.goto(start.login_url, { waitUntil: "domcontentloaded", timeout: 30000 });
  await page.locator("#no_consent_btn").click({ timeout: 4000 }).catch(() => {});
  await page.locator('neo-select-simple button[role="combobox"]').click({ timeout: 15000 });
  await page.locator('neo-select-simple-option[role="option"]', { hasText: start.region_label })
    .first().click({ timeout: 10000 });
  await page.locator('input[type="text"][id^="neo-input-"]').first().fill(start.identifier);
  await page.keyboard.press("Enter");
  const buttons = page.locator(".keyboard-button");
  await buttons.first().waitFor({ timeout: 20000 });
  const count = await buttons.count();
  for (let i = 0; i < count; i++) {
    await writeFile(join(start.shots_dir, `button-${i}.png`), await buttons.nth(i).screenshot());
  }
  emit({ event: "keypad", buttons: count });
  const answer = await next();
  for (const idx of answer.indexes) await buttons.nth(idx).click({ timeout: 5000 });
  await page.keyboard.press("Enter");
  emit({ event: "awaiting_approval" });
  await page.waitForURL(/\/espace-client/, { timeout: 150000 });
  await page.reload({ waitUntil: "domcontentloaded" });
  for (let i = 0; i < 40 && authorizeUrls.length === 0; i++) await page.waitForTimeout(250);
  if (authorizeUrls.length === 0) fail("NO_AUTHORIZE_CAPTURED");
  const params = {};
  for (const [k, v] of new URL(authorizeUrls[0]).searchParams) {
    if (!["code_challenge", "code_challenge_method", "nonce"].includes(k) && !(k in params)) params[k] = v;
  }
  const cookies = (await context.cookies())
    .filter((c) => c.domain.replace(/^\./, "").endsWith(suffix.replace(/^\./, "")))
    .map((c) => ({ name: c.name, value: c.value, domain: c.domain }));
  emit({ event: "state", cookies, authorize_params: params });
} catch (e) {
  fail(e && e.name === "TimeoutError" ? "TIMEOUT" : "LOGIN_FAILED");
} finally {
  await browser.close().catch(() => {});
}
