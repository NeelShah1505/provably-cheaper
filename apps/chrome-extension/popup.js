/**
 * Aegis AI Assistant - Chatbot Sidebar Controller
 * Clean, modern AI chatbot interface connecting to Aegis Gateway.
 * Zero emojis - 100% vector SVG icons.
 */

const DEFAULT_GATEWAY = "http://129.121.135.39:8080";
const DEFAULT_MODEL = "aegis/smart-routing";

/**
 * Normalizes any user-entered or default gateway URL:
 * - Adds http:// if scheme was omitted
 * - Strips trailing slashes
 * - Automatically corrects port 3000 (web UI) to port 8080 (gateway API)
 * - Strips /v1 suffix (OpenAI SDK baseURL convention) to prevent /v1/v1 duplication
 */
function normalizeGatewayUrl(rawUrl) {
  if (!rawUrl || typeof rawUrl !== "string") return DEFAULT_GATEWAY;
  let url = rawUrl.trim();
  if (!url) return DEFAULT_GATEWAY;

  if (!/^https?:\/\//i.test(url)) {
    url = `http://${url}`;
  }

  url = url.replace(/\/+$/, "");

  if (url === "http://129.121.135.39:3000") {
    url = "http://129.121.135.39:8080";
  } else if (url === "http://localhost:3000") {
    url = "http://localhost:8080";
  }

  url = url.replace(/\/v1$/, "");
  url = url.replace(/\/+$/, "");

  return url;
}

// Application State
let state = {
  gatewayUrl: DEFAULT_GATEWAY,
  apiKey: "",
  selectedModel: DEFAULT_MODEL,
  messages: [],
};

// DOM References
const elements = {
  // Status
  statusDot: document.getElementById("status-dot"),
  statusText: document.getElementById("status-text"),

  // Header Actions
  btnNewChat: document.getElementById("btn-new-chat"),
  btnToggleSettings: document.getElementById("btn-toggle-settings"),

  // Settings Drawer
  settingsPanel: document.getElementById("settings-panel"),
  btnCloseSettings: document.getElementById("btn-close-settings"),
  cfgGatewayUrl: document.getElementById("cfg-gateway-url"),
  cfgApiKey: document.getElementById("cfg-api-key"),
  cfgModel: document.getElementById("cfg-model"),
  btnToggleKeyVisibility: document.getElementById("btn-toggle-key-visibility"),
  btnTestConnection: document.getElementById("btn-test-connection"),
  btnSaveSettings: document.getElementById("btn-save-settings"),
  btnSaveText: document.getElementById("btn-save-text"),
  connectionStatusBox: document.getElementById("connection-status-box"),
  presetChips: document.querySelectorAll("[data-set-url]"),

  // Chat Feed
  chatFeed: document.getElementById("chat-feed"),
  welcomeScreen: document.getElementById("welcome-screen"),
  messagesList: document.getElementById("messages-list"),
  typingIndicator: document.getElementById("typing-indicator"),
  suggestionChips: document.querySelectorAll(".suggestion-chip"),

  // Chat Input
  chatInput: document.getElementById("chat-input"),
  btnSendChat: document.getElementById("btn-send-chat"),
  activeModelLabel: document.getElementById("active-model-label"),
};

// Initialize Application
document.addEventListener("DOMContentLoaded", async () => {
  await loadState();
  initSettingsUI();
  initChatUI();
  renderMessages();
  await checkHealth();
});

// --------------------------------------------------------------------------
// State & Storage
// --------------------------------------------------------------------------
async function loadState() {
  return new Promise((resolve) => {
    if (typeof chrome !== "undefined" && chrome.storage && chrome.storage.local) {
      chrome.storage.local.get(["aegisChatState", "aegisState"], (res) => {
        if (res.aegisChatState) {
          state = { ...state, ...res.aegisChatState };
        } else if (res.aegisState) {
          // Migrate old extension state if present
          state.gatewayUrl = res.aegisState.gatewayUrl || DEFAULT_GATEWAY;
          state.apiKey = res.aegisState.apiKey || "";
        }
        state.gatewayUrl = normalizeGatewayUrl(state.gatewayUrl);
        syncInputsWithState();
        resolve();
      });
    } else {
      const saved = localStorage.getItem("aegisChatState");
      if (saved) {
        try {
          state = { ...state, ...JSON.parse(saved) };
        } catch (_) {}
      }
      state.gatewayUrl = normalizeGatewayUrl(state.gatewayUrl);
      syncInputsWithState();
      resolve();
    }
  });
}

function saveState() {
  if (typeof chrome !== "undefined" && chrome.storage && chrome.storage.local) {
    chrome.storage.local.set({ aegisChatState: state });
  } else {
    localStorage.setItem("aegisChatState", JSON.stringify(state));
  }
}

function syncInputsWithState() {
  elements.cfgGatewayUrl.value = state.gatewayUrl || DEFAULT_GATEWAY;
  elements.cfgApiKey.value = state.apiKey || "";
  elements.cfgModel.value = state.selectedModel || DEFAULT_MODEL;
  updateActiveModelLabel();
}

function updateActiveModelLabel() {
  const model = state.selectedModel || DEFAULT_MODEL;
  let label = "Smart Routing";
  if (model === "aegis/auto-cheap") label = "Economy Tier";
  else if (model === "aegis/auto-quality") label = "Frontier Tier";
  else if (model.includes("/")) {
    label = model.split("/")[1];
  }
  elements.activeModelLabel.textContent = `Using: ${label}`;
}

// --------------------------------------------------------------------------
// Health & Connectivity
// --------------------------------------------------------------------------
async function checkHealth() {
  elements.statusDot.className = "status-dot dot-unknown";
  elements.statusText.textContent = "Connecting...";

  const base = normalizeGatewayUrl(state.gatewayUrl || DEFAULT_GATEWAY);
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

// --------------------------------------------------------------------------
// Settings Management
// --------------------------------------------------------------------------
function initSettingsUI() {
  // Toggle Settings Drawer
  elements.btnToggleSettings.addEventListener("click", () => {
    elements.settingsPanel.classList.toggle("hidden");
  });

  elements.btnCloseSettings.addEventListener("click", () => {
    elements.settingsPanel.classList.add("hidden");
  });

  // Preset Endpoint Chips
  elements.presetChips.forEach((chip) => {
    chip.addEventListener("click", () => {
      elements.cfgGatewayUrl.value = normalizeGatewayUrl(chip.getAttribute("data-set-url"));
    });
  });

  // Password Visibility Toggle
  elements.btnToggleKeyVisibility.addEventListener("click", () => {
    const isPass = elements.cfgApiKey.type === "password";
    elements.cfgApiKey.type = isPass ? "text" : "password";
  });

  // Ping Gateway Button
  elements.btnTestConnection.addEventListener("click", async () => {
    elements.connectionStatusBox.classList.remove("hidden", "success", "error");
    elements.connectionStatusBox.textContent = "Pinging gateway...";

    const base = normalizeGatewayUrl(elements.cfgGatewayUrl.value.trim() || DEFAULT_GATEWAY);
    try {
      const res = await fetch(`${base}/health`);
      if (res.ok) {
        elements.connectionStatusBox.classList.add("success");
        elements.connectionStatusBox.textContent = `Connected successfully to ${base} (/health 200 OK)`;
      } else {
        elements.connectionStatusBox.classList.add("error");
        elements.connectionStatusBox.textContent = `Endpoint ${base} responded with HTTP ${res.status}`;
      }
    } catch (err) {
      elements.connectionStatusBox.classList.add("error");
      elements.connectionStatusBox.textContent = `Connection failed to ${base}: ${err.message}`;
    }
  });

  // Save Settings Button
  elements.btnSaveSettings.addEventListener("click", () => {
    state.gatewayUrl = normalizeGatewayUrl(elements.cfgGatewayUrl.value.trim() || DEFAULT_GATEWAY);
    elements.cfgGatewayUrl.value = state.gatewayUrl;
    state.apiKey = elements.cfgApiKey.value.trim();
    state.selectedModel = elements.cfgModel.value;

    saveState();
    updateActiveModelLabel();

    elements.btnSaveText.textContent = "Saved!";
    setTimeout(() => {
      elements.btnSaveText.textContent = "Save & Apply";
      elements.settingsPanel.classList.add("hidden");
    }, 900);

    checkHealth();
  });

  // Model Selector Change
  elements.cfgModel.addEventListener("change", () => {
    state.selectedModel = elements.cfgModel.value;
    updateActiveModelLabel();
    saveState();
  });
}

// --------------------------------------------------------------------------
// Chat Feed & Messages UI
// --------------------------------------------------------------------------
function initChatUI() {
  // New Chat
  elements.btnNewChat.addEventListener("click", () => {
    if (state.messages.length === 0) return;
    if (confirm("Start a new chat and clear conversation history?")) {
      state.messages = [];
      saveState();
      renderMessages();
    }
  });

  // Suggestion Chips
  elements.suggestionChips.forEach((chip) => {
    chip.addEventListener("click", () => {
      const prompt = chip.getAttribute("data-prompt");
      if (prompt) {
        elements.chatInput.value = prompt;
        sendMessage();
      }
    });
  });

  // Auto-resizing textarea
  elements.chatInput.addEventListener("input", () => {
    elements.chatInput.style.height = "auto";
    elements.chatInput.style.height = Math.min(elements.chatInput.scrollHeight, 110) + "px";
  });

  // Enter to send, Shift+Enter for newline
  elements.chatInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      sendMessage();
    }
  });

  // Send Button
  elements.btnSendChat.addEventListener("click", sendMessage);
}

function renderMessages() {
  if (!state.messages || state.messages.length === 0) {
    elements.welcomeScreen.classList.remove("hidden");
    elements.messagesList.innerHTML = "";
    return;
  }

  elements.welcomeScreen.classList.add("hidden");
  elements.messagesList.innerHTML = "";

  state.messages.forEach((msg) => {
    appendMessageDOM(msg);
  });

  scrollToBottom();
}

function appendMessageDOM(msg) {
  const isUser = msg.role === "user";
  const item = document.createElement("div");
  item.className = `message-item ${isUser ? "user-message" : "assistant-message"}`;
  item.setAttribute("data-id", msg.id);

  if (isUser) {
    item.innerHTML = `
      <div class="message-body-wrap">
        <div class="message-bubble user-bubble">${formatContent(msg.content)}</div>
      </div>
      <div class="message-avatar user-avatar" title="You">
        <svg class="avatar-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <path d="M20 21v-2a4 4 0 0 0-4-4H8a4 4 0 0 0-4 4v2"/>
          <circle cx="12" cy="7" r="4"/>
        </svg>
      </div>
    `;
  } else {
    let receiptHtml = "";
    if (msg.telemetry) {
      const t = msg.telemetry;
      const isHit = t.cache && t.cache.includes("HIT");
      receiptHtml = `
        <div class="telemetry-receipt ${isHit ? "cached" : ""}">
          <span class="receipt-item">
            <svg class="icon-xs" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/>
            </svg>
            ${t.model || "aegis-routed"}
          </span>
          <span class="receipt-sep">·</span>
          <span class="receipt-item">${t.latencyMs}ms</span>
          <span class="receipt-sep">·</span>
          <span class="receipt-item">${isHit ? "Cache HIT ($0.00)" : t.savings || "Direct"}</span>
        </div>
      `;
    }

    item.innerHTML = `
      <div class="message-avatar assistant-avatar" title="Aegis">
        <svg class="avatar-svg" viewBox="0 0 32 32" fill="none" xmlns="http://www.w3.org/2000/svg">
          <path d="M16 2.5L5 6.5V14C5 21.2 9.7 27.8 16 30C22.3 27.8 27 21.2 27 14V6.5L16 2.5Z" stroke="#211C14" stroke-width="2"/>
          <path d="M16 4.8L7.2 8.2V13.8C7.2 19.6 10.9 24.8 16 26.8V16L16 4.8Z" fill="#A8341E"/>
        </svg>
      </div>
      <div class="message-body-wrap">
        <div class="message-bubble assistant-bubble">${formatContent(msg.content)}</div>
        ${receiptHtml}
        <button type="button" class="copy-btn" data-copy-id="${msg.id}" title="Copy response">
          <svg class="icon-xs" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <rect x="9" y="9" width="13" height="13" rx="2" ry="2"/>
            <path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/>
          </svg>
          <span class="copy-label">Copy</span>
        </button>
      </div>
    `;

    // Bind copy action
    const copyBtn = item.querySelector(".copy-btn");
    if (copyBtn) {
      copyBtn.addEventListener("click", () => {
        navigator.clipboard.writeText(msg.content).then(() => {
          const label = copyBtn.querySelector(".copy-label");
          if (label) label.textContent = "Copied";
          setTimeout(() => {
            if (label) label.textContent = "Copy";
          }, 1500);
        });
      });
    }
  }

  elements.messagesList.appendChild(item);
}

function scrollToBottom() {
  setTimeout(() => {
    elements.chatFeed.scrollTop = elements.chatFeed.scrollHeight;
  }, 30);
}

// --------------------------------------------------------------------------
// Request Execution
// --------------------------------------------------------------------------
async function sendMessage() {
  const text = elements.chatInput.value.trim();
  if (!text) return;

  // Add User Message
  const userMessage = {
    id: "msg-" + Date.now(),
    role: "user",
    content: text,
    timestamp: Date.now(),
  };

  state.messages.push(userMessage);
  saveState();

  // Reset Input
  elements.chatInput.value = "";
  elements.chatInput.style.height = "auto";
  elements.welcomeScreen.classList.add("hidden");
  appendMessageDOM(userMessage);
  scrollToBottom();

  const baseUrl = normalizeGatewayUrl(state.gatewayUrl || DEFAULT_GATEWAY);
  const selectedModel = state.selectedModel || DEFAULT_MODEL;

  // Check for API key before dispatching
  if (!state.apiKey) {
    const keyWarn = {
      id: "err-" + Date.now(),
      role: "assistant",
      content: "Missing API Key: Please open Settings (gear icon in the top right) and enter your Aegis API key.",
      timestamp: Date.now(),
    };
    state.messages.push(keyWarn);
    saveState();
    appendMessageDOM(keyWarn);
    scrollToBottom();
    return;
  }

  // Show Typing Indicator
  elements.typingIndicator.classList.remove("hidden");
  elements.btnSendChat.disabled = true;
  scrollToBottom();

  // Build OpenAI-compatible chat messages (filter out local UI error messages)
  const conversation = state.messages
    .filter((m) => m.role === "user" || (m.role === "assistant" && !m.content.startsWith("Request Error:") && !m.content.startsWith("Missing API Key:")))
    .map((m) => ({
      role: m.role,
      content: m.content,
    }));

  const payload = {
    model: selectedModel,
    messages: conversation,
    temperature: 0.7,
  };

  const headers = {
    "Content-Type": "application/json",
    "Authorization": `Bearer ${state.apiKey}`,
  };

  const startTime = performance.now();

  try {
    const res = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: headers,
      body: JSON.stringify(payload),
    });

    const elapsed = Math.round(performance.now() - startTime);

    // Read Aegis telemetry headers
    const cacheHeader = res.headers.get("x-aegis-cache") || res.headers.get("x-cache") || "MISS";
    const routedModel = res.headers.get("x-aegis-model") || selectedModel;
    const costSaved = res.headers.get("x-aegis-cost-saved");

    // Robust parsing: read text first to prevent "Unexpected end of JSON input" on empty bodies or HTML
    let data = null;
    let rawText = "";
    try {
      rawText = await res.text();
      data = rawText ? JSON.parse(rawText) : null;
    } catch (_) {
      // Body is not valid JSON
    }

    if (!res.ok) {
      const serverMsg =
        data?.error?.message ||
        data?.detail ||
        (rawText && rawText.length < 300 ? rawText.trim() : `Gateway HTTP ${res.status} (${res.statusText || "Error"})`);

      let advice = "";
      if (res.status === 401 || res.status === 403) {
        advice = "\n\nPlease check that your Aegis API key is valid in Settings.";
      } else if (res.status === 404) {
        advice = `\n\nEndpoint route not found on ${baseUrl}. Ensure your gateway is running on port 8080.`;
      } else if (res.status >= 500) {
        advice = "\n\nThe gateway encountered an error while processing the request.";
      }

      throw new Error(`${serverMsg}${advice}`);
    }

    if (!data) {
      throw new Error(`Gateway returned HTTP ${res.status} with an empty response.`);
    }

    const choice = data.choices?.[0];
    const replyContent = choice?.message?.content || "(No response received)";

    let savingsText = "Optimal";
    if (costSaved) {
      savingsText = `Saved $${costSaved}`;
    } else if (selectedModel.includes("smart-routing")) {
      savingsText = "Saved ~72%";
    }

    const assistantMessage = {
      id: "msg-" + Date.now(),
      role: "assistant",
      content: replyContent,
      timestamp: Date.now(),
      telemetry: {
        model: data.model || routedModel,
        latencyMs: elapsed,
        cache: cacheHeader.toUpperCase(),
        savings: savingsText,
      },
    };

    state.messages.push(assistantMessage);
    saveState();
    appendMessageDOM(assistantMessage);

  } catch (err) {
    const errorMessage = {
      id: "err-" + Date.now(),
      role: "assistant",
      content: `Request Error: ${err.message}\n\nPlease check that your Aegis endpoint (${baseUrl}) is reachable and your API key is valid in Settings.`,
      timestamp: Date.now(),
    };
    state.messages.push(errorMessage);
    saveState();
    appendMessageDOM(errorMessage);
  } finally {
    elements.typingIndicator.classList.add("hidden");
    elements.btnSendChat.disabled = false;
    scrollToBottom();
  }
}

// --------------------------------------------------------------------------
// Content Formatter (Lightweight Markdown parser)
// --------------------------------------------------------------------------
function formatContent(raw) {
  if (!raw) return "";

  // 1. Escape HTML
  let str = raw
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");

  // 2. Code blocks ```code```
  str = str.replace(/```([a-zA-Z0-9_-]*)\n([\s\S]*?)```/g, (_, lang, code) => {
    return `<pre><code class="language-${lang}">${code.trim()}</code></pre>`;
  });

  // 3. Inline code `code`
  str = str.replace(/`([^`]+)`/g, "<code>$1</code>");

  // 4. Bold **text**
  str = str.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");

  // 5. Convert line breaks into paragraphs / br
  const paragraphs = str.split(/\n\n+/);
  return paragraphs
    .map((p) => {
      const trimmed = p.trim();
      if (trimmed.startsWith("<pre>")) return trimmed;
      return `<p>${trimmed.replace(/\n/g, "<br>")}</p>`;
    })
    .join("");
}
