/**
 * Unit tests for `getApiUrl()` in `lib/api.ts`: the base every gateway call is built on.
 *
 * Plain `node:test` (`npm test`). `lib/api.ts` has no imports, so it is transpiled with the
 * project's own compiler and loaded from a data: URL, like `security-headers.test.mjs` does.
 * `getApiUrl()` reads `NEXT_PUBLIC_AEGIS_API_URL` when it is called (Next.js inlines the
 * value at build time; here it is read from `process.env`), so each case sets it first.
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { afterEach, test } from "node:test";
import ts from "typescript";

const source = readFileSync(new URL("./api.ts", import.meta.url), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
});
const { getApiUrl, getConnectUrls } = await import(
  `data:text/javascript;base64,${Buffer.from(outputText).toString("base64")}`
);

const ORIGINAL = process.env.NEXT_PUBLIC_AEGIS_API_URL;
const ORIGINAL_SITE = process.env.NEXT_PUBLIC_SITE_URL;

afterEach(() => {
  if (ORIGINAL === undefined) delete process.env.NEXT_PUBLIC_AEGIS_API_URL;
  else process.env.NEXT_PUBLIC_AEGIS_API_URL = ORIGINAL;
  if (ORIGINAL_SITE === undefined) delete process.env.NEXT_PUBLIC_SITE_URL;
  else process.env.NEXT_PUBLIC_SITE_URL = ORIGINAL_SITE;
  delete globalThis.window;
});

/** `getApiUrl()` as a browser on `https://dash.example.com` sees it. */
function inBrowser() {
  globalThis.window = { location: { hostname: "dash.example.com", protocol: "https:" } };
  return getApiUrl();
}

test("st11 a trailing slash on the gateway URL is dropped, so no call goes to //api/...", () => {
  for (const [configured, expected] of [
    ["https://api.aegis.example.com/", "https://api.aegis.example.com"],
    ["https://api.aegis.example.com//", "https://api.aegis.example.com"],
    ["https://aegis.example.com/gateway/", "https://aegis.example.com/gateway"],
    ["https://api.aegis.example.com", "https://api.aegis.example.com"],
  ]) {
    process.env.NEXT_PUBLIC_AEGIS_API_URL = configured;
    assert.equal(getApiUrl(), expected, `server, ${configured}`);
    assert.equal(inBrowser(), expected, `browser, ${configured}`);
    assert.ok(!`${getApiUrl()}/api/compression/preview`.includes("//api/"), configured);
    delete globalThis.window;
  }
});

test("st11 an unset or empty gateway URL falls back to port 8080 on the page's own host", () => {
  for (const configured of [undefined, ""]) {
    if (configured === undefined) delete process.env.NEXT_PUBLIC_AEGIS_API_URL;
    else process.env.NEXT_PUBLIC_AEGIS_API_URL = configured;
    assert.equal(getApiUrl(), "http://localhost:8080", `server, ${String(configured)}`);
    assert.equal(inBrowser(), "https://dash.example.com:8080", `browser, ${String(configured)}`);
    delete globalThis.window;
  }
});

test("connect page URLs use /api/v1 and /api when dashboard and gateway share the same origin", () => {
  process.env.NEXT_PUBLIC_AEGIS_API_URL = "https://aegis.aitglobalindia.com/";
  process.env.NEXT_PUBLIC_SITE_URL = "https://aegis.aitglobalindia.com";

  // Server render (before window exists) and browser render on same origin both use /api/v1.
  assert.deepEqual(getConnectUrls(false), {
    rawHost: "https://aegis.aitglobalindia.com/api",
    openaiBaseUrl: "https://aegis.aitglobalindia.com/api/v1",
  });
  globalThis.window = {
    location: {
      origin: "https://aegis.aitglobalindia.com",
      hostname: "aegis.aitglobalindia.com",
      protocol: "https:",
      port: "",
    },
  };
  assert.deepEqual(getConnectUrls(true), {
    rawHost: "https://aegis.aitglobalindia.com/api",
    openaiBaseUrl: "https://aegis.aitglobalindia.com/api/v1",
  });
});

test("connect page URLs use /v1 on separate gateway origin and :8080 fallback when unset", () => {
  process.env.NEXT_PUBLIC_AEGIS_API_URL = "https://api.aegis.example.com";
  process.env.NEXT_PUBLIC_SITE_URL = "https://aegis.example.com";
  assert.deepEqual(getConnectUrls(false), {
    rawHost: "https://api.aegis.example.com",
    openaiBaseUrl: "https://api.aegis.example.com/v1",
  });

  delete process.env.NEXT_PUBLIC_AEGIS_API_URL;
  delete process.env.NEXT_PUBLIC_SITE_URL;
  globalThis.window = {
    location: { hostname: "dash.example.com", protocol: "https:", port: "" },
  };
  assert.deepEqual(getConnectUrls(true), {
    rawHost: "https://dash.example.com:8080",
    openaiBaseUrl: "https://dash.example.com:8080/v1",
  });
});
