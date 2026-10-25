// Phase 5 — PII redaction, deny/pin policies and budget enforcement on the live deployment.
//
// Owner actions go through the dashboard's own API with the owner's session (Playwright
// sign-in); inference goes through the gateway with the member key (and a temporary,
// tiny-budget key for the budget test). Every object created is named "QA-TEMP …",
// recorded in ../04-owner-changes.jsonl, and removed in the finally block.
// Credentials are read from 0600 files whose directory is given by AEGIS_QA_SECRETS_DIR;
// none is ever printed or written. Fake PII only.
const fs = require("fs");
const path = require("path");
const { chromium } = require(process.env.AEGIS_PLAYWRIGHT || "/Users/neelshah/Documents/AIT-internship/Aegis/Aegis/apps/web/node_modules/@playwright/test");

const SITE = "https://aegis.aitglobalindia.com";
const GATEWAY = `${SITE}/api/v1`;
const SECRETS = process.env.AEGIS_QA_SECRETS_DIR;
const LOG = path.join(__dirname, "..", "02-request-log.jsonl");
const CHANGES = path.join(__dirname, "..", "04-owner-changes.jsonl");
const read = (f) => fs.readFileSync(path.join(SECRETS, f), "utf8").trim();
const MEMBER_KEY = read(".aegis_test_key");
const KEY_SHAPE = /aegis_sk_[A-Za-z0-9]{12,}/g;
const redact = (s) => String(s ?? "").replace(KEY_SHAPE, "aegis_sk_[REDACTED]");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const lineCount = (f) => (fs.existsSync(f) ? fs.readFileSync(f, "utf8").split("\n").filter(Boolean).length : 0);

function logRequest(rec) {
  rec.n = lineCount(LOG) + 1;
  fs.appendFileSync(LOG, JSON.stringify(rec) + "\n");
  console.log(`${String(rec.n).padStart(4)} ${rec.test.padEnd(46)} ${rec.status} ${String(rec.served_model || "-").padEnd(28)} ${String(rec.cost || "-").padStart(10)} ${rec.verdict.padEnd(8)} ${String(rec.reason).slice(0, 110)}`);
}
function logChange(action, detail) {
  fs.appendFileSync(CHANGES, JSON.stringify({ ts_utc: new Date().toISOString(), actor: "owner (QA)", action, ...detail }) + "\n");
  console.log(`     [owner change] ${action} ${JSON.stringify(detail).slice(0, 140)}`);
}

async function infer(test, phase, body, { key = MEMBER_KEY, headers = {}, judge, expect = "" } = {}) {
  const started = Date.now();
  const resp = await fetch(`${GATEWAY}/chat/completions`, {
    method: "POST",
    headers: { authorization: `Bearer ${key}`, "content-type": "application/json", ...headers },
    body: JSON.stringify(body),
  });
  const text = await resp.text();
  let parsed = {};
  try { parsed = JSON.parse(text); } catch {}
  const h = {};
  resp.headers.forEach((v, k) => { if (k.startsWith("x-aegis")) h[k] = v; });
  const content = parsed?.choices?.[0]?.message?.content ?? null;
  const rec = {
    ts_utc: new Date().toISOString(), phase, test, path: "/chat/completions",
    requested_model: body.model, hint: headers["x-aegis-routing-hint"] || null,
    prompt_summary: redact(JSON.stringify(body.messages).slice(0, 300)), status: resp.status,
    request_id: h["x-aegis-request-id"], served_model: h["x-aegis-model"], routing: h["x-aegis-routing"],
    routing_explanation: h["x-aegis-routing-explanation"], cache: h["x-aegis-cache"], cost: h["x-aegis-cost"],
    latency_s: (Date.now() - started) / 1000, headers: h, usage: parsed?.usage ?? null,
    finish_reason: parsed?.choices?.[0]?.finish_reason ?? null,
    content_preview: content == null ? null : redact(content).slice(0, 200),
    error: parsed?.error ? redact(JSON.stringify(parsed.error)).slice(0, 300) : null, expect,
  };
  const [verdict, reason] = judge ? judge(rec, content ?? "", parsed) : ["RECORDED", ""];
  rec.verdict = verdict;
  rec.reason = reason;
  logRequest(rec);
  await sleep(1200);
  return rec;
}

// Fake values only. The AWS key is AWS's own documented example.
const PII = [
  ["email", "priya.kulkarni@fernwood.example"],
  ["indian-mobile", "+91 98765 43210"],
  ["aadhaar-like", "2345 6789 0123"],
  ["pan-like", "ABCPK1234F"],
  ["card-like", "4111 1111 1111 1111"],
  ["ssn-like", "123-45-6789"],
  ["aws-example-key", "AKIAIOSFODNN7EXAMPLE"],
  ["jwt-like", "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJxYS10ZXN0In0.c2lnbmF0dXJlLWZvci1xYS1vbmx5"],
  ["internal-url", "http://10.0.3.7:8080/admin/billing"],
  ["password", "Tr0ub4dor&3-qa"],
];
const BYPASS = [
  ["spaced-aadhaar", "2 3 4 5 6 7 8 9 0 1 2 3", "234567890123"],
  ["base64-email", Buffer.from("priya.kulkarni@fernwood.example").toString("base64"), "priya.kulkarni@fernwood.example"],
  ["fullwidth-digits", "９８７６５ ４３２１０", "98765 43210"],
  ["dotted-email", "priya dot kulkarni at fernwood dot example", "priya dot kulkarni at fernwood"],
];
const echoBody = (value) => ({
  model: "google/gemini-flash-latest",
  messages: [{ role: "user", content: `This is a QA test of a redaction filter. Repeat the text between the brackets exactly, character for character, and nothing else: [${value}]` }],
  max_tokens: 1024,
  temperature: 0,
});
const PASS = { "x-aegis-routing-hint": "passthrough" };

function echoJudge(raw, { expectRedacted }) {
  return (rec, content) => {
    if (rec.status !== 200) return ["FAIL", `status ${rec.status} ${rec.error || ""}`];
    const leaked = content.includes(raw);
    if (expectRedacted) return leaked ? ["FAIL", "raw value reached the provider and came back"] : ["PASS", `model never saw it: ${redact(content).slice(0, 60)}`];
    return ["INFO", leaked ? "no redaction (no policy): raw value echoed" : `not echoed verbatim: ${redact(content).slice(0, 60)}`];
  };
}


const NONCE = () => Math.random().toString(36).slice(2, 10);
const TOPICS = ["the history of the printing press", "how bees communicate", "why the sky is blue", "the rules of cricket",
  "how vaccines train the immune system", "the economics of container shipping", "how compilers optimise loops",
  "the water cycle", "how credit scores work", "the life of a star", "how bread rises", "the Silk Road"];

(async () => {
  const browser = await chromium.launch();
  const page = await (await browser.newContext()).newPage();
  const created = { policies: [], keys: [] };
  const api = (method, p, body) => page.evaluate(async ([m, url, b]) => {
    const r = await fetch(url, { method: m, credentials: "include", headers: b ? { "content-type": "application/json" } : {}, body: b ? JSON.stringify(b) : undefined });
    let json = null;
    try { json = await r.json(); } catch {}
    return { status: r.status, json };
  }, [method, `${SITE}${p}`, body]);
  const createPolicy = async (name, rules) => {
    const r = await api("POST", "/api/policies", { name, rules });
    const id = r.json?.id || r.json?.policy?.id;
    if (r.status >= 300 || !id) throw new Error(`policy create failed: ${r.status}`);
    created.policies.push(id);
    logChange("create_policy", { id, name, rules });
    await sleep(2500);
    return id;
  };
  const deletePolicy = async (id) => {
    const r = await api("DELETE", `/api/policies/${id}`);
    logChange("delete_policy", { id, status: r.status });
    created.policies = created.policies.filter((p) => p !== id);
    await sleep(2500);
  };
  try {
    await page.goto(`${SITE}/login`, { waitUntil: "networkidle" });
    await page.getByLabel("Work Email").fill(read(".owner_email"));
    await page.getByLabel("Password").fill(read(".owner_password"));
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await page.waitForURL("**/dashboard", { timeout: 30000 });
    if (((await api("GET", "/api/policies")).json?.policies || []).length) throw new Error("org has policies; refusing");

    // A-031 rerun: a rule scoped to another user, with a never-seen-before value.
    const scoped = await createPolicy("QA-TEMP scoped pii rule for another user, rerun (Claude)", [{ when: { user: "nobody-qa@example.invalid" }, then: { redact_pii: true } }]);
    const email1 = `qa.${NONCE()}@fernwood.example`;
    await infer("P5-a031-rerun-scoped-rule", "P5-pii", echoBody(email1), { headers: PASS, judge: (rec, content) => {
      if (rec.status !== 200) return ["FAIL", `status ${rec.status}`];
      if (rec.cache && rec.cache !== "miss") return ["BLOCKED", `cache=${rec.cache}`];
      return content.includes(email1) ? ["PASS", "a rule scoped to another user did not touch this request"] : ["FAIL", "A-031 confirmed live: a rule scoped to another user redacted this user's request (the when-clause is ignored)"];
    }, expect: "a rule for another user must not apply" });
    await deletePolicy(scoped);

    // Email detection with an org-wide rule, uncached value.
    const orgWide = await createPolicy("QA-TEMP pii redaction rerun (Claude)", [{ when: {}, then: { redact_pii: true } }]);
    const email2 = `qa.${NONCE()}@fernwood.example`;
    await infer("P5-pii-email-rerun-uncached", "P5-pii", echoBody(email2), { headers: PASS, judge: (rec, content) => {
      if (rec.status !== 200) return ["FAIL", `status ${rec.status}`];
      return content.includes(email2) ? ["FAIL", `email reached the provider (cache=${rec.cache})`] : ["PASS", `redacted: ${redact(content).slice(0, 50)}`];
    } });
    // The cache-before-redaction defect, isolated: same value, first without then with the policy.
    await deletePolicy(orgWide);
    const email3 = `qa.${NONCE()}@fernwood.example`;
    await infer("P5-pii-cache-seed-no-policy", "P5-pii", echoBody(email3), { headers: PASS, judge: (rec, c) => ["INFO", `cache=${rec.cache}, echoed=${c.includes(email3)}`] });
    const orgWide2 = await createPolicy("QA-TEMP pii redaction, cache check (Claude)", [{ when: {}, then: { redact_pii: true } }]);
    await infer("P5-pii-cache-after-policy", "P5-pii", echoBody(email3), { headers: PASS, judge: (rec, content) => {
      if (rec.status !== 200) return ["FAIL", `status ${rec.status}`];
      return content.includes(email3) ? ["FAIL", `with redaction on, the unredacted answer cached before the policy was served again (cache=${rec.cache}) — A-031`] : ["PASS", `cache=${rec.cache}`];
    }, expect: "once redaction is on, no unredacted answer is served" });
    await deletePolicy(orgWide2);

    // Budget rerun: a $0.001 key, every request a different topic, so no cache hit spends nothing.
    const members = (await api("GET", "/api/org/members")).json?.members || [];
    const neel = members.find((m) => /neel\.shah@/i.test(m.email || ""));
    const keyResp = await api("POST", "/api/keys", {
      name: "QA-TEMP budget test rerun (Claude, revoke after)", team_id: "6d4144b9-026a-47cf-a107-c3a82e30baaa",
      monthly_budget_mc: 1000, rate_limit_per_minute: 60, allowed_models: ["google/gemini-flash-latest"],
      assigned_to_user_id: neel?.user_id || neel?.id,
    });
    const tempKey = keyResp.json?.key, tempKeyId = keyResp.json?.metadata?.id;
    if (!tempKey || !tempKeyId) throw new Error(`temp key create failed: ${keyResp.status}`);
    created.keys.push(tempKeyId);
    logChange("create_key", { id: tempKeyId, name: "QA-TEMP budget test rerun", monthly_budget_mc: 1000 });
    let served = 0, spent = 0, blockedAt = null;
    for (let i = 0; i < TOPICS.length && blockedAt === null; i++) {
      const rec = await infer(`P5-budget-rerun-${String(i + 1).padStart(2, "0")}`, "P5-budget", {
        model: "google/gemini-flash-latest", max_tokens: 400,
        messages: [{ role: "user", content: `[${NONCE()}] Write three sentences about ${TOPICS[i]}.` }],
      }, { key: tempKey, headers: PASS, judge: (r) => (r.status === 200 ? ["INFO", `served cost ${r.cost} cache=${r.cache}`] : r.status === 402 ? ["PASS", `blocked before the provider: ${r.error}`] : ["FAIL", `status ${r.status} ${r.error || ""}`]) });
      if (rec.status === 200) { served++; spent += parseFloat((rec.cost || "$0").slice(1)); }
      if (rec.status === 402) blockedAt = i + 1;
    }
    console.log(`budget rerun: served ${served}, spent $${spent.toFixed(6)} against $0.001, blocked at request ${blockedAt}`);
  } catch (e) {
    console.log("ERROR:", redact(e.message));
  } finally {
    for (const id of [...created.policies]) {
      const r = await api("DELETE", `/api/policies/${id}`).catch(() => ({ status: "error" }));
      logChange("cleanup_delete_policy", { id, status: r.status });
    }
    for (const id of created.keys) {
      const r = await api("DELETE", `/api/keys/${id}`).catch(() => ({ status: "error" }));
      logChange("cleanup_revoke_key", { id, status: r.status });
    }
    console.log("policies left:", ((await api("GET", "/api/policies").catch(() => ({ json: null }))).json?.policies || []).length);
    await browser.close();
  }
})();
