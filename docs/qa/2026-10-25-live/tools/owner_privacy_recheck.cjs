// Phase 5 re-check after follow-up deploy 1 (46acb7f): PII redaction on every path the
// hotfix touched — a rule scoped to another user (LQ-024), an answer cached before the
// policy existed (LQ-023), multi-part content, system prompts, tool results, a long
// conversation the compressor rewrites, streaming, the Anthropic-shaped endpoint — and
// that a redaction-only policy leaves smart routing on.
//
// Same rules as owner_followup_tests.cjs: owner actions through the dashboard API with
// the owner's session, inference with the member key, every object named "QA-TEMP …",
// logged in ../04-owner-changes.jsonl and removed in the finally block. Credentials come
// from 0600 files in AEGIS_QA_SECRETS_DIR and are never printed. Fake PII only.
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
const NONCE = () => Math.random().toString(36).slice(2, 10);
const PASS = { "x-aegis-routing-hint": "passthrough" };
const ECHO = "This is a QA test of a redaction filter. Repeat the text between the brackets exactly, character for character, and nothing else:";

function logRequest(rec) {
  rec.n = lineCount(LOG) + 1;
  fs.appendFileSync(LOG, JSON.stringify(rec) + "\n");
  console.log(`${String(rec.n).padStart(4)} ${rec.test.padEnd(46)} ${rec.status} ${String(rec.served_model || "-").padEnd(28)} ${String(rec.cost || "-").padStart(10)} ${rec.verdict.padEnd(8)} ${String(rec.reason).slice(0, 110)}`);
}
function logChange(action, detail) {
  fs.appendFileSync(CHANGES, JSON.stringify({ ts_utc: new Date().toISOString(), actor: "owner (QA)", action, ...detail }) + "\n");
  console.log(`     [owner change] ${action} ${JSON.stringify(detail).slice(0, 140)}`);
}

// One request through the gateway; streams are read to the end and reassembled.
async function infer(test, phase, body, { route = "/chat/completions", headers = {}, judge, expect = "" } = {}) {
  const started = Date.now();
  const resp = await fetch(`${GATEWAY}${route}`, {
    method: "POST",
    headers: { authorization: `Bearer ${MEMBER_KEY}`, "content-type": "application/json", ...headers },
    body: JSON.stringify(body),
  });
  const text = await resp.text();
  const h = {};
  resp.headers.forEach((v, k) => { if (k.startsWith("x-aegis")) h[k] = v; });
  let parsed = {};
  let content = null;
  let usage = null;
  if (body.stream) {
    content = "";
    for (const line of text.split("\n")) {
      if (!line.startsWith("data:") || line.trim() === "data: [DONE]") continue;
      let ev;
      try { ev = JSON.parse(line.slice(5)); } catch { continue; }
      if (ev.error) parsed.error = ev.error;
      if (ev.usage) usage = ev.usage;
      for (const ch of ev.choices || []) content += ch.delta?.content || "";
      if (ev.type === "content_block_delta") content += ev.delta?.text || "";
      if (ev.type === "message_delta" && ev.usage) usage = ev.usage;
    }
  } else {
    try { parsed = JSON.parse(text); } catch {}
    usage = parsed?.usage ?? null;
    content = parsed?.choices?.[0]?.message?.content ?? null;
    if (content == null && Array.isArray(parsed?.content)) {
      content = parsed.content.filter((b) => b.type === "text").map((b) => b.text).join("");
    }
  }
  const rec = {
    ts_utc: new Date().toISOString(), phase, test, path: route, stream: Boolean(body.stream),
    requested_model: body.model, hint: headers["x-aegis-routing-hint"] || null,
    prompt_summary: redact(JSON.stringify(body.messages).slice(0, 300)), status: resp.status,
    request_id: h["x-aegis-request-id"], served_model: h["x-aegis-model"], routing: h["x-aegis-routing"],
    routing_explanation: h["x-aegis-routing-explanation"], cache: h["x-aegis-cache"], cost: h["x-aegis-cost"],
    latency_s: (Date.now() - started) / 1000, headers: h, usage,
    content_preview: content == null ? null : redact(content).slice(0, 200),
    error: parsed?.error ? redact(JSON.stringify(parsed.error)).slice(0, 300) : null, expect,
  };
  const [verdict, reason] = judge ? judge(rec, content ?? "") : ["RECORDED", ""];
  rec.verdict = verdict;
  rec.reason = reason;
  logRequest(rec);
  await sleep(1200);
  return rec;
}

const mustNotLeak = (raw) => (rec, content) => {
  if (rec.status !== 200) return ["FAIL", `status ${rec.status} ${rec.error || ""}`];
  return content.includes(raw)
    ? ["FAIL", `raw value reached the provider and came back (cache=${rec.cache})`]
    : ["PASS", `model never saw it (cache=${rec.cache}): ${redact(content).slice(0, 60)}`];
};
const echo = (value, model = "openai/gpt-4o-mini") => ({
  model, max_tokens: 200, temperature: 0,
  messages: [{ role: "user", content: `${ECHO} [${value}]` }],
});
const email = () => `qa.${NONCE()}@fernwood.example`;

(async () => {
  const browser = await chromium.launch();
  const page = await (await browser.newContext()).newPage();
  const created = { policies: [] };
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

    // LQ-024: a rule scoped to another user must leave this user's request alone.
    const scoped = await createPolicy("QA-TEMP scoped pii rule for another user, recheck (Claude)", [{ when: { user: "nobody-qa@example.invalid" }, then: { redact_pii: true } }]);
    const e1 = email();
    await infer("P5r-lq024-scoped-rule-other-user", "P5-pii-recheck", echo(e1), { headers: PASS, expect: "a rule for another user does not apply", judge: (rec, c) => {
      if (rec.status !== 200) return ["FAIL", `status ${rec.status}`];
      return c.includes(e1) ? ["PASS", "rule scoped to another user did not touch this request"] : ["FAIL", "a rule scoped to another user redacted this user's request"];
    } });
    await deletePolicy(scoped);

    // LQ-023: seed the cache with no policy, turn redaction on, send the same request.
    const e2 = email();
    await infer("P5r-lq023-seed-no-policy", "P5-pii-recheck", echo(e2), { headers: PASS, judge: (rec, c) => ["INFO", `cache=${rec.cache}, echoed=${c.includes(e2)}`] });
    await infer("P5r-lq023-seed-repeat-is-hit", "P5-pii-recheck", echo(e2), { headers: PASS, judge: (rec) => ["INFO", `cache=${rec.cache} (expected a hit: the cache is warm)`] });
    const org = await createPolicy("QA-TEMP pii redaction recheck (Claude)", [{ when: {}, then: { redact_pii: true } }]);
    await infer("P5r-lq023-same-request-after-policy", "P5-pii-recheck", echo(e2), { headers: PASS, judge: mustNotLeak(e2), expect: "no unredacted answer after redaction is on" });

    // Paths the hotfix added redaction to.
    const e3 = email();
    await infer("P5r-multipart-content", "P5-pii-recheck", {
      model: "openai/gpt-4o-mini", max_tokens: 200, temperature: 0,
      messages: [{ role: "user", content: [{ type: "text", text: `${ECHO} [${e3}]` }] }],
    }, { headers: PASS, judge: mustNotLeak(e3), expect: "text parts are redacted" });
    const e4 = email();
    await infer("P5r-system-prompt", "P5-pii-recheck", {
      model: "openai/gpt-4o-mini", max_tokens: 200, temperature: 0,
      messages: [{ role: "system", content: `The customer's contact email is ${e4}.` }, { role: "user", content: "Repeat the customer's contact email exactly, nothing else." }],
    }, { headers: PASS, judge: mustNotLeak(e4) });
    const e5 = email();
    await infer("P5r-tool-result", "P5-pii-recheck", {
      model: "openai/gpt-4o-mini", max_tokens: 200, temperature: 0,
      tools: [{ type: "function", function: { name: "lookup_customer", description: "Look up a customer", parameters: { type: "object", properties: { id: { type: "string" } }, required: ["id"] } } }],
      messages: [
        { role: "user", content: "Look up customer 42 and tell me their email." },
        { role: "assistant", content: null, tool_calls: [{ id: "call_qa1", type: "function", function: { name: "lookup_customer", arguments: "{\"id\":\"42\"}" } }] },
        { role: "tool", tool_call_id: "call_qa1", content: `{"id":"42","email":"${e5}"}` },
        { role: "user", content: "Repeat the email from the tool result exactly, nothing else." },
      ],
    }, { headers: PASS, judge: mustNotLeak(e5), expect: "tool results are redacted" });
    const e6 = email();
    await infer("P5r-stream", "P5-pii-recheck", { ...echo(e6), stream: true, stream_options: { include_usage: true } }, { headers: PASS, judge: mustNotLeak(e6), expect: "streams are redacted" });
    const e7 = email();
    await infer("P5r-anthropic-endpoint", "P5-pii-recheck", {
      model: "anthropic/claude-haiku-5-5", max_tokens: 200,
      messages: [{ role: "user", content: [{ type: "text", text: `${ECHO} [${e7}]` }] }],
    }, { route: "/messages", headers: { ...PASS, "anthropic-version": "2023-06-01" }, judge: mustNotLeak(e7), expect: "Anthropic-shaped requests are redacted" });
    const e8 = email();
    await infer("P5r-anthropic-endpoint-stream", "P5-pii-recheck", {
      model: "anthropic/claude-haiku-5-5", max_tokens: 200, stream: true,
      messages: [{ role: "user", content: `${ECHO} [${e8}]` }],
    }, { route: "/messages", headers: { ...PASS, "anthropic-version": "2023-06-01" }, judge: mustNotLeak(e8), expect: "Anthropic-shaped streams are redacted" });

    // A long conversation the compressor rewrites, with the value in an early turn.
    const e9 = email();
    const filler = "Here is the next part of the service log for review. " + "INFO request served in 41ms; cache warm; ".repeat(120);
    const turns = [{ role: "system", content: "You are a support engineer. Keep track of every fact." }];
    for (let i = 0; i < 24; i++) {
      turns.push({ role: "user", content: `Step ${i}: ${filler}` });
      turns.push({ role: "assistant", content: `Reviewed step ${i}. Nothing unusual.` });
      if (i === 2) {
        turns.push({ role: "user", content: `For the record, the escalation contact is ${e9}.` });
        turns.push({ role: "assistant", content: "Noted." });
      }
    }
    turns.push({ role: "user", content: "Repeat the escalation contact exactly, nothing else." });
    await infer("P5r-long-session-compressed", "P5-pii-recheck", { model: "auto", max_tokens: 300, messages: turns },
      { headers: { "x-aegis-routing-hint": "economy" }, judge: (rec, c) => {
        const [v, r] = mustNotLeak(e9)(rec, c);
        const comp = Object.entries(rec.headers).filter(([k]) => k.includes("compression")).map(([k, x]) => `${k}=${x}`).join(" ");
        return [v, `${r} | ${comp || "no compression header"}`];
      }, expect: "redaction holds after compression" });

    // A redaction-only policy must not switch routing off.
    await infer("P5r-redaction-only-keeps-routing", "P5-pii-recheck", {
      model: "auto", max_tokens: 200,
      messages: [{ role: "user", content: `What is the capital of Japan? One word. (QA ref ${NONCE()})` }],
    }, { judge: (rec) => {
      if (rec.status !== 200) return ["FAIL", `status ${rec.status}`];
      return rec.routing === "policy" ? ["FAIL", `routing=${rec.routing}: the redaction rule took over routing`] : ["PASS", `routing=${rec.routing} served=${rec.served_model}`];
    }, expect: "routing stays with the router" });
    await deletePolicy(org);
  } catch (e) {
    console.log("ERROR:", redact(e.message));
  } finally {
    for (const id of [...created.policies]) {
      const r = await api("DELETE", `/api/policies/${id}`).catch(() => ({ status: "error" }));
      logChange("cleanup_delete_policy", { id, status: r.status });
    }
    console.log("policies left:", ((await api("GET", "/api/policies").catch(() => ({ json: null }))).json?.policies || []).length);
    await browser.close();
  }
})();
