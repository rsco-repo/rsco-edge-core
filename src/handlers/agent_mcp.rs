use crate::db::{exec_sql, map_err, map_ok, query_one, query_rows};
use crate::util::{now_secs, random_id, random_token, require_ws_access, sha256_hex, HostBridge};
use rsco_proto::{AuthSession, BinVal, EdgeContext, Opcode};
use serde::{Deserialize, Serialize};
use worker::{Env, Headers, Request, Response, Result};

#[derive(Serialize)]
struct WorkersAiReq {
    messages: Vec<AiMessage>,
}
#[derive(Serialize)]
struct AiMessage {
    role: String,
    content: String,
}
#[derive(Deserialize)]
struct WorkersAiResp {
    response: Option<String>,
}

pub async fn handle(env: &Env, opcode: Opcode, payload: &BinVal, auth: &AuthSession, _bridge: &dyn HostBridge) -> BinVal {
    let Ok(db) = env.d1("DB") else { return map_err("db error"); };
    let ws_id = payload.get_str("workspace_id").unwrap_or("");
    if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
    let now = now_secs();

    match opcode {
        Opcode::ListAgentRuns => {
            let items = query_rows(&db, "SELECT * FROM agent_runs WHERE workspace_id = ?1 ORDER BY started_at DESC LIMIT 60", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::GetRunSpans => {
            let run_id = payload.get_str("run_id").unwrap_or("");
            let items = query_rows(&db, "SELECT * FROM agent_spans WHERE run_id = ?1 ORDER BY started_at ASC", &[run_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::ListMetrics => {
            let items = query_rows(&db, "SELECT * FROM agent_metrics WHERE workspace_id = ?1 ORDER BY recorded_at DESC LIMIT 100", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::SearchMemory => {
            let q = payload.get_str("q").unwrap_or("").trim();
            let items = if q.is_empty() {
                query_rows(&db, "SELECT * FROM agent_memory WHERE workspace_id = ?1 ORDER BY updated_at DESC LIMIT 50", &[ws_id.into()]).await.unwrap_or_default()
            } else {
                let fts = format!("\"{}\"", q.replace('"', ""));
                query_rows(
                    &db,
                    "SELECT m.* FROM agent_memory m INNER JOIN agent_memory_fts f ON f.memory_id = m.id WHERE m.workspace_id = ?1 AND agent_memory_fts MATCH ?2 LIMIT 40",
                    &[ws_id.into(), fts.into()],
                ).await.unwrap_or_default()
            };
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::StoreMemory => {
            let ns = payload.get_str("namespace").unwrap_or("default");
            let mkey = payload.get_str("mem_key").unwrap_or("note");
            let content = payload.get_str("content").unwrap_or("");
            let summary = payload.get_str("summary").unwrap_or("");
            let importance = payload.get_i64("importance").unwrap_or(5);
            let existing = query_one(&db, "SELECT id FROM agent_memory WHERE workspace_id = ?1 AND namespace = ?2 AND mem_key = ?3", &[ws_id.into(), ns.into(), mkey.into()]).await.ok().flatten();
            let mid = if let Some(row) = existing {
                let id = row.get_str("id").unwrap_or("").to_string();
                let _ = exec_sql(&db, "UPDATE agent_memory SET content = ?1, summary = ?2, importance = ?3, updated_at = ?4 WHERE id = ?5", &[content.into(), summary.into(), (importance as f64).into(), (now as f64).into(), id.clone().into()]).await;
                let _ = exec_sql(&db, "DELETE FROM agent_memory_fts WHERE memory_id = ?1", &[id.clone().into()]).await;
                id
            } else {
                let Ok(id) = random_id("mem").await else { return map_err("id"); };
                let _ = exec_sql(
                    &db,
                    "INSERT INTO agent_memory (id, workspace_id, namespace, mem_key, content, summary, importance, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                    &[id.clone().into(), ws_id.into(), ns.into(), mkey.into(), content.into(), summary.into(), (importance as f64).into(), auth.user_id.clone().into(), (now as f64).into()],
                ).await;
                id
            };
            let _ = exec_sql(&db, "INSERT INTO agent_memory_fts (memory_id, workspace_id, namespace, mem_key, content, summary) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", &[mid.clone().into(), ws_id.into(), ns.into(), mkey.into(), content.into(), summary.into()]).await;
            map_ok([("id", BinVal::Str(mid))])
        }
        Opcode::ListGuidelines => {
            let items = query_rows(&db, "SELECT * FROM agent_guidelines WHERE workspace_id = ?1 AND active = 1 ORDER BY priority ASC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::UpsertGuideline => {
            let title = payload.get_str("title").unwrap_or("Guideline");
            let content = payload.get_str("content_md").unwrap_or("");
            let scope = payload.get_str("scope").unwrap_or("global");
            let Ok(gid) = random_id("gdl").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO agent_guidelines (id, workspace_id, scope, scope_ref, title, content_md, priority, active, updated_by, updated_at) VALUES (?1, ?2, ?3, '*', ?4, ?5, 100, 1, ?6, ?7)",
                &[gid.clone().into(), ws_id.into(), scope.into(), title.into(), content.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(gid))])
        }
        Opcode::ListNextPrompts => {
            let items = query_rows(&db, "SELECT * FROM next_prompts WHERE workspace_id = ?1 ORDER BY priority ASC, created_at DESC LIMIT 50", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::UpsertNextPrompt => {
            let target = payload.get_str("target_agent").unwrap_or("*");
            let title = payload.get_str("title").unwrap_or("Next Prompt");
            let prompt_md = payload.get_str("prompt_md").unwrap_or("");
            let Ok(npid) = random_id("npr").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO next_prompts (id, workspace_id, target_agent, title, prompt_md, status, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6, ?7, ?7)",
                &[npid.clone().into(), ws_id.into(), target.into(), title.into(), prompt_md.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(npid))])
        }
        Opcode::ListSnippets => {
            let items = query_rows(&db, "SELECT * FROM saved_snippets WHERE workspace_id = ?1 ORDER BY created_at DESC LIMIT 100", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::SaveSnippet => {
            let kind = payload.get_str("kind").unwrap_or("prompt");
            let title = payload.get_str("title").unwrap_or("Snippet");
            let content = payload.get_str("content").unwrap_or("");
            let Ok(sid) = random_id("snp").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO saved_snippets (id, workspace_id, kind, title, content, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                &[sid.clone().into(), ws_id.into(), kind.into(), title.into(), content.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(sid))])
        }
        Opcode::AiAssist => {
            let prompt = payload.get_str("prompt").unwrap_or("");
            let ai = match env.ai("AI") {
                Ok(a) => a,
                Err(e) => return map_err(&format!("AI binding: {e}")),
            };
            let req = WorkersAiReq {
                messages: vec![
                    AiMessage { role: "system".into(), content: "You are the RSCO Edge AI Agent Architect. Be concise, precise, and security-first.".into() },
                    AiMessage { role: "user".into(), content: prompt.to_string() },
                ],
            };
            let reply = match ai.run::<_, WorkersAiResp>("@cf/meta/llama-3.1-8b-instruct-fast", &req).await {
                Ok(r) => r.response.unwrap_or_else(|| "No response".into()),
                Err(e) => format!("Workers AI error: {e}"),
            };
            map_ok([("reply", BinVal::Str(reply))])
        }
        Opcode::CreateMcpToken => {
            let name = payload.get_str("name").unwrap_or("Agent");
            let Ok(tid) = random_id("mcp").await else { return map_err("id"); };
            let Ok(raw_tok) = random_token("rsco_mcp").await else { return map_err("tok"); };
            let prefix: String = raw_tok.chars().take(16).collect();
            let hash = sha256_hex(raw_tok.as_bytes());
            let _ = exec_sql(
                &db,
                "INSERT INTO mcp_tokens (id, workspace_id, user_id, name, token_hash, token_prefix, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                &[tid.clone().into(), ws_id.into(), auth.user_id.clone().into(), name.into(), hash.into(), prefix.into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(tid)), ("raw_token", BinVal::Str(raw_tok))])
        }
        Opcode::ListMcpTokens => {
            let items = query_rows(&db, "SELECT id, name, token_prefix, scopes_json, last_used_at, created_at FROM mcp_tokens WHERE workspace_id = ?1 AND revoked_at IS NULL ORDER BY created_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::RevokeMcpToken => {
            let id = payload.get_str("id").unwrap_or("");
            let _ = exec_sql(&db, "UPDATE mcp_tokens SET revoked_at = ?1 WHERE id = ?2 AND workspace_id = ?3", &[(now as f64).into(), id.into(), ws_id.into()]).await;
            map_ok([("revoked", BinVal::Bool(true))])
        }
        _ => map_err("unsupported agent opcode"),
    }
}

fn mcp_tools_catalog() -> serde_json::Value {
    let tools = [
        ("trace_start", "Start a new AI agent trace run", serde_json::json!({"type":"object","properties":{"agent_name":{"type":"string"},"model_id":{"type":"string"},"prompt_summary":{"type":"string"}},"required":["agent_name"]})),
        ("trace_span_add", "Record a span inside an active agent trace run", serde_json::json!({"type":"object","properties":{"run_id":{"type":"string"},"span_name":{"type":"string"},"kind":{"type":"string"},"duration_ms":{"type":"integer"},"tokens":{"type":"integer"},"input_summary":{"type":"string"},"output_summary":{"type":"string"}},"required":["run_id","span_name"]})),
        ("trace_end", "Finish an agent trace run with totals", serde_json::json!({"type":"object","properties":{"run_id":{"type":"string"},"status":{"type":"string"},"tokens_in":{"type":"integer"},"tokens_out":{"type":"integer"},"latency_ms":{"type":"integer"}},"required":["run_id"]})),
        ("metric_record", "Record a numeric measurement or eval score", serde_json::json!({"type":"object","properties":{"agent_name":{"type":"string"},"metric_name":{"type":"string"},"metric_value":{"type":"number"},"unit":{"type":"string"},"run_id":{"type":"string"}},"required":["agent_name","metric_name","metric_value"]})),
        ("memory_store", "Store or update long-term agent memory (indexed in FTS5)", serde_json::json!({"type":"object","properties":{"namespace":{"type":"string"},"mem_key":{"type":"string"},"content":{"type":"string"},"summary":{"type":"string"},"importance":{"type":"integer"}},"required":["mem_key","content"]})),
        ("memory_search", "Search long-term agent memory via FTS5", serde_json::json!({"type":"object","properties":{"q":{"type":"string"},"namespace":{"type":"string"}}})),
        ("guidelines_list", "Fetch active engineering/agent guidelines", serde_json::json!({"type":"object","properties":{}})),
        ("guidelines_upsert", "Create a new persistent guideline", serde_json::json!({"type":"object","properties":{"title":{"type":"string"},"content_md":{"type":"string"},"scope":{"type":"string"}},"required":["title","content_md"]})),
        ("next_prompt_get", "Fetch queued next prompts for this agent", serde_json::json!({"type":"object","properties":{"target_agent":{"type":"string"}}})),
        ("next_prompt_set", "Queue a next prompt for an agent", serde_json::json!({"type":"object","properties":{"title":{"type":"string"},"prompt_md":{"type":"string"},"target_agent":{"type":"string"}},"required":["title","prompt_md"]})),
        ("next_prompt_complete", "Mark a queued next prompt as completed", serde_json::json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"]})),
        ("snippets_list", "List saved prompts, snippets, and guidelines", serde_json::json!({"type":"object","properties":{}})),
        ("snippets_save", "Save a prompt, command, or architecture snippet", serde_json::json!({"type":"object","properties":{"kind":{"type":"string"},"title":{"type":"string"},"content":{"type":"string"}},"required":["title","content"]})),
        ("task_list", "List tasks & progress percentages", serde_json::json!({"type":"object","properties":{}})),
        ("task_create", "Create a tracked task", serde_json::json!({"type":"object","properties":{"title":{"type":"string"},"priority":{"type":"string"}},"required":["title"]})),
        ("task_update_progress", "Update task status and progress percentage", serde_json::json!({"type":"object","properties":{"id":{"type":"string"},"status":{"type":"string"},"progress_pct":{"type":"integer"}},"required":["id","progress_pct"]})),
        ("approval_request", "Request human/admin approval for an action", serde_json::json!({"type":"object","properties":{"target_type":{"type":"string"},"target_id":{"type":"string"},"title":{"type":"string"},"summary":{"type":"string"}},"required":["title","target_id"]})),
        ("calendar_list", "List scheduled workspace calendar events", serde_json::json!({"type":"object","properties":{}})),
        ("calendar_create_event", "Schedule a calendar event", serde_json::json!({"type":"object","properties":{"title":{"type":"string"},"starts_at":{"type":"integer"},"ends_at":{"type":"integer"},"timezone":{"type":"string"}},"required":["title","starts_at","ends_at"]})),
        ("issue_list", "List Atlassian Jira-style issues", serde_json::json!({"type":"object","properties":{}})),
        ("wiki_search", "Full-text search Confluence wiki pages", serde_json::json!({"type":"object","properties":{"q":{"type":"string"}},"required":["q"]})),
        ("mail_list", "List messages in a tenant mailbox folder", serde_json::json!({"type":"object","properties":{"mailbox_id":{"type":"string"},"folder":{"type":"string"}}})),
        ("mail_search", "Search tenant emails using AWS Lambda S3 index or FTS5 fallback", serde_json::json!({"type":"object","properties":{"q":{"type":"string"},"mailbox_id":{"type":"string"}},"required":["q"]})),
        ("mail_send", "Send outbound email via Amazon SES v2", serde_json::json!({"type":"object","properties":{"mailbox_id":{"type":"string"},"to":{"type":"string"},"subject":{"type":"string"},"text_body":{"type":"string"}},"required":["to","subject","text_body"]})),
        ("domain_verify_dns", "Run live DoH DNS check on a tenant mail domain", serde_json::json!({"type":"object","properties":{"domain_id":{"type":"string"}},"required":["domain_id"]})),
        ("notify_send", "Send notification across Email, Slack, Discord, Telegram & Webhooks", serde_json::json!({"type":"object","properties":{"event_type":{"type":"string"},"title":{"type":"string"},"body":{"type":"string"}},"required":["title","body"]})),
    ];
    serde_json::Value::Array(
        tools
            .into_iter()
            .map(|(name, desc, schema)| serde_json::json!({"name": name, "description": desc, "inputSchema": schema}))
            .collect(),
    )
}

pub async fn handle_mcp_http(
    mut req: Request,
    env: Env,
    edge: &EdgeContext,
    bridge: &dyn HostBridge,
) -> Result<Response> {
    if !bridge.rate_limit(&env, "MCP_RL", &edge.ip_hash).await {
        return Response::error("Rate limited", 429);
    }
    let auth_hdr = req.headers().get("Authorization")?.unwrap_or_default();
    let raw_tok = auth_hdr.strip_prefix("Bearer ").unwrap_or("").trim();
    if raw_tok.is_empty() {
        return Response::error("Missing Bearer MCP token", 401);
    }
    let db = env.d1("DB")?;
    let tok_hash = sha256_hex(raw_tok.as_bytes());
    let Some(tok_row) = query_one(
        &db,
        "SELECT id, workspace_id, user_id, revoked_at FROM mcp_tokens WHERE token_hash = ?1 LIMIT 1",
        &[tok_hash.into()],
    ).await? else {
        return Response::error("Invalid MCP token", 401);
    };
    if tok_row.get("revoked_at").and_then(|v| v.as_i64()).is_some() {
        return Response::error("Revoked MCP token", 401);
    }
    let tid = tok_row.get_str("id").unwrap_or("").to_string();
    let ws_id = tok_row.get_str("workspace_id").unwrap_or("").to_string();
    let uid = tok_row.get_str("user_id").unwrap_or("").to_string();
    let now = now_secs();
    let _ = exec_sql(&db, "UPDATE mcp_tokens SET last_used_at = ?1 WHERE id = ?2", &[(now as f64).into(), tid.into()]).await;

    let body_txt = req.text().await?;
    let rpc: serde_json::Value = serde_json::from_str(&body_txt).unwrap_or_default();
    let id = rpc.get("id").cloned().unwrap_or(serde_json::json!(1));
    let method = rpc.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = rpc.get("params").cloned().unwrap_or_else(|| serde_json::json!({}));

    let result_val = match method {
        "initialize" => serde_json::json!({
            "protocolVersion": "2025-03-26",
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "rsco-edge-mcp", "version": "0.1.0" }
        }),
        "notifications/initialized" => serde_json::json!({}),
        "tools/list" => serde_json::json!({ "tools": mcp_tools_catalog() }),
        "tools/call" => {
            let tname = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| serde_json::json!({}));
            let tool_out = execute_mcp_tool(&env, &db, &ws_id, &uid, tname, &args, now, bridge).await;
            serde_json::json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&tool_out).unwrap_or_default() }]
            })
        }
        _ => {
            return json_response(serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}), 200);
        }
    };

    json_response(serde_json::json!({"jsonrpc":"2.0","id":id,"result":result_val}), 200)
}

fn json_response(val: serde_json::Value, status: u16) -> Result<Response> {
    let hdrs = Headers::new();
    hdrs.set("Content-Type", "application/json")?;
    hdrs.set("Cache-Control", "no-store")?;
    Ok(Response::ok(val.to_string())?.with_status(status).with_headers(hdrs))
}

async fn execute_mcp_tool(
    env: &Env,
    db: &worker::D1Database,
    ws_id: &str,
    uid: &str,
    name: &str,
    args: &serde_json::Value,
    now: i64,
    bridge: &dyn HostBridge,
) -> serde_json::Value {
    let s = |k: &str, d: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or(d).to_string();
    let i = |k: &str, d: i64| args.get(k).and_then(|v| v.as_i64()).unwrap_or(d);

    match name {
        "trace_start" => {
            let rid = random_id("run").await.unwrap_or_else(|_| "run_0".into());
            let _ = exec_sql(db, "INSERT INTO agent_runs (id, workspace_id, agent_name, model_id, prompt_summary, status, started_at) VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)", &[rid.clone().into(), ws_id.into(), s("agent_name", "agent").into(), s("model_id", "").into(), s("prompt_summary", "").into(), (now as f64).into()]).await;
            serde_json::json!({"run_id": rid, "status": "running"})
        }
        "trace_span_add" => {
            let sid = random_id("spn").await.unwrap_or_else(|_| "spn_0".into());
            let _ = exec_sql(db, "INSERT INTO agent_spans (id, run_id, span_name, kind, duration_ms, tokens, input_summary, output_summary, started_at, ended_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)", &[sid.clone().into(), s("run_id", "").into(), s("span_name", "step").into(), s("kind", "tool").into(), (i("duration_ms", 0) as f64).into(), (i("tokens", 0) as f64).into(), s("input_summary", "").into(), s("output_summary", "").into(), (now as f64).into()]).await;
            serde_json::json!({"span_id": sid})
        }
        "trace_end" => {
            let _ = exec_sql(db, "UPDATE agent_runs SET status = ?1, tokens_in = ?2, tokens_out = ?3, latency_ms = ?4, ended_at = ?5 WHERE id = ?6 AND workspace_id = ?7", &[s("status", "completed").into(), (i("tokens_in", 0) as f64).into(), (i("tokens_out", 0) as f64).into(), (i("latency_ms", 0) as f64).into(), (now as f64).into(), s("run_id", "").into(), ws_id.into()]).await;
            serde_json::json!({"ok": true})
        }
        "metric_record" => {
            let mid = random_id("met").await.unwrap_or_else(|_| "met_0".into());
            let val = args.get("metric_value").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let _ = exec_sql(db, "INSERT INTO agent_metrics (id, workspace_id, run_id, agent_name, metric_name, metric_value, unit, recorded_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)", &[mid.clone().into(), ws_id.into(), s("run_id", "").into(), s("agent_name", "agent").into(), s("metric_name", "score").into(), val.into(), s("unit", "").into(), (now as f64).into()]).await;
            serde_json::json!({"id": mid})
        }
        "memory_store" => {
            let mid = random_id("mem").await.unwrap_or_else(|_| "mem_0".into());
            let ns = s("namespace", "default");
            let mk = s("mem_key", "key");
            let content = s("content", "");
            let summary = s("summary", "");
            let _ = exec_sql(db, "INSERT OR REPLACE INTO agent_memory (id, workspace_id, namespace, mem_key, content, summary, importance, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)", &[mid.clone().into(), ws_id.into(), ns.clone().into(), mk.clone().into(), content.clone().into(), summary.clone().into(), (i("importance", 5) as f64).into(), uid.into(), (now as f64).into()]).await;
            let _ = exec_sql(db, "INSERT INTO agent_memory_fts (memory_id, workspace_id, namespace, mem_key, content, summary) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", &[mid.clone().into(), ws_id.into(), ns.into(), mk.into(), content.into(), summary.into()]).await;
            serde_json::json!({"id": mid})
        }
        "memory_search" => {
            let q = s("q", "");
            let rows = if q.is_empty() {
                db.prepare("SELECT * FROM agent_memory WHERE workspace_id = ?1 ORDER BY updated_at DESC LIMIT 30").bind(&[ws_id.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default()
            } else {
                let fts = format!("\"{}\"", q.replace('"', ""));
                db.prepare("SELECT m.* FROM agent_memory m INNER JOIN agent_memory_fts f ON f.memory_id = m.id WHERE m.workspace_id = ?1 AND agent_memory_fts MATCH ?2 LIMIT 30").bind(&[ws_id.into(), fts.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default()
            };
            serde_json::json!({"items": rows})
        }
        "guidelines_list" => {
            let rows = db.prepare("SELECT * FROM agent_guidelines WHERE workspace_id = ?1 AND active = 1 ORDER BY priority ASC").bind(&[ws_id.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "guidelines_upsert" => {
            let gid = random_id("gdl").await.unwrap_or_else(|_| "gdl_0".into());
            let _ = exec_sql(db, "INSERT INTO agent_guidelines (id, workspace_id, scope, scope_ref, title, content_md, priority, active, updated_by, updated_at) VALUES (?1, ?2, ?3, '*', ?4, ?5, 100, 1, ?6, ?7)", &[gid.clone().into(), ws_id.into(), s("scope", "global").into(), s("title", "Rule").into(), s("content_md", "").into(), uid.into(), (now as f64).into()]).await;
            serde_json::json!({"id": gid})
        }
        "next_prompt_get" => {
            let rows = db.prepare("SELECT * FROM next_prompts WHERE workspace_id = ?1 AND status = 'queued' ORDER BY priority ASC, created_at ASC LIMIT 20").bind(&[ws_id.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "next_prompt_set" => {
            let id = random_id("npr").await.unwrap_or_else(|_| "npr_0".into());
            let _ = exec_sql(db, "INSERT INTO next_prompts (id, workspace_id, target_agent, title, prompt_md, status, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6, ?7, ?7)", &[id.clone().into(), ws_id.into(), s("target_agent", "*").into(), s("title", "Next").into(), s("prompt_md", "").into(), uid.into(), (now as f64).into()]).await;
            serde_json::json!({"id": id})
        }
        "next_prompt_complete" => {
            let _ = exec_sql(db, "UPDATE next_prompts SET status = 'completed', completed_by = ?1, updated_at = ?2 WHERE id = ?3 AND workspace_id = ?4", &[uid.into(), (now as f64).into(), s("id", "").into(), ws_id.into()]).await;
            serde_json::json!({"completed": true})
        }
        "snippets_list" => {
            let rows = db.prepare("SELECT * FROM saved_snippets WHERE workspace_id = ?1 ORDER BY created_at DESC LIMIT 50").bind(&[ws_id.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "snippets_save" => {
            let id = random_id("snp").await.unwrap_or_else(|_| "snp_0".into());
            let _ = exec_sql(db, "INSERT INTO saved_snippets (id, workspace_id, kind, title, content, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)", &[id.clone().into(), ws_id.into(), s("kind", "prompt").into(), s("title", "Snippet").into(), s("content", "").into(), uid.into(), (now as f64).into()]).await;
            serde_json::json!({"id": id})
        }
        "task_list" => {
            let rows = db.prepare("SELECT * FROM tasks WHERE workspace_id = ?1 ORDER BY updated_at DESC LIMIT 50").bind(&[ws_id.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "task_create" => {
            let id = random_id("tsk").await.unwrap_or_else(|_| "tsk_0".into());
            let _ = exec_sql(db, "INSERT INTO tasks (id, workspace_id, title, status, priority, progress_pct, reporter_id, created_at, updated_at) VALUES (?1, ?2, ?3, 'todo', ?4, 0, ?5, ?6, ?6)", &[id.clone().into(), ws_id.into(), s("title", "Task").into(), s("priority", "medium").into(), uid.into(), (now as f64).into()]).await;
            serde_json::json!({"id": id})
        }
        "task_update_progress" => {
            let _ = exec_sql(db, "UPDATE tasks SET status = ?1, progress_pct = ?2, updated_at = ?3 WHERE id = ?4 AND workspace_id = ?5", &[s("status", "in_progress").into(), (i("progress_pct", 0).clamp(0, 100) as f64).into(), (now as f64).into(), s("id", "").into(), ws_id.into()]).await;
            serde_json::json!({"ok": true})
        }
        "approval_request" => {
            let id = random_id("apr").await.unwrap_or_else(|_| "apr_0".into());
            let title = s("title", "Approval");
            let _ = exec_sql(db, "INSERT INTO approvals (id, workspace_id, target_type, target_id, title, summary, requested_by, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8)", &[id.clone().into(), ws_id.into(), s("target_type", "agent_tool").into(), s("target_id", "").into(), title.clone().into(), s("summary", "").into(), uid.into(), (now as f64).into()]).await;
            bridge.notify(env, ws_id, "approval.requested", &format!("Agent Approval: {title}"), &s("summary", ""), None).await;
            serde_json::json!({"id": id, "status": "pending"})
        }
        "calendar_list" => {
            let rows = db.prepare("SELECT * FROM calendar_events WHERE workspace_id = ?1 ORDER BY starts_at ASC LIMIT 50").bind(&[ws_id.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "calendar_create_event" => {
            let id = random_id("cal").await.unwrap_or_else(|_| "cal_0".into());
            let _ = exec_sql(db, "INSERT INTO calendar_events (id, workspace_id, owner_id, title, starts_at, ends_at, timezone, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)", &[id.clone().into(), ws_id.into(), uid.into(), s("title", "Event").into(), (i("starts_at", now) as f64).into(), (i("ends_at", now + 3600) as f64).into(), s("timezone", "UTC").into(), (now as f64).into()]).await;
            serde_json::json!({"id": id})
        }
        "issue_list" => {
            let rows = db.prepare("SELECT * FROM issues WHERE workspace_id = ?1 ORDER BY updated_at DESC LIMIT 50").bind(&[ws_id.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "wiki_search" => {
            let fts = format!("\"{}\"", s("q", "").replace('"', ""));
            let rows = db.prepare("SELECT page_id, title, snippet(wiki_pages_fts, 3, '[', ']', '...', 20) AS snippet FROM wiki_pages_fts WHERE workspace_id = ?1 AND wiki_pages_fts MATCH ?2 LIMIT 20").bind(&[ws_id.into(), fts.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "mail_list" => {
            let folder = s("folder", "inbox");
            let mbx = s("mailbox_id", "");
            let rows = db.prepare("SELECT id, mailbox_id, folder, from_addr, subject, snippet, is_read, received_at FROM mail_messages WHERE workspace_id = ?1 AND (?2 = '' OR mailbox_id = ?2) AND folder = ?3 ORDER BY received_at DESC LIMIT 30")
                .bind(&[ws_id.into(), mbx.into(), folder.into()]).unwrap().all().await.map(|r| r.results::<serde_json::Value>().unwrap_or_default()).unwrap_or_default();
            serde_json::json!({"items": rows})
        }
        "mail_search" => {
            let mut m = std::collections::BTreeMap::new();
            m.insert("workspace_id".into(), BinVal::Str(ws_id.to_string()));
            m.insert("q".into(), BinVal::Str(s("q", "")));
            m.insert("mailbox_id".into(), BinVal::Str(s("mailbox_id", "")));
            let fake_auth = AuthSession { session_id: String::new(), family_id: String::new(), user_id: uid.to_string(), email: String::new(), display_name: String::new(), role: "super_admin".into(), fp_hash: String::new() };
            let out = crate::handlers::mail::handle(env, Opcode::SearchMail, &BinVal::Map(m), &fake_auth, bridge).await;
            crate::db::bin_to_json(&out)
        }
        "mail_send" => {
            let mut mbx_id = s("mailbox_id", "");
            if mbx_id.is_empty() {
                mbx_id = query_one(db, "SELECT id FROM mailboxes WHERE workspace_id = ?1 ORDER BY is_primary DESC LIMIT 1", &[ws_id.into()]).await.ok().flatten().and_then(|v| v.get_str("id").map(String::from)).unwrap_or_default();
            }
            let mut m = std::collections::BTreeMap::new();
            m.insert("workspace_id".into(), BinVal::Str(ws_id.to_string()));
            m.insert("mailbox_id".into(), BinVal::Str(mbx_id));
            m.insert("to".into(), BinVal::Str(s("to", "")));
            m.insert("subject".into(), BinVal::Str(s("subject", "")));
            m.insert("text_body".into(), BinVal::Str(s("text_body", "")));
            let fake_auth = AuthSession { session_id: String::new(), family_id: String::new(), user_id: uid.to_string(), email: String::new(), display_name: String::new(), role: "super_admin".into(), fp_hash: String::new() };
            let out = crate::handlers::mail::handle(env, Opcode::SendEmail, &BinVal::Map(m), &fake_auth, bridge).await;
            crate::db::bin_to_json(&out)
        }
        "domain_verify_dns" => {
            let mut m = std::collections::BTreeMap::new();
            m.insert("workspace_id".into(), BinVal::Str(ws_id.to_string()));
            m.insert("id".into(), BinVal::Str(s("domain_id", "")));
            let fake_auth = AuthSession { session_id: String::new(), family_id: String::new(), user_id: uid.to_string(), email: String::new(), display_name: String::new(), role: "super_admin".into(), fp_hash: String::new() };
            let out = crate::handlers::mail::handle(env, Opcode::VerifyMailDomain, &BinVal::Map(m), &fake_auth, bridge).await;
            crate::db::bin_to_json(&out)
        }
        "notify_send" => {
            bridge.notify(env, ws_id, &s("event_type", "agent.notify"), &s("title", "Agent Notice"), &s("body", ""), None).await;
            serde_json::json!({"queued": true})
        }
        _ => serde_json::json!({"error": "unknown tool"}),
    }
}
