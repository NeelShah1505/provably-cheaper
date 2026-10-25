// Read-only owner checks after follow-up deploy 1 (46acb7f): the email-settings 500 (LQ-017),
// request ids clients see vs ids stored (LQ-018), failed requests in the log (LQ-020) and
// stored cost vs the cost header for the latest requests (LQ-021).
//
// GET requests only, through the dashboard API with the owner's session. Credentials come from
// 0600 files in AEGIS_QA_SECRETS_DIR and are never printed. Prints counts and ids, never bodies
// that could hold prompt text.
const fs = require("fs");
const path = require("path");
const { chromium } = require(process.env.AEGIS_PLAYWRIGHT || "/Users/neelshah/Documents/AIT-internship/Aegis/Aegis/apps/web/node_modules/@playwright/test");

const SITE = "https://aegis.aitglobalindia.com";
const SECRETS = process.env.AEGIS_QA_SECRETS_DIR;
const LOG = path.join(__dirname, "..", "02-request-log.jsonl");
const read = (f) => fs.readFileSync(path.join(SECRETS, f), "utf8").trim();

(async () => {
  const browser = await chromium.launch();
  const page = await (await browser.newContext()).newPage();
  const get = (p) => page.evaluate(async (url) => {
    const r = await fetch(url, { credentials: "include" });
    let json = null;
    try { json = await r.json(); } catch {}
    return { status: r.status, json };
  }, `${SITE}${p}`);
  try {
    await page.goto(`${SITE}/login`, { waitUntil: "networkidle" });
    await page.getByLabel("Work Email").fill(read(".owner_email"));
    await page.getByLabel("Password").fill(read(".owner_password"));
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await page.waitForURL("**/dashboard", { timeout: 30000 });

    const email = await get("/api/org/settings/email");
    console.log(`LQ-017 GET /api/org/settings/email -> ${email.status}`);

    const reqs = await get("/api/requests?limit=200");
    const rows = reqs.json?.requests || reqs.json?.data || reqs.json || [];
    const list = Array.isArray(rows) ? rows : [];
    console.log(`GET /api/requests?limit=200 -> ${reqs.status}, ${list.length} rows; keys: ${Object.keys(list[0] || {}).slice(0, 30).join(",")}`);
    const byId = new Map(list.map((r) => [String(r.request_id || r.id), r]));
    const statuses = {};
    for (const r of list) {
      const s = String(r.status_code ?? r.status ?? r.http_status ?? "?");
      statuses[s] = (statuses[s] || 0) + 1;
    }
    console.log(`LQ-020 stored status classes: ${JSON.stringify(statuses)}`);

    const ours = fs.readFileSync(LOG, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l))
      .filter((r) => r.n >= 236 && r.request_id);
    let found = 0, missing = 0, costEq = 0, costNe = [];
    for (const r of ours) {
      const s = byId.get(r.request_id);
      if (!s) { missing++; continue; }
      found++;
      const storedMc = Number(s.cost_mc ?? s.actual_cost_mc ?? s.cost_micro_cents ?? NaN);
      const header = r.cost ? Math.round(parseFloat(r.cost.slice(1)) * 1e6) : NaN;
      if (!Number.isNaN(storedMc) && !Number.isNaN(header)) {
        // Aegis stores money as integer micro-units (1 USD = 1,000,000) and the header has six
        // decimals, so the two agree to within one unit of rounding.
        if (Math.abs(storedMc - header) <= 1) costEq++; else costNe.push([r.n, storedMc, r.cost]);
      }
    }
    console.log(`LQ-018 our request ids (n>=236) found in the stored log: ${found}, not found: ${missing}`);
    console.log(`LQ-021 stored cost == header for ${costEq}; differing: ${JSON.stringify(costNe.slice(0, 10))}`);
  } catch (e) {
    console.log("ERROR:", e.message);
  } finally {
    await browser.close();
  }
})();
