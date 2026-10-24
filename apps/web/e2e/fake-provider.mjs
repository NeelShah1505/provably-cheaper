// A minimal OpenAI-compatible provider for browser end-to-end tests: answers chat
// completions (JSON and SSE) with a fixed reply and plausible token counts, and lists one
// model. It never calls anything; it exists so a journey can drive a real request through
// the real gateway without a provider key or spend.
//
//   node e2e/fake-provider.mjs 18081
import { createServer } from "node:http";

const port = Number(process.argv[2] ?? 18081);
export const REPLY = "Hello from the e2e fake provider.";

function sendJson(res, status, body) {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
}

const server = createServer((req, res) => {
  if (req.method === "GET" && req.url?.endsWith("/models")) {
    return sendJson(res, 200, { object: "list", data: [{ id: "gpt-4o-mini", object: "model" }] });
  }
  if (req.method !== "POST" || !req.url?.endsWith("/chat/completions")) {
    return sendJson(res, 404, { error: { message: "not found" } });
  }
  let raw = "";
  req.on("data", (chunk) => (raw += chunk));
  req.on("end", () => {
    let body = {};
    try {
      body = JSON.parse(raw);
    } catch {
      return sendJson(res, 400, { error: { message: "invalid JSON" } });
    }
    const model = body.model ?? "gpt-4o-mini";
    const usage = { prompt_tokens: 12, completion_tokens: 8, total_tokens: 20 };
    if (body.stream) {
      res.writeHead(200, { "content-type": "text/event-stream" });
      for (const word of REPLY.split(" ")) {
        res.write(
          `data: ${JSON.stringify({
            id: "chatcmpl-e2e",
            object: "chat.completion.chunk",
            model,
            choices: [{ index: 0, delta: { content: `${word} ` }, finish_reason: null }],
          })}\n\n`,
        );
      }
      res.write(
        `data: ${JSON.stringify({
          id: "chatcmpl-e2e",
          object: "chat.completion.chunk",
          model,
          choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
          usage,
        })}\n\n`,
      );
      res.end("data: [DONE]\n\n");
      return;
    }
    sendJson(res, 200, {
      id: "chatcmpl-e2e",
      object: "chat.completion",
      created: Math.floor(Date.now() / 1000),
      model,
      choices: [{ index: 0, message: { role: "assistant", content: REPLY }, finish_reason: "stop" }],
      usage,
    });
  });
});

server.listen(port, "127.0.0.1", () => {
  console.log(`fake provider on http://127.0.0.1:${port}/v1`);
});
