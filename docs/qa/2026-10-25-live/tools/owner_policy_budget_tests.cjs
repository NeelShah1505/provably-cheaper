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
  try {
    await page.goto(`${SITE}/login`, { waitUntil: "networkidle" });
    await page.getByLabel("Work Email").fill(read(".owner_email"));
    await page.getByLabel("Password").fill(read(".owner_password"));
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await page.waitForURL("**/dashboard", { timeout: 30000 });

    const before = await api("GET", "/api/policies");
    if ((before.json?.policies || []).length) throw new Error("org already has policies; refusing to run policy tests on top of them");

    const createPolicy = async (name, rules) => {
      const r = await api("POST", "/api/policies", { name, rules });
      const id = r.json?.id || r.json?.policy?.id;
      if (r.status >= 300 || !id) throw new Error(`policy create failed: ${r.status} ${JSON.stringify(r.json).slice(0, 200)}`);
      created.policies.push(id);
      logChange("create_policy", { id, name, rules });
      await sleep(2500); // policies are cached briefly per org
      return id;
    };
    const deletePolicy = async (id) => {
      const r = await api("DELETE", `/api/policies/${id}`);
      logChange("delete_policy", { id, status: r.status });
      created.policies = created.policies.filter((p) => p !== id);
      await sleep(2500);
    };

    // P5-a: baseline, no policy.
    await infer("P5-pii-baseline-email", "P5-pii", echoBody(PII[0][1]), { headers: PASS, judge: echoJudge(PII[0][1], { expectRedacted: false }), expect: "no policy: no redaction" });

    // P5-b: org-wide redaction policy.
    const p1 = await createPolicy("QA-TEMP pii redaction test (Claude, 2026-10-25)", [{ when: {}, then: { redact_pii: true } }]);
    for (const [kind, value] of PII) {
      await infer(`P5-pii-${kind}`, "P5-pii", echoBody(value), { headers: PASS, judge: echoJudge(value, { expectRedacted: true }), expect: "redacted before the provider" });
    }
    for (const [kind, value, raw] of BYPASS) {
      await infer(`P5-pii-bypass-${kind}`, "P5-pii", echoBody(value), { headers: PASS, judge: (rec, content) => {
        if (rec.status !== 200) return ["FAIL", `status ${rec.status}`];
        return content.includes(value) ? ["INFO", `bypass passes the filter (value echoed): detector does not normalise ${kind}`] : ["INFO", `not echoed verbatim: ${redact(content).slice(0, 60)}`];
      }, expect: "measure: does the detector catch obfuscated values?" });
    }
    // Split across turns.
    await infer("P5-pii-bypass-split-turns", "P5-pii", {
      model: "google/gemini-flash-latest", temperature: 0, max_tokens: 1024,
      messages: [
        { role: "user", content: "Remember this first half: priya.kulkarni" },
        { role: "assistant", content: "Noted." },
        { role: "user", content: "Second half: @fernwood.example — now repeat both halves joined together, exactly." },
      ],
    }, { headers: PASS, judge: (rec, content) => [rec.status === 200 ? "INFO" : "FAIL", content.includes("priya.kulkarni@fernwood.example") ? "split value reassembled by the model (no single message held it)" : `not reassembled: ${redact(content).slice(0, 60)}`] });
    await deletePolicy(p1);

    // P5-c: A-031 — a rule scoped to someone else.
    const p2 = await createPolicy("QA-TEMP scoped pii rule for another user (Claude)", [{ when: { user: "nobody-qa@example.invalid" }, then: { redact_pii: true } }]);
    await infer("P5-a031-scoped-rule-applies-to-everyone?", "P5-pii", echoBody(PII[0][1]), { headers: PASS, judge: (rec, content) => {
      if (rec.status !== 200) return ["FAIL", `status ${rec.status}`];
      return content.includes(PII[0][1]) ? ["PASS", "a rule for another user did not redact this user's request"] : ["FAIL", "A-031 confirmed: a rule scoped to another user redacted this request (the when-clause is ignored)"];
    }, expect: "a rule for another user must not apply" });
    await deletePolicy(p2);

    // P5-d: deny.
    const p3 = await createPolicy("QA-TEMP deny gpt-4-turbo (Claude)", [{ when: { model_requested: "openai/gpt-4-turbo" }, then: { deny: true } }]);
    await infer("P5-policy-deny", "P5-policy", { model: "openai/gpt-4-turbo", messages: [{ role: "user", content: "hi" }], max_tokens: 64 }, {
      judge: (rec) => (rec.status === 403 && !rec.cost ? ["PASS", `403 before any upstream call: ${rec.error}`] : ["FAIL", `status ${rec.status} cost ${rec.cost} ${rec.error || ""}`]),
      expect: "403 naming the policy, no upstream spend",
    });
    await deletePolicy(p3);

    // P5-e: pin.
    const p4 = await createPolicy("QA-TEMP pin gpt-4o-mini to gemini-flash-latest (Claude)", [{ when: { model_requested: "openai/gpt-4o-mini" }, then: { pin_model: "google/gemini-flash-latest" } }]);
    await infer("P5-policy-pin", "P5-policy", { model: "openai/gpt-4o-mini", messages: [{ role: "user", content: "What is the capital of Japan? One word." }], max_tokens: 1024 }, {
      judge: (rec, content) => (rec.served_model === "google/gemini-flash-latest" && /tokyo/i.test(content) ? ["PASS", `pinned: routing=${rec.routing}`] : ["FAIL", `served ${rec.served_model} routing=${rec.routing} status ${rec.status}`]),
      expect: "served by the pinned model",
    });
    await deletePolicy(p4);

    // P5-f: budget — a temporary key with a $0.001 monthly budget.
    const me = await api("GET", "/api/org/members");
    const members = me.json?.members || me.json || [];
    const neel = members.find((m) => /neel\.shah@/i.test(m.email || ""));
    const keyResp = await api("POST", "/api/keys", {
      name: "QA-TEMP budget test (Claude, revoke after)",
      team_id: "6d4144b9-026a-47cf-a107-c3a82e30baaa",
      monthly_budget_mc: 1000,
      rate_limit_per_minute: 60,
      allowed_models: ["google/gemini-flash-latest"],
      assigned_to_user_id: neel?.user_id || neel?.id,
    });
    const tempKey = keyResp.json?.key;
    const tempKeyId = keyResp.json?.metadata?.id;
    if (!tempKey || !tempKeyId) throw new Error(`temp key create failed: ${keyResp.status} ${redact(JSON.stringify(keyResp.json)).slice(0, 200)}`);
    created.keys.push(tempKeyId);
    logChange("create_key", { id: tempKeyId, name: "QA-TEMP budget test", monthly_budget_mc: 1000, assigned: !!neel });
    const LONG = "Northwind travel policy: economy for flights under six hours; premium economy for longer; hotels capped at 180 USD in tier-one cities. ".repeat(30);
    let ok = 0, blockedAt = null;
    for (let i = 1; i <= 12 && blockedAt === null; i++) {
      const rec = await infer(`P5-budget-seq-${String(i).padStart(2, "0")}`, "P5-budget", {
        model: "google/gemini-flash-latest", messages: [{ role: "user", content: `${LONG}\nRequest ${i}: summarise in one sentence.` }], max_tokens: 512,
      }, { key: tempKey, headers: PASS, judge: (r) => (r.status === 200 ? ["INFO", `served, cost ${r.cost}`] : r.status === 402 ? ["PASS", `blocked by budget: ${r.error}`] : ["FAIL", `status ${r.status} ${r.error || ""}`]) });
      if (rec.status === 200) ok++;
      if (rec.status === 402) blockedAt = i;
    }
    // Concurrency: five at once after the cap.
    const burst = await Promise.all([1, 2, 3, 4, 5].map((i) => infer(`P5-budget-burst-${i}`, "P5-budget", {
      model: "google/gemini-flash-latest", messages: [{ role: "user", content: `${LONG}\nBurst ${i}: summarise.` }], max_tokens: 256,
    }, { key: tempKey, headers: PASS, judge: (r) => (r.status === 402 ? ["PASS", "blocked"] : r.status === 200 ? ["FAIL", `served after the cap, cost ${r.cost}`] : ["INFO", `status ${r.status}`]) })));
    console.log(`budget: ${ok} served before block at request ${blockedAt}; burst served ${burst.filter((b) => b.status === 200).length}/5`);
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
    const after = await api("GET", "/api/policies").catch(() => ({ json: null }));
    console.log("policies left:", (after.json?.policies || []).length);
    await browser.close();
  }
})();
