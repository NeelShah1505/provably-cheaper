/**
 * Aegis for VS Code — Deskwork Integrated Gateway Manager.
 *
 * Provides instant editor-wide configuration, status monitoring, and one-click
 * connection generators for Continue.dev, Cline, Roo Code, or any OpenAI-compatible client.
 */

import * as vscode from "vscode";

const SECRET_KEY = "aegis.apiKey";
const CONFIG_SECTION = "aegis";
const BASE_URL_SETTING = "baseUrl";
const DEFAULT_GATEWAY_URL = "http://129.121.135.39:8080";

/** The chat model id to suggest in generated config — matches Aegis's own routing model
 * naming convention (`provider/model`), and `auto` tells Aegis's router to pick. */
const SUGGESTED_MODEL = "auto";

let statusBarItem: vscode.StatusBarItem;

export function activate(context: vscode.ExtensionContext): void {
  // Status Bar Integration
  statusBarItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 100);
  statusBarItem.command = "aegis.openManager";
  context.subscriptions.push(statusBarItem);
  updateStatusBar(context);

  context.subscriptions.push(
    vscode.commands.registerCommand("aegis.openManager", () => openManager(context)),
    vscode.commands.registerCommand("aegis.setApiKey", async () => {
      await setApiKey(context);
      updateStatusBar(context);
    }),
    vscode.commands.registerCommand("aegis.clearApiKey", async () => {
      await clearApiKey(context);
      updateStatusBar(context);
    }),
    vscode.commands.registerCommand("aegis.setBaseUrl", async () => {
      await setBaseUrl();
      updateStatusBar(context);
    }),
    vscode.commands.registerCommand("aegis.copyContinueConfig", () =>
      copyContinueConfig(context),
    ),
    vscode.commands.registerCommand("aegis.showConnectionValues", () =>
      showConnectionValues(context),
    ),
    vscode.commands.registerCommand("aegis.openDashboard", () => openDashboard()),
  );
}

export function deactivate(): void {
  // Clean up handled automatically via context.subscriptions
}

async function updateStatusBar(context: vscode.ExtensionContext): Promise<void> {
  const apiKey = await context.secrets.get(SECRET_KEY);
  const baseUrl = getConfiguredBaseUrl();

  if (apiKey && baseUrl) {
    statusBarItem.text = "$(shield) Aegis: Online";
    statusBarItem.tooltip = `Aegis Gateway Active: ${baseUrl}\nClick to open Aegis Gateway Manager`;
    statusBarItem.backgroundColor = undefined;
  } else if (!apiKey) {
    statusBarItem.text = "$(shield) Aegis: Setup Key";
    statusBarItem.tooltip = "Aegis API Key not configured. Click to open Gateway Manager.";
    statusBarItem.backgroundColor = new vscode.ThemeColor("statusBarItem.warningBackground");
  } else {
    statusBarItem.text = "$(shield) Aegis: Set URL";
    statusBarItem.tooltip = "Aegis Gateway URL not configured. Click to open Gateway Manager.";
    statusBarItem.backgroundColor = new vscode.ThemeColor("statusBarItem.warningBackground");
  }
  statusBarItem.show();
}

async function openManager(context: vscode.ExtensionContext): Promise<void> {
  const panel = vscode.window.createWebviewPanel(
    "aegisManager",
    "Aegis Gateway Manager",
    vscode.ViewColumn.One,
    {
      enableScripts: true,
      retainContextWhenHidden: true,
    },
  );

  const initialApiKey = (await context.secrets.get(SECRET_KEY)) ?? "";
  const initialBaseUrl = getConfiguredBaseUrl() ?? DEFAULT_GATEWAY_URL;

  panel.webview.html = getManagerWebviewHtml(initialBaseUrl, initialApiKey);

  panel.webview.onDidReceiveMessage(
    async (message) => {
      switch (message.command) {
        case "saveSettings": {
          const rawUrl = message.baseUrl?.trim() || DEFAULT_GATEWAY_URL;
          const normalized = normalizeBaseUrl(rawUrl);
          await vscode.workspace
            .getConfiguration(CONFIG_SECTION)
            .update(BASE_URL_SETTING, normalized, vscode.ConfigurationTarget.Global);

          if (message.apiKey && message.apiKey.trim()) {
            await context.secrets.store(SECRET_KEY, message.apiKey.trim());
          }
          await updateStatusBar(context);
          vscode.window.showInformationMessage("Aegis connection settings saved successfully.");
          panel.webview.postMessage({ command: "settingsSaved", baseUrl: normalized });
          break;
        }

        case "clearApiKey": {
          await context.secrets.delete(SECRET_KEY);
          await updateStatusBar(context);
          vscode.window.showInformationMessage("Aegis API key cleared.");
          panel.webview.postMessage({ command: "apiKeyCleared" });
          break;
        }

        case "testPing": {
          const targetUrl = normalizeBaseUrl(message.baseUrl?.trim() || DEFAULT_GATEWAY_URL);
          const startTime = Date.now();
          try {
            const controller = new AbortController();
            const timeoutId = setTimeout(() => controller.abort(), 4000);

            const res = await fetch(`${targetUrl}/health`, {
              signal: controller.signal,
            });
            clearTimeout(timeoutId);
            const latency = Date.now() - startTime;

            if (res.ok) {
              panel.webview.postMessage({
                command: "pingResult",
                success: true,
                latency,
                message: `Gateway reachable (${res.status} OK) in ${latency}ms`,
              });
            } else {
              panel.webview.postMessage({
                command: "pingResult",
                success: false,
                latency,
                message: `Gateway returned status ${res.status}`,
              });
            }
          } catch (err: unknown) {
            const latency = Date.now() - startTime;
            panel.webview.postMessage({
              command: "pingResult",
              success: false,
              latency,
              message: `Could not reach ${targetUrl}: ${err instanceof Error ? err.message : "Connection failed"}`,
            });
          }
          break;
        }

        case "copyText": {
          await vscode.env.clipboard.writeText(message.text);
          vscode.window.showInformationMessage(message.notification || "Copied to clipboard.");
          break;
        }

        case "openDashboard": {
          const url = getConfiguredBaseUrl() || DEFAULT_GATEWAY_URL;
          await vscode.env.openExternal(vscode.Uri.parse(url));
          break;
        }
      }
    },
    undefined,
    context.subscriptions,
  );
}

async function setApiKey(context: vscode.ExtensionContext): Promise<void> {
  const key = await vscode.window.showInputBox({
    title: "Aegis API Key",
    prompt:
      "Paste your Aegis API key (starts with aegis_sk_). Stored in VS Code's " +
      "encrypted secret storage — never written to settings.json, never logged.",
    password: true,
    ignoreFocusOut: true,
    validateInput: (value) => {
      if (!value.trim()) {
        return "API key cannot be empty.";
      }
      if (!value.startsWith("aegis_sk_")) {
        return (
          'Aegis API keys start with "aegis_sk_" — double-check you copied the ' +
          "right value from the Aegis dashboard."
        );
      }
      return null;
    },
  });

  if (!key) {
    return;
  }

  await context.secrets.store(SECRET_KEY, key.trim());
  vscode.window.showInformationMessage(
    "Aegis API key stored. You can now use Continue.dev, Cline, or the Aegis Gateway Manager.",
  );
}

async function clearApiKey(context: vscode.ExtensionContext): Promise<void> {
  await context.secrets.delete(SECRET_KEY);
  vscode.window.showInformationMessage("Aegis API key cleared from secret storage.");
}

async function setBaseUrl(): Promise<void> {
  const current = getConfiguredBaseUrl();
  const url = await vscode.window.showInputBox({
    title: "Aegis Gateway URL",
    prompt:
      "The base URL of the Aegis gateway you're connecting to (e.g. http://129.121.135.39:8080 or http://localhost:8080).",
    value: current ?? DEFAULT_GATEWAY_URL,
    placeHolder: DEFAULT_GATEWAY_URL,
    ignoreFocusOut: true,
    validateInput: (value) => {
      if (!value.trim()) {
        return "Gateway URL cannot be empty.";
      }
      try {
        const parsed = new URL(value.trim());
        if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
          return "URL must start with http:// or https://";
        }
      } catch {
        return "That doesn't look like a valid URL.";
      }
      return null;
    },
  });

  if (!url) {
    return;
  }

  await vscode.workspace
    .getConfiguration(CONFIG_SECTION)
    .update(BASE_URL_SETTING, normalizeBaseUrl(url.trim()), vscode.ConfigurationTarget.Global);
  vscode.window.showInformationMessage(`Aegis gateway URL set to ${normalizeBaseUrl(url.trim())}`);
}

function normalizeBaseUrl(raw: string): string {
  let url = raw.trim().replace(/\/+$/, "").replace(/\/v1$/, "").replace(/\/+$/, "");
  if (url === "http://129.121.135.39:3000") url = "http://129.121.135.39:8080";
  else if (url === "http://localhost:3000") url = "http://localhost:8080";
  return url;
}

function getConfiguredBaseUrl(): string | undefined {
  return vscode.workspace.getConfiguration(CONFIG_SECTION).get<string>(BASE_URL_SETTING);
}

interface ConnectionValues {
  apiKey: string;
  apiBase: string;
}

async function requireConnectionValues(
  context: vscode.ExtensionContext,
): Promise<ConnectionValues | undefined> {
  const apiKey = await context.secrets.get(SECRET_KEY);
  if (!apiKey) {
    const choice = await vscode.window.showWarningMessage(
      "No Aegis API key stored yet.",
      "Open Gateway Manager",
    );
    if (choice === "Open Gateway Manager") {
      await openManager(context);
    }
    return undefined;
  }

  const baseUrl = getConfiguredBaseUrl() || DEFAULT_GATEWAY_URL;
  return { apiKey, apiBase: `${baseUrl}/v1` };
}

function buildContinueConfigSnippet(values: ConnectionValues): string {
  return [
    "# Paste this into ~/.continue/config.yaml, under the top-level `models:` list.",
    "# If Continue already has other models configured, add this as one more entry.",
    "models:",
    "  - name: Aegis (auto-routed)",
    "    provider: openai",
    `    model: ${SUGGESTED_MODEL}`,
    `    apiBase: ${values.apiBase}`,
    `    apiKey: ${values.apiKey}`,
    "    roles:",
    "      - chat",
    "      - edit",
    "      - apply",
  ].join("\n");
}

async function copyContinueConfig(context: vscode.ExtensionContext): Promise<void> {
  const values = await requireConnectionValues(context);
  if (!values) return;

  const snippet = buildContinueConfigSnippet(values);
  await vscode.env.clipboard.writeText(snippet);
  vscode.window.showInformationMessage(
    "Continue.dev configuration copied to clipboard! Paste into ~/.continue/config.yaml.",
  );
}

async function showConnectionValues(context: vscode.ExtensionContext): Promise<void> {
  const values = await requireConnectionValues(context);
  if (!values) return;

  const message =
    `Provider: OpenAI Compatible\nBase URL: ${values.apiBase}\n` +
    `API Key: ${values.apiKey}\nModel: ${SUGGESTED_MODEL}`;

  const choice = await vscode.window.showInformationMessage(
    "Enter these into your assistant's settings (e.g. Cline: gear icon → API Provider → " +
      '"OpenAI Compatible").',
    { modal: true, detail: message },
    "Copy All",
  );

  if (choice === "Copy All") {
    await vscode.env.clipboard.writeText(message);
  }
}

async function openDashboard(): Promise<void> {
  const baseUrl = getConfiguredBaseUrl() || DEFAULT_GATEWAY_URL;
  await vscode.env.openExternal(vscode.Uri.parse(baseUrl));
}

/**
 * Generate the Deskwork-styled Webview UI for the Gateway Manager.
 */
function getManagerWebviewHtml(baseUrl: string, apiKey: string): string {
  const apiBase = `${baseUrl}/v1`;
  const continueSnippet = [
    "models:",
    "  - name: Aegis (auto-routed)",
    "    provider: openai",
    `    model: ${SUGGESTED_MODEL}`,
    `    apiBase: ${apiBase}`,
    `    apiKey: ${apiKey || "YOUR_AEGIS_API_KEY"}`,
    "    roles:",
    "      - chat",
    "      - edit",
    "      - apply",
  ].join("\n");

  const clineSnippet = [
    `Provider: OpenAI Compatible`,
    `Base URL: ${apiBase}`,
    `API Key:  ${apiKey || "YOUR_AEGIS_API_KEY"}`,
    `Model ID: ${SUGGESTED_MODEL}`,
  ].join("\n");

  return /* html */ `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>Aegis Gateway Manager</title>
  <style>
    :root {
      --bg-desk: #EAE3D3;
      --bg-paper: #FBF8F1;
      --bg-raised: #F3EEDF;
      --color-ink: #211C14;
      --color-muted: #55492F;
      --color-muted-light: #8A7C5C;
      --color-line: #DCCFAC;
      --color-line-dark: #211C14;
      --color-accent: #A8341E;
      --color-accent-dark: #822712;
      --color-positive: #3F6B34;
      --color-positive-bg: #DCE6CC;
      --color-positive-border: #B7CCA0;
      --color-amber: #93630F;
      --color-amber-bg: #F1E0B4;
      --shadow-hard: 2px 2px 0 0 #211C14;
      --shadow-hard-lg: 3px 3px 0 0 #211C14;
    }

    * { box-sizing: border-box; margin: 0; padding: 0; }

    body {
      background-color: var(--bg-desk);
      background-image:
        radial-gradient(900px 420px at 85% -8%, rgba(168, 52, 30, 0.08), transparent 60%),
        radial-gradient(700px 360px at -8% 108%, rgba(220, 207, 172, 0.5), transparent 60%);
      color: var(--color-ink);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Space Grotesk", sans-serif;
      font-size: 13px;
      line-height: 1.5;
      padding: 24px;
      max-width: 780px;
      margin: 0 auto;
    }

    /* Header */
    .header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      margin-bottom: 24px;
      padding-bottom: 16px;
      border-bottom: 2px solid var(--color-line-dark);
    }

    .brand {
      display: flex;
      align-items: center;
      gap: 12px;
    }

    .logo-svg {
      width: 36px;
      height: 36px;
      filter: drop-shadow(1px 1px 0 var(--color-line-dark));
    }

    .brand-title {
      font-family: "Spectral", Georgia, "Times New Roman", serif;
      font-size: 24px;
      font-weight: 700;
      letter-spacing: -0.02em;
      color: var(--color-ink);
      line-height: 1.1;
    }

    .brand-subtitle {
      font-size: 11px;
      font-weight: 700;
      text-transform: uppercase;
      letter-spacing: 0.1em;
      color: var(--color-accent);
    }

    .status-badge {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      font-family: "JetBrains Mono", Consolas, monospace;
      font-size: 11px;
      font-weight: 700;
      padding: 4px 10px;
      border-radius: 4px;
      border: 1.5px solid var(--color-line-dark);
      background: var(--bg-paper);
      box-shadow: var(--shadow-hard);
    }

    .badge-dot {
      width: 8px;
      height: 8px;
      border-radius: 50%;
      border: 1px solid var(--color-line-dark);
      background-color: var(--color-positive);
    }

    /* Cards */
    .card {
      background: var(--bg-paper);
      border: 1.5px solid var(--color-line-dark);
      border-radius: 8px;
      box-shadow: var(--shadow-hard);
      padding: 18px 20px;
      margin-bottom: 20px;
    }

    .card-title {
      font-family: "Spectral", Georgia, serif;
      font-size: 17px;
      font-weight: 700;
      color: var(--color-ink);
      margin-bottom: 4px;
    }

    .card-desc {
      font-size: 12px;
      color: var(--color-muted);
      margin-bottom: 16px;
    }

    /* Form Fields */
    .form-group {
      margin-bottom: 14px;
    }

    .label {
      display: block;
      font-size: 11px;
      font-weight: 700;
      text-transform: uppercase;
      letter-spacing: 0.05em;
      color: var(--color-muted);
      margin-bottom: 6px;
    }

    .input-row {
      display: flex;
      gap: 8px;
    }

    .input {
      flex: 1;
      background: #FFFFFF;
      color: var(--color-ink);
      font-family: "JetBrains Mono", Consolas, monospace;
      font-size: 12.5px;
      padding: 8px 12px;
      border: 1.5px solid var(--color-line-dark);
      border-radius: 6px;
      box-shadow: 1.5px 1.5px 0 0 rgba(33, 28, 20, 0.15);
      outline: none;
    }

    .input:focus {
      border-color: var(--color-accent);
      box-shadow: var(--shadow-hard);
    }

    .btn {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      gap: 6px;
      font-family: inherit;
      font-size: 12px;
      font-weight: 700;
      padding: 8px 14px;
      border-radius: 6px;
      border: 1.5px solid var(--color-line-dark);
      box-shadow: var(--shadow-hard);
      cursor: pointer;
      transition: all 0.08s ease-in-out;
      user-select: none;
    }

    .btn:active {
      transform: translate(1.5px, 1.5px);
      box-shadow: 0.5px 0.5px 0 0 var(--color-line-dark);
    }

    .btn-primary {
      background: var(--color-accent);
      color: #FFFFFF;
    }
    .btn-primary:hover {
      background: var(--color-accent-dark);
    }

    .btn-secondary {
      background: var(--bg-paper);
      color: var(--color-ink);
    }
    .btn-secondary:hover {
      background: var(--bg-raised);
    }

    .btn-sm {
      padding: 4px 8px;
      font-size: 11px;
    }

    .presets {
      display: flex;
      gap: 6px;
      margin-top: 6px;
    }

    .preset-chip {
      background: var(--bg-raised);
      border: 1px solid var(--color-line);
      border-radius: 4px;
      font-size: 10.5px;
      font-weight: 600;
      color: var(--color-muted);
      padding: 3px 8px;
      cursor: pointer;
    }
    .preset-chip:hover {
      border-color: var(--color-line-dark);
      color: var(--color-ink);
    }

    /* Feedback Box */
    .feedback-box {
      margin-top: 10px;
      padding: 8px 12px;
      border-radius: 6px;
      border: 1.5px solid var(--color-line-dark);
      font-family: "JetBrains Mono", Consolas, monospace;
      font-size: 11.5px;
      display: none;
    }
    .feedback-success {
      background: var(--color-positive-bg);
      color: var(--color-positive);
      border-color: var(--color-positive-border);
      display: block;
    }
    .feedback-error {
      background: #F7DDD7;
      color: var(--color-accent);
      display: block;
    }

    /* Integrations Code Snippets */
    .tabs {
      display: flex;
      gap: 4px;
      border-bottom: 1.5px solid var(--color-line-dark);
      margin-bottom: 12px;
    }

    .tab-btn {
      background: var(--bg-raised);
      border: 1.5px solid var(--color-line);
      border-bottom: none;
      border-radius: 6px 6px 0 0;
      padding: 6px 14px;
      font-size: 12px;
      font-weight: 700;
      color: var(--color-muted);
      cursor: pointer;
    }

    .tab-btn.active {
      background: var(--bg-paper);
      color: var(--color-ink);
      border-color: var(--color-line-dark);
      border-bottom: 2px solid var(--bg-paper);
      margin-bottom: -2px;
    }

    .code-block {
      background: var(--bg-raised);
      border: 1.5px solid var(--color-line-dark);
      border-radius: 6px;
      padding: 12px;
      font-family: "JetBrains Mono", Consolas, monospace;
      font-size: 11.5px;
      line-height: 1.5;
      color: var(--color-ink);
      position: relative;
      overflow-x: auto;
      white-space: pre;
    }

    .copy-corner-btn {
      position: absolute;
      top: 8px;
      right: 8px;
    }

    .footer {
      display: flex;
      justify-content: space-between;
      align-items: center;
      margin-top: 24px;
      padding-top: 14px;
      border-top: 1.5px solid var(--color-line);
      font-size: 11px;
      color: var(--color-muted-light);
    }
  </style>
</head>
<body>

  <!-- Header -->
  <header class="header">
    <div class="brand">
      <svg class="logo-svg" viewBox="0 0 32 32" fill="none" xmlns="http://www.w3.org/2000/svg">
        <defs>
          <linearGradient id="aegis-facet-left" x1="6" y1="5" x2="16" y2="28" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stop-color="#A8341E" />
            <stop offset="100%" stop-color="#822712" />
          </linearGradient>
          <linearGradient id="aegis-facet-right" x1="26" y1="5" x2="16" y2="28" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stop-color="#211C14" />
            <stop offset="100%" stop-color="#55492F" />
          </linearGradient>
          <linearGradient id="aegis-core-glow" x1="16" y1="8" x2="16" y2="24" gradientUnits="userSpaceOnUse">
            <stop offset="0%" stop-color="#A07A1E" />
            <stop offset="100%" stop-color="#A8341E" />
          </linearGradient>
        </defs>
        <path d="M16 2.5L5 6.5V14C5 21.2 9.7 27.8 16 30C22.3 27.8 27 21.2 27 14V6.5L16 2.5Z" stroke="#211C14" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
        <path d="M16 4.8L7.2 8.2V13.8C7.2 19.6 10.9 24.8 16 26.8V16L16 4.8Z" fill="url(#aegis-facet-left)" fill-opacity="0.9"/>
        <path d="M16 4.8L24.8 8.2V13.8C24.8 19.6 21.1 24.8 16 26.8V16L16 4.8Z" fill="url(#aegis-facet-right)" fill-opacity="0.85"/>
        <path d="M16 8.5L20.8 14.8L16 23.2L11.2 14.8L16 8.5Z" fill="#FBF8F1" stroke="#211C14" stroke-width="1.5" stroke-linejoin="round"/>
        <path d="M16 11.2L18.8 15L16 19.8L13.2 15L16 11.2Z" fill="url(#aegis-core-glow)"/>
        <circle cx="16" cy="15" r="1.25" fill="#FBF8F1"/>
      </svg>
      <div>
        <h1 class="brand-title">Aegis</h1>
        <div class="brand-subtitle">Gateway Manager</div>
      </div>
    </div>
    <div class="status-badge" id="status-badge">
      <span class="badge-dot" id="badge-dot"></span>
      <span id="badge-text">${apiKey ? "Configured" : "Needs API Key"}</span>
    </div>
  </header>

  <!-- Card 1: Connection Settings -->
  <section class="card">
    <h2 class="card-title">Gateway Connection</h2>
    <p class="card-desc">Target Aegis instance URL and your tenant authentication key.</p>

    <div class="form-group">
      <label class="label" for="gateway-url">Gateway URL</label>
      <div class="input-row">
        <input type="text" id="gateway-url" class="input" value="${baseUrl}" placeholder="${DEFAULT_GATEWAY_URL}">
        <button class="btn btn-secondary" id="btn-ping">Test Ping</button>
      </div>
      <div class="presets">
        <span class="preset-chip" onclick="setPresetUrl('${DEFAULT_GATEWAY_URL}')">Live VPS Gateway (:8080)</span>
        <span class="preset-chip" onclick="setPresetUrl('http://localhost:8080')">Localhost (:8080)</span>
      </div>
      <div id="ping-feedback" class="feedback-box"></div>
    </div>

    <div class="form-group">
      <label class="label" for="api-key">Aegis API Key</label>
      <div class="input-row">
        <input type="password" id="api-key" class="input" value="${apiKey}" placeholder="aegis_sk_...">
        <button class="btn btn-secondary" id="btn-toggle-key">Show</button>
        <button class="btn btn-secondary" id="btn-clear-key">Clear</button>
      </div>
    </div>

    <div style="margin-top: 16px; display: flex; gap: 8px;">
      <button class="btn btn-primary" id="btn-save">Save Connection</button>
      <button class="btn btn-secondary" id="btn-dashboard">Open Web Dashboard</button>
    </div>
  </section>

  <!-- Card 2: Assistant 1-Click Configurations -->
  <section class="card">
    <h2 class="card-title">Assistant Integrations</h2>
    <p class="card-desc">Point your preferred editor assistant directly through Aegis for automatic model routing, semantic caching, and token compression.</p>

    <div class="tabs">
      <button class="tab-btn active" id="tab-continue-btn" onclick="showTab('continue')">Continue.dev</button>
      <button class="tab-btn" id="tab-cline-btn" onclick="showTab('cline')">Cline / Roo Code</button>
    </div>

    <!-- Continue.dev Tab -->
    <div id="tab-continue">
      <p style="font-size: 11.5px; color: var(--color-muted); margin-bottom: 8px;">
        Add this block under <code style="font-family: monospace; font-weight: bold;">models:</code> in <code style="font-family: monospace;">~/.continue/config.yaml</code>:
      </p>
      <div class="code-block">
        <button class="btn btn-secondary btn-sm copy-corner-btn" id="btn-copy-continue">Copy YAML</button>
        <code id="continue-code">${continueSnippet}</code>
      </div>
    </div>

    <!-- Cline Tab -->
    <div id="tab-cline" style="display: none;">
      <p style="font-size: 11.5px; color: var(--color-muted); margin-bottom: 8px;">
        In Cline Settings (Gear icon → API Provider → select <strong>OpenAI Compatible</strong>):
      </p>
      <div class="code-block">
        <button class="btn btn-secondary btn-sm copy-corner-btn" id="btn-copy-cline">Copy All</button>
        <code id="cline-code">${clineSnippet}</code>
      </div>
    </div>
  </section>

  <!-- Footer -->
  <footer class="footer">
    <span>Aegis Gateway VS Code Integration · Deskwork Edition</span>
    <span>Auto-routing model: <strong>auto</strong></span>
  </footer>

  <script>
    const vscode = acquireVsCodeApi();

    const urlInput = document.getElementById("gateway-url");
    const keyInput = document.getElementById("api-key");
    const pingFeedback = document.getElementById("ping-feedback");

    function setPresetUrl(url) {
      urlInput.value = url;
      updateSnippets();
    }

    function updateSnippets() {
      const base = urlInput.value.replace(/\\/+$/, "").replace(/\\/v1$/, "") || "${DEFAULT_GATEWAY_URL}";
      const key = keyInput.value || "YOUR_AEGIS_API_KEY";
      const apiBase = base + "/v1";

      const continueYaml = "models:\\n" +
        "  - name: Aegis (auto-routed)\\n" +
        "    provider: openai\\n" +
        "    model: auto\\n" +
        "    apiBase: " + apiBase + "\\n" +
        "    apiKey: " + key + "\\n" +
        "    roles:\\n" +
        "      - chat\\n" +
        "      - edit\\n" +
        "      - apply";

      const clineText = "Provider: OpenAI Compatible\\n" +
        "Base URL: " + apiBase + "\\n" +
        "API Key:  " + key + "\\n" +
        "Model ID: auto";

      document.getElementById("continue-code").textContent = continueYaml;
      document.getElementById("cline-code").textContent = clineText;
    }

    urlInput.addEventListener("input", updateSnippets);
    keyInput.addEventListener("input", updateSnippets);

    // Toggle Key Visibility
    document.getElementById("btn-toggle-key").addEventListener("click", () => {
      if (keyInput.type === "password") {
        keyInput.type = "text";
        document.getElementById("btn-toggle-key").textContent = "Hide";
      } else {
        keyInput.type = "password";
        document.getElementById("btn-toggle-key").textContent = "Show";
      }
    });

    // Clear Key
    document.getElementById("btn-clear-key").addEventListener("click", () => {
      keyInput.value = "";
      updateSnippets();
      vscode.postMessage({ command: "clearApiKey" });
    });

    // Save Settings
    document.getElementById("btn-save").addEventListener("click", () => {
      vscode.postMessage({
        command: "saveSettings",
        baseUrl: urlInput.value,
        apiKey: keyInput.value,
      });
    });

    // Test Ping
    document.getElementById("btn-ping").addEventListener("click", () => {
      pingFeedback.className = "feedback-box";
      pingFeedback.style.display = "block";
      pingFeedback.textContent = "Pinging gateway...";
      vscode.postMessage({
        command: "testPing",
        baseUrl: urlInput.value,
      });
    });

    // Open Dashboard
    document.getElementById("btn-dashboard").addEventListener("click", () => {
      vscode.postMessage({ command: "openDashboard" });
    });

    // Copy Snippets
    document.getElementById("btn-copy-continue").addEventListener("click", () => {
      vscode.postMessage({
        command: "copyText",
        text: document.getElementById("continue-code").textContent,
        notification: "Continue.dev YAML copied to clipboard.",
      });
    });

    document.getElementById("btn-copy-cline").addEventListener("click", () => {
      vscode.postMessage({
        command: "copyText",
        text: document.getElementById("cline-code").textContent,
        notification: "Cline configuration values copied to clipboard.",
      });
    });

    // Tab Switching
    function showTab(tab) {
      if (tab === "continue") {
        document.getElementById("tab-continue").style.display = "block";
        document.getElementById("tab-cline").style.display = "none";
        document.getElementById("tab-continue-btn").classList.add("active");
        document.getElementById("tab-cline-btn").classList.remove("active");
      } else {
        document.getElementById("tab-continue").style.display = "none";
        document.getElementById("tab-cline").style.display = "block";
        document.getElementById("tab-cline-btn").classList.add("active");
        document.getElementById("tab-continue-btn").classList.remove("active");
      }
    }

    // Handle messages from Extension
    window.addEventListener("message", (event) => {
      const msg = event.data;
      if (msg.command === "pingResult") {
        if (msg.success) {
          pingFeedback.className = "feedback-box feedback-success";
          pingFeedback.textContent = "[OK] " + msg.message;
        } else {
          pingFeedback.className = "feedback-box feedback-error";
          pingFeedback.textContent = "[FAIL] " + msg.message;
        }
      } else if (msg.command === "settingsSaved") {
        document.getElementById("badge-text").textContent = "Configured";
        document.getElementById("badge-dot").style.backgroundColor = "var(--color-positive)";
      } else if (msg.command === "apiKeyCleared") {
        document.getElementById("badge-text").textContent = "Needs API Key";
        document.getElementById("badge-dot").style.backgroundColor = "var(--color-amber)";
      }
    });
  </script>
</body>
</html>`;
}
