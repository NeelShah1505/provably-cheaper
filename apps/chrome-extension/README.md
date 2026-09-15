# Aegis AI Gateway Tester — Chrome Extension

A developer and user testing extension for the **Aegis AI Gateway**. Test smart routing, semantic cache hits, context compression, and multi-provider failover directly from your browser.

---

## Features

- **⚡ Live Playground**: Prompt any supported model or let Aegis Smart Routing automatically select the optimal model based on prompt complexity.
- **🧠 Semantic Cache Inspector**: Experience sub-30ms zero-cost responses when asking semantically equivalent prompts.
- **📊 Real-Time Telemetry**: Inspect latency breakdowns (Gateway overhead vs. Upstream latency), token usage (input/output/cached), and estimated cost savings.
- **🌐 16 Supported Providers**:
  - OpenAI, Anthropic, Google Gemini, Google Vertex AI
  - AWS Bedrock, NVIDIA NIM, xAI Grok, Alibaba Qwen
  - Zhipu AI (Z.ai), MiniMax, DeepSeek, Groq, Mistral, Moonshot, OpenRouter, Custom
- **⚙️ Configurable Endpoint**: Default connects to your VPS instance (`http://129.121.135.39:3000`) or local gateway (`http://localhost:3000`).
- **🕒 Request History**: Stores recent queries, latencies, and cache status locally.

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
3. The **Aegis AI Gateway Tester** extension icon will appear in your Chrome toolbar.

---

## Testing Workflow

1. **Check Connection**:
   - Click on the Aegis extension icon in your browser toolbar.
   - Look at the status indicator in the top-right: green dot indicates **Online**.
   - If needed, go to **Settings** and verify the Gateway URL (`http://129.121.135.39:3000`) and paste your Aegis API key (`aegis_live_...`).
2. **Run a Test Completion**:
   - In the **Playground** tab, pick a preset (e.g., *🐍 Python Alg* or *⚡ Cache Probe*).
   - Click **Send via Aegis Gateway** (or press `Ctrl+Enter`).
3. **Inspect Telemetry**:
   - The extension will automatically switch to the **Telemetry** tab.
   - Observe the routed model, latency breakdown, tokens used, and cost savings.
4. **Verify Semantic Cache**:
   - Click the *⚡ Cache Probe* preset and click send.
   - Notice `MISS` on first attempt.
   - Now send a slight paraphrase of the question (e.g., *"How does an AI gateway reduce LLM costs with semantic caching?"*).
   - Notice `SEMANTIC HIT` (~30ms, $0.00 provider cost)!
