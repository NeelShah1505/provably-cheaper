# Aegis AI Assistant — Chrome Sidebar Extension

A sleek sidebar AI chat assistant powered by the **Aegis AI Gateway**. Chat with models via smart routing, benefit from semantic caching, and monitor cost-saving telemetry directly from your browser sidebar.

---

## Features

- **Side Panel & Sidebar**: Seamlessly docks as a Chrome Side Panel alongside any web page.
- **Smart Routing**: Prompts are dynamically classified and routed to the most cost-effective capable model.
- **Semantic Caching**: Sub-30ms, zero-cost responses when asking semantically equivalent questions.
- **Inline Telemetry Receipts**: Every assistant response displays a compact receipt with routed model name, round-trip latency, and cost savings.
- **Configurable Endpoint**: Connect to your live instance (`http://129.121.135.39:8080`) or local gateway (`http://localhost:8080`) with custom API keys.
- **Deskwork Editorial Design**: Clean typography, crisp ink lines, hard offset shadows, and 100% vector SVG icons with zero emojis.

---

## Installation Guide

### Step 1: Open Chrome Extensions
1. Open Google Chrome (or any Chromium browser like Brave, Edge, or Arc).
2. Navigate to `chrome://extensions` in the address bar.
3. Enable **Developer mode** using the toggle switch in the top-right corner.

### Step 2: Load Unpacked Extension
1. Click the **Load unpacked** button in the top-left toolbar.
2. Select the directory:
   ```
   d:\Projects\tokenator\apps\chrome-extension
   ```
   *(or the path where your repository is located)*
3. The **Aegis AI Assistant** icon will appear in your Chrome toolbar.
4. Click the icon or open Chrome's Side Panel to chat with Aegis!

---

## Usage Workflow

1. **Check Connection**:
   - Open the sidebar assistant.
   - The status indicator in the top header indicates **Online** with latency ping.
   - Click the **Gear** icon to open Settings and configure your Gateway Endpoint or Aegis API Key.
2. **Chat with Models**:
   - Type your prompt in the chat input at the bottom and press `Enter` (or `Shift+Enter` for newlines).
   - Aegis will route the prompt to the optimal model and stream the reply.
3. **Inspect Savings**:
   - Under each assistant message, view the compact receipt showing the routed provider, latency in ms, and percentage of cost saved.
