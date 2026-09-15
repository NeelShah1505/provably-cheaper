/**
 * Aegis Gateway Chrome Extension - Service Worker (Background)
 */

chrome.runtime.onInstalled.addListener(() => {
  console.log("Aegis AI Gateway Tester extension installed.");
  
  // Set default state if not already present
  chrome.storage.local.get(["aegisState"], (res) => {
    if (!res.aegisState) {
      chrome.storage.local.set({
        aegisState: {
          gatewayUrl: "http://129.121.135.39:3000",
          apiKey: "",
          temperature: 0.7,
          maxTokens: 2048,
          history: [],
        },
      });
    }
  });
});

// Listener for messages from popup or content scripts
chrome.runtime.onMessage.addListener((request, sender, sendResponse) => {
  if (request.type === "PING_GATEWAY") {
    fetch(`${request.gatewayUrl.replace(/\/+$/, "")}/health`)
      .then((res) => sendResponse({ ok: res.ok, status: res.status }))
      .catch((err) => sendResponse({ ok: false, error: err.message }));
    return true; // Keep message channel open for async response
  }
});
