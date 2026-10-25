//! Routing dataset: compact JSONL authoring format → the exact `NormalizedRequest` the
//! gateway would see.
//!
//! The authoring format (see `docs/evals/datasets/routing/*.jsonl`) keeps items short and
//! reviewable; this module expands templates (agent system prompt, tool schemas, long
//! documents, images) deterministically, so every strategy sees byte-identical requests.

use crate::util::{filler_text, fnv1a};
use aegis_gateway::types::{Content, Message, NormalizedRequest, Role};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Split {
    Train,
    Test,
}

/// One routing eval item, fully expanded.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub task: String,
    /// Latent difficulty in [0, 1] — ground truth for the simulator only. Strategies never
    /// see it; they must infer difficulty from the request.
    pub difficulty: f64,
    pub expected_output_tokens: u32,
    pub critical: bool,
    pub split: Split,
    #[allow(dead_code)] // consumed by the v2 strategies
    pub note: Option<String>,
    pub request: NormalizedRequest,
}

#[derive(Debug, Deserialize)]
struct RawItem {
    id: String,
    task: String,
    d: f64,
    out: u32,
    req: String,
    #[serde(default)]
    p: Option<String>,
    #[serde(default)]
    sys: Option<String>,
    #[serde(default)]
    msgs: Option<Vec<RawMsg>>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    json: Option<String>,
    #[serde(default)]
    img: Option<bool>,
    #[serde(default)]
    filler: Option<u32>,
    #[serde(default)]
    crit: Option<bool>,
    #[serde(default)]
    stream: Option<bool>,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMsg {
    role: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_call: Option<RawToolCall>,
}

#[derive(Debug, Deserialize)]
struct RawToolCall {
    name: String,
    args: serde_json::Value,
}

/// Load every `*.jsonl` file under `dir`, in file-name order.
pub fn load(dir: &Path) -> Result<Vec<Item>> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();

    let mut items = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file)?;
        for (line_no, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let raw: RawItem = serde_json::from_str(line).with_context(|| {
                format!(
                    "{}:{} is not a valid routing item",
                    file.display(),
                    line_no + 1
                )
            })?;
            items.push(expand(raw)?);
        }
    }
    let mut seen = std::collections::HashSet::new();
    for item in &items {
        anyhow::ensure!(
            seen.insert(item.id.clone()),
            "duplicate item id {}",
            item.id
        );
    }
    Ok(items)
}

fn expand(raw: RawItem) -> Result<Item> {
    let mut messages = Vec::new();

    match raw.sys.as_deref() {
        Some("coding_agent") => messages.push(Message::text(Role::System, CODING_AGENT_PROMPT)),
        Some(other) => messages.push(Message::text(Role::System, other)),
        None => {}
    }

    let filler = raw
        .filler
        .map(|tokens| format!("{}\n\n---\n\n", filler_text(&raw.id, tokens)));

    if let Some(msgs) = raw.msgs {
        let mut call_seq = 0usize;
        let mut last_call_id = String::new();
        for (i, m) in msgs.iter().enumerate() {
            match (m.role.as_str(), &m.tool_call) {
                ("assistant", Some(call)) => {
                    call_seq += 1;
                    last_call_id = format!("call_{}_{call_seq}", raw.id);
                    messages.push(Message {
                        role: Role::Assistant,
                        content: None,
                        name: None,
                        tool_calls: Some(json!([{
                            "id": last_call_id,
                            "type": "function",
                            "function": {"name": call.name, "arguments": call.args.to_string()}
                        }])),
                        tool_call_id: None,
                    });
                }
                ("tool", _) => messages.push(Message {
                    role: Role::Tool,
                    content: Some(Content::Text(m.content.clone().unwrap_or_default())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some(last_call_id.clone()),
                }),
                (role, _) => {
                    let role = match role {
                        "system" => Role::System,
                        "assistant" => Role::Assistant,
                        _ => Role::User,
                    };
                    let mut text = m.content.clone().unwrap_or_default();
                    if i == 0 {
                        if let Some(f) = &filler {
                            text = format!("{f}{text}");
                        }
                    }
                    messages.push(Message::text(role, text));
                }
            }
        }
    } else {
        let prompt = raw.p.clone().unwrap_or_default();
        let text = match &filler {
            Some(f) => format!("{f}{prompt}"),
            None => prompt,
        };
        if raw.img == Some(true) {
            messages.push(Message {
                role: Role::User,
                content: Some(Content::Parts(vec![
                    json!({"type": "text", "text": text}),
                    json!({"type": "image_url", "image_url": {
                        "url": format!("data:image/png;base64,{}", fake_image_b64(&raw.id))
                    }}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            });
        } else {
            messages.push(Message::text(Role::User, text));
        }
    }

    let tools = raw
        .tools
        .unwrap_or_default()
        .iter()
        .map(|name| tool_schema(name))
        .collect::<Result<Vec<_>>>()?;

    let response_format = match raw.json.as_deref() {
        Some("object") => Some(json!({"type": "json_object"})),
        Some("schema") => Some(json!({
            "type": "json_schema",
            "json_schema": {"name": "extraction", "strict": true, "schema": {"type": "object"}}
        })),
        Some(other) => anyhow::bail!("{}: unknown json mode `{other}`", raw.id),
        None => None,
    };

    // A representative client max_tokens: what IDEs and SDKs actually send is a generous
    // ceiling, not the expected length. Same value for every strategy.
    let max_tokens = (raw.out * 4).max(1024);

    let request = NormalizedRequest {
        model: raw.req.clone(),
        messages,
        temperature: None,
        top_p: None,
        max_tokens: Some(max_tokens),
        stream: raw.stream.unwrap_or(false),
        tools,
        tool_choice: None,
        stop: None,
        response_format,
        user: None,
        extra: BTreeMap::new(),
        anthropic: None,
    };

    let split = if fnv1a(&["split", &raw.id]) % 2 == 1 {
        Split::Test
    } else {
        Split::Train
    };

    Ok(Item {
        id: raw.id,
        task: raw.task,
        difficulty: raw.d,
        expected_output_tokens: raw.out,
        critical: raw.crit.unwrap_or(false),
        split,
        note: raw.note,
        request,
    })
}

/// A small, deterministic, *valid-looking* base64 payload standing in for an image. Its
/// bytes differ per item so caches can tell images apart (as real ones would).
fn fake_image_b64(id: &str) -> String {
    use base64_lite::encode;
    let mut bytes = Vec::with_capacity(96);
    let mut h = fnv1a(&["img", id]);
    for _ in 0..12 {
        bytes.extend_from_slice(&h.to_le_bytes());
        h = h.rotate_left(17) ^ 0x9e37_79b9_7f4a_7c15;
    }
    encode(&bytes)
}

/// Minimal base64 (standard alphabet, padded) so the crate needs no extra dependency.
mod base64_lite {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(input: &[u8]) -> String {
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            out.push(if chunk.len() > 1 {
                ALPHABET[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                ALPHABET[n as usize & 63] as char
            } else {
                '='
            });
        }
        out
    }
}

fn tool_schema(name: &str) -> Result<serde_json::Value> {
    let (description, params) = match name {
        "get_weather" => (
            "Get the current weather for a city.",
            json!({"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}),
        ),
        "create_ticket" => (
            "Create a support ticket.",
            json!({"type": "object", "properties": {
                "team": {"type": "string"}, "priority": {"type": "string", "enum": ["P1", "P2", "P3"]},
                "title": {"type": "string"}, "body": {"type": "string"}},
                "required": ["team", "priority", "title"]}),
        ),
        "run_sql" => (
            "Run a read-only SQL query against the analytics warehouse.",
            json!({"type": "object", "properties": {"sql": {"type": "string"}}, "required": ["sql"]}),
        ),
        "search_docs" => (
            "Search the internal documentation.",
            json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
        ),
        "read_file" => (
            "Read a file from the workspace.",
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        ),
        "edit_file" => (
            "Write the full content of a file in the workspace.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}),
        ),
        "run_shell" => (
            "Run a shell command in the workspace and return stdout/stderr.",
            json!({"type": "object", "properties": {"cmd": {"type": "string"}}, "required": ["cmd"]}),
        ),
        "search_code" => (
            "Search the codebase for a string or regex.",
            json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
        ),
        other => anyhow::bail!("unknown tool template `{other}`"),
    };
    Ok(json!({
        "type": "function",
        "function": {"name": name, "description": description, "parameters": params}
    }))
}

/// A realistic (abridged) coding-agent system prompt, the shape Claude Code / Cline /
/// aider traffic carries on every turn.
pub const CODING_AGENT_PROMPT: &str = "You are an autonomous software engineering agent \
working inside the user's repository. You can read files, edit files, search the code, and \
run shell commands through the provided tools. Follow these rules on every turn:\n\n\
1. Understand before you act. Read the relevant files and search for usages before editing. \
Never guess at an API; look it up in the codebase.\n\
2. Make the smallest change that fully solves the task. Match the surrounding style, naming, \
and comment density. Do not reformat unrelated code.\n\
3. After every edit, run the most relevant tests or build command and read the output. If it \
fails, diagnose the failure from the output before trying again.\n\
4. Never run destructive commands (rm -rf, git push --force, dropping databases) without the \
user's explicit instruction.\n\
5. Never print, log, or commit secrets. Treat .env files and credentials as sensitive.\n\
6. When a task is ambiguous, state your assumption and proceed; ask only when the decision \
is genuinely the user's.\n\
7. Keep the user informed with short status updates: what you found, what you changed, and \
what you verified.\n\
8. When you finish, summarise the change, the verification you ran, and anything left \
undone.\n\n\
Tool-use protocol: call exactly one tool at a time unless calls are independent. Paths are \
relative to the repository root. Shell commands run with a 120 second timeout. File edits \
replace the whole file content; read a file before editing it so you preserve what you do \
not intend to change.\n\n\
Code quality bar: production code has no unwrap() outside tests, every public function is \
documented, errors are handled explicitly, and new behaviour ships with tests in the same \
change. Money is always integer minor units. Every database query that touches tenant data \
is scoped by organisation id.";
