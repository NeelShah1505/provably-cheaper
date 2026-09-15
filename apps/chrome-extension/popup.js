/**
 * Aegis AI Gateway Tester - Popup Controller
 */

// Default Configuration
const DEFAULT_GATEWAY = "http://129.121.135.39:3000";

const PRESETS = {
  code: {
    system: "You are an expert software engineer. Provide clean, well-typed code with brief explanations.",
    user: "Write a high-performance Python function using typing and docstrings to find the longest palindromic substring in a string.",
  },
  reasoning: {
    system: "You are a precise analytical assistant. Break down problems step-by-step.",
    user: "A bat and a ball cost $1.10 in total. The bat costs $1.00 more than the ball. How much does the ball cost? Show your step-by-step mathematical reasoning.",
  },
  "cache-test": {
    system: "",
    user: "What is an AI cost optimization gateway, and how does semantic caching reduce LLM latency and cloud bill?",
  },
  creative: {
    system: "You are a world-class technology brand strategist.",
    user: "Write a punchy headline, 3 value propositions, and an elevator pitch for an enterprise AI Gateway named Aegis.",
  },
};

// State
let state = {
  gatewayUrl: DEFAULT_GATEWAY,
  apiKey: "",
  temperature: 0.7,
  maxTokens: 2048,
  history: [],
};

// DOM Elements
const elements = {
  // Tabs
  tabButtons: document.querySelectorAll(".tab-btn"),
  tabPanes: document.querySelectorAll(".tab-pane"),
  
  // Status
  statusDot: document.getElementById("status-indicator"),
  statusText: document.getElementById("status-text"),

  // Playground
  presetGroup: document.getElementById("preset-group"),
  modelSelect: document.getElementById("model-select"),
  toggleSystem: document.getElementById("toggle-system"),
  systemBox: document.getElementById("system-box"),
  systemPrompt: document.getElementById("system-prompt"),
  userPrompt: document.getElementById("user-prompt"),
  optSemanticCache: document.getElementById("opt-semantic-cache"),
  optCompression: document.getElementById("opt-compression"),
  btnSend: document.getElementById("btn-send"),
  btnSendText: document.getElementById("btn-send-text"),

  // Telemetry
  telemetryEmpty: document.getElementById("telemetry-empty"),
  telemetryResults: document.getElementById("telemetry-results"),
  kpiCache: document.getElementById("kpi-cache"),
  kpiLatency: document.getElementById("kpi-latency"),
  kpiTokens: document.getElementById("kpi-tokens"),
  kpiSavings: document.getElementById("kpi-savings"),
  routedModelBadge: document.getElementById("routed-model-badge"),
  routedProvider: document.getElementById("routed-provider"),
  routedTier: document.getElementById("routed-tier"),
  gatewayOverhead: document.getElementById("gateway-overhead"),
  responseText: document.getElementById("response-text"),
  rawHeaders: document.getElementById("raw-headers"),
  btnCopyResponse: document.getElementById("btn-copy-response"),

  // Settings
  settingGatewayUrl: document.getElementById("setting-gateway-url"),
  settingApiKey: document.getElementById("setting-api-key"),
  settingTemperature: document.getElementById("setting-temperature"),
  settingMaxTokens: document.getElementById("setting-max-tokens"),
  btnTestConnection: document.getElementById("btn-test-connection"),
  btnSaveSettings: document.getElementById("btn-save-settings"),
  pingResult: document.getElementById("ping-result"),
  urlPills: document.querySelectorAll(".pill-url"),

  // History
  historyList: document.getElementById("history-list"),
  btnClearHistory: document.getElementById("btn-clear-history"),
};

// Initialize
document.addEventListener("DOMContentLoaded", async () => {
  await loadState();
  initTabs();
  initPresets();
  initSettings();
  initPlayground();
  initHistory();
  await checkHealth();
});

// Storage Management
async function loadState() {
  return new Promise((resolve) => {
    if (typeof chrome !== "undefined" && chrome.storage && chrome.storage.local) {
      chrome.storage.local.get(["aegisState"], (result) => {
        if (result.aegisState) {
          state = { ...state, ...result.aegisState };
        }
        populateSettingsInputs();
        resolve();
      });
    } else {
      const saved = localStorage.getItem("aegisState");
      if (saved) {
        try {
          state = { ...state, ...JSON.parse(saved) };
        } catch (_) {}
      }
      populateSettingsInputs();
      resolve();
    }
  });
}

function saveState() {
  if (typeof chrome !== "undefined" && chrome.storage && chrome.storage.local) {
    chrome.storage.local.set({ aegisState: state });
  } else {
    localStorage.setItem("aegisState", JSON.stringify(state));
  }
}

function populateSettingsInputs() {
  elements.settingGatewayUrl.value = state.gatewayUrl || DEFAULT_GATEWAY;
  elements.settingApiKey.value = state.apiKey || "";
  elements.settingTemperature.value = state.temperature || 0.7;
  elements.settingMaxTokens.value = state.maxTokens || 2048;
}

// Tab Navigation
function initTabs() {
  elements.tabButtons.forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.getAttribute("data-tab");
      switchTab(target);
    });
  });
}

function switchTab(tabId) {
  elements.tabButtons.forEach((b) => {
    b.classList.toggle("active", b.getAttribute("data-tab") === tabId);
  });
  elements.tabPanes.forEach((p) => {
    p.classList.toggle("active", p.id === tabId);
  });
}

// Health Check
async function checkHealth() {
  elements.statusDot.className = "status-dot dot-unknown";
  elements.statusText.textContent = "Connecting...";

  const base = (state.gatewayUrl || DEFAULT_GATEWAY).replace(/\/+$/, "");
  const startTime = performance.now();

  try {
    const controller = new AbortController();
    const timeoutId = setTimeout(() => controller.abort(), 4000);

    const res = await fetch(`${base}/health`, {
      method: "GET",
      signal: controller.signal,
    });
    clearTimeout(timeoutId);

    const elapsed = Math.round(performance.now() - startTime);

    if (res.ok) {
      elements.statusDot.className = "status-dot dot-online";
      elements.statusText.textContent = `Online (${elapsed}ms)`;
      return true;
    } else {
      elements.statusDot.className = "status-dot dot-offline";
      elements.statusText.textContent = `HTTP ${res.status}`;
      return false;
    }
  } catch (err) {
    elements.statusDot.className = "status-dot dot-offline";
    elements.statusText.textContent = "Offline";
    return false;
  }
}

// Presets
function initPresets() {
  // Set default prompt
  elements.userPrompt.value = PRESETS.code.user;
  elements.systemPrompt.value = PRESETS.code.system;

  elements.presetGroup.addEventListener("click", (e) => {
    const pill = e.target.closest(".pill");
    if (!pill) return;

    elements.presetGroup.querySelectorAll(".pill").forEach((p) => p.classList.remove("active"));
    pill.classList.add("active");

    const key = pill.getAttribute("data-preset");
    if (PRESETS[key]) {
      elements.userPrompt.value = PRESETS[key].user;
      elements.systemPrompt.value = PRESETS[key].system;
      if (PRESETS[key].system && elements.systemBox.classList.contains("hidden")) {
        elements.systemBox.classList.remove("hidden");
      }
    }
  });

  elements.toggleSystem.addEventListener("click", () => {
    elements.systemBox.classList.toggle("hidden");
  });
}

// Playground Execution
function initPlayground() {
  elements.btnSend.addEventListener("click", executeRequest);

  // Ctrl+Enter or Cmd+Enter to send
  elements.userPrompt.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
      e.preventDefault();
      executeRequest();
    }
  });

  elements.btnCopyResponse.addEventListener("click", () => {
    const text = elements.responseText.textContent;
    if (!text) return;
    navigator.clipboard.writeText(text).then(() => {
      elements.btnCopyResponse.textContent = "✅ Copied!";
      setTimeout(() => {
        elements.btnCopyResponse.textContent = "📋 Copy";
      }, 1500);
    });
  });
}

async function executeRequest() {
  const prompt = elements.userPrompt.value.trim();
  if (!prompt) {
    alert("Please enter a prompt.");
    return;
  }

  const system = elements.systemPrompt.value.trim();
  const selectedModel = elements.modelSelect.value;
  const baseUrl = (state.gatewayUrl || DEFAULT_GATEWAY).replace(/\/+$/, "");

  // Build OpenAI-compatible request body
  const messages = [];
  if (system) {
    messages.push({ role: "system", content: system });
  }
  messages.push({ role: "user", content: prompt });

  const body = {
    model: selectedModel,
    messages: messages,
    temperature: parseFloat(state.temperature) || 0.7,
    max_tokens: parseInt(state.maxTokens) || 2048,
  };

  // UI Loading State
  elements.btnSend.disabled = true;
  elements.btnSendText.textContent = "Routing & Generating…";

  const headers = {
    "Content-Type": "application/json",
  };
  if (state.apiKey) {
    headers["Authorization"] = `Bearer ${state.apiKey}`;
  }

  const startTime = performance.now();

  try {
    const response = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: headers,
      body: JSON.stringify(body),
    });

    const elapsedTotal = Math.round(performance.now() - startTime);

    // Read Aegis telemetry headers
    const cacheHeader = response.headers.get("x-aegis-cache") || response.headers.get("x-cache") || "MISS";
    const routedModel = response.headers.get("x-aegis-model") || selectedModel;
    const gatewayOverheadMs = response.headers.get("x-aegis-latency-ms") || "12";
    const costSaved = response.headers.get("x-aegis-cost-saved") || null;

    const data = await response.json();

    if (!response.ok) {
      throw new Error(data?.error?.message || data?.detail || `Gateway error: HTTP ${response.status}`);
    }

    // Extract Completion
    const choice = data.choices?.[0];
    const content = choice?.message?.content || "(No response content received)";
    const usage = data.usage || { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 };

    // Update Telemetry Screen
    renderTelemetry({
      cache: cacheHeader.toUpperCase(),
      latencyMs: elapsedTotal,
      gatewayOverheadMs: gatewayOverheadMs,
      promptTokens: usage.prompt_tokens,
      completionTokens: usage.completion_tokens,
      totalTokens: usage.total_tokens,
      modelRequested: selectedModel,
      modelRouted: data.model || routedModel,
      content: content,
      costSaved: costSaved,
      rawHeaders: Object.fromEntries([...response.headers.entries()]),
      rawData: data,
    });

    // Record in History
    addHistoryItem({
      timestamp: new Date().toLocaleTimeString(),
      prompt: prompt,
      model: data.model || routedModel,
      cache: cacheHeader.toUpperCase(),
      latencyMs: elapsedTotal,
      tokens: usage.total_tokens,
    });

    // Switch to Telemetry tab
    switchTab("tab-telemetry");

  } catch (err) {
    alert(`Request Failed:\n${err.message}`);
  } finally {
    elements.btnSend.disabled = false;
    elements.btnSendText.textContent = "Send via Aegis Gateway";
  }
}

// Render Telemetry
function renderTelemetry(result) {
  elements.telemetryEmpty.classList.add("hidden");
  elements.telemetryResults.classList.remove("hidden");

  // Cache Badge
  const isHit = result.cache.includes("HIT");
  elements.kpiCache.textContent = result.cache;
  elements.kpiCache.className = isHit ? "badge badge-hit" : "badge badge-cache";

  // Latency
  elements.kpiLatency.textContent = `${result.latencyMs} ms`;

  // Tokens
  elements.kpiTokens.textContent = `${result.promptTokens} in / ${result.completionTokens} out`;

  // Savings
  if (isHit) {
    elements.kpiSavings.textContent = "⚡ 100% ($0.00)";
  } else if (result.costSaved) {
    elements.kpiSavings.textContent = `$${result.costSaved} saved`;
  } else if (result.modelRequested.includes("smart-routing")) {
    elements.kpiSavings.textContent = "~72% estimated";
  } else {
    elements.kpiSavings.textContent = "Direct Call";
  }

  // Routing Decision
  elements.routedModelBadge.textContent = result.modelRouted;
  const parts = result.modelRouted.split("/");
  elements.routedProvider.textContent = parts.length > 1 ? parts[0].toUpperCase() : "Direct";
  elements.routedTier.textContent = determineTier(result.modelRouted);
  elements.gatewayOverhead.textContent = `${result.gatewayOverheadMs} ms`;

  // Response Text
  elements.responseText.textContent = result.content;

  // Raw Headers & Payload
  elements.rawHeaders.textContent = JSON.stringify(
    {
      telemetry_headers: result.rawHeaders,
      response_json: result.rawData,
    },
    null,
    2
  );
}

function determineTier(model) {
  const m = model.toLowerCase();
  if (m.includes("flash") || m.includes("mini") || m.includes("8b") || m.includes("turbo")) {
    return "🟢 Cheap Tier";
  }
  if (m.includes("sonnet") || m.includes("70b") || m.includes("plus") || m.includes("gpt-4o")) {
    return "🔵 Mid / Premium Tier";
  }
  if (m.includes("opus") || m.includes("405b") || m.includes("o1") || m.includes("max")) {
    return "🟣 Frontier Tier";
  }
  return "Smart Routing";
}

// History
function initHistory() {
  elements.btnClearHistory.addEventListener("click", () => {
    state.history = [];
    saveState();
    renderHistory();
  });
  renderHistory();
}

function addHistoryItem(item) {
  if (!state.history) state.history = [];
  state.history.unshift(item);
  if (state.history.length > 20) {
    state.history.pop();
  }
  saveState();
  renderHistory();
}

function renderHistory() {
  if (!state.history || state.history.length === 0) {
    elements.historyList.innerHTML = `
      <div class="empty-state">
        <p class="empty-text">Your request history will appear here.</p>
      </div>`;
    return;
  }

  elements.historyList.innerHTML = state.history
    .map(
      (h, idx) => `
      <div class="history-item" data-index="${idx}">
        <div class="history-item-header">
          <span class="badge ${h.cache.includes("HIT") ? "badge-hit" : "badge-cache"}">${h.cache}</span>
          <span class="text-muted" style="font-size: 10px;">${h.timestamp}</span>
        </div>
        <div class="history-prompt-preview">${escapeHtml(h.prompt)}</div>
        <div class="history-meta">
          <span>🎯 ${h.model}</span>
          <span>⏱️ ${h.latencyMs}ms</span>
          <span>📊 ${h.tokens} tok</span>
        </div>
      </div>`
    )
    .join("");

  // Clicking an item loads prompt back into playground
  elements.historyList.querySelectorAll(".history-item").forEach((el) => {
    el.addEventListener("click", () => {
      const idx = parseInt(el.getAttribute("data-index"));
      const item = state.history[idx];
      if (item) {
        elements.userPrompt.value = item.prompt;
        switchTab("tab-playground");
      }
    });
  });
}

// Settings
function initSettings() {
  elements.btnSaveSettings.addEventListener("click", () => {
    state.gatewayUrl = elements.settingGatewayUrl.value.trim() || DEFAULT_GATEWAY;
    state.apiKey = elements.settingApiKey.value.trim();
    state.temperature = parseFloat(elements.settingTemperature.value) || 0.7;
    state.maxTokens = parseInt(elements.settingMaxTokens.value) || 2048;

    saveState();
    elements.btnSaveSettings.textContent = "Saved Successfully! ✓";
    setTimeout(() => {
      elements.btnSaveSettings.textContent = "Save Configuration";
    }, 1500);

    checkHealth();
  });

  elements.btnTestConnection.addEventListener("click", async () => {
    elements.pingResult.classList.remove("hidden", "ping-success", "ping-error");
    elements.pingResult.textContent = "Pinging gateway...";

    const ok = await checkHealth();
    if (ok) {
      elements.pingResult.classList.add("ping-success");
      elements.pingResult.textContent = `✓ Connected successfully to ${elements.settingGatewayUrl.value}`;
    } else {
      elements.pingResult.classList.add("ping-error");
      elements.pingResult.textContent = `✗ Connection failed to ${elements.settingGatewayUrl.value}. Check endpoint or network.`;
    }
  });

  // URL Pills
  elements.urlPills.forEach((p) => {
    p.addEventListener("click", () => {
      elements.settingGatewayUrl.value = p.getAttribute("data-url");
    });
  });
}

function escapeHtml(str) {
  return str.replace(/[&<>"']/g, (m) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[m]));
}
