/**
 * Aegis Gateway Chrome Extension - Service Worker (Background)
 */

chrome.runtime.onInstalled.addListener(() => {
  console.log("Aegis AI Assistant extension installed.");

  // Enable opening side panel when clicking the action icon
  if (chrome.sidePanel && chrome.sidePanel.setPanelBehavior) {
    chrome.sidePanel
      .setPanelBehavior({ openPanelOnActionClick: true })
      .catch((error) => console.error("Error setting side panel behavior:", error));
  }
  
  // Set default state if not already present
  chrome.storage.local.get(["aegisChatState"], (res) => {
    if (!res.aegisChatState) {
      chrome.storage.local.set({
        aegisChatState: {
          gatewayUrl: "http://129.121.135.39:3000",
          apiKey: "",
          selectedModel: "aegis/smart-routing",
          messages: [],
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
