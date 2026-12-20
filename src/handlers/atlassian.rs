use crate::db::{exec_sql, map_err, map_ok, query_one, query_rows};
use crate::util::{now_secs, random_id, require_ws_access, HostBridge};
use rsco_proto::{AuthSession, BinVal, Opcode};
use std::collections::BTreeMap;
use worker::Env;

pub async fn handle(env: &Env, opcode: Opcode, payload: &BinVal, auth: &AuthSession, bridge: &dyn HostBridge) -> BinVal {
    let Ok(db) = env.d1("DB") else { return map_err("db error"); };
    let ws_id = payload.get_str("workspace_id").unwrap_or("");
    if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
    let now = now_secs();

    match opcode {
        Opcode::ListProjects => {
            let items = query_rows(&db, "SELECT * FROM projects WHERE workspace_id = ?1 ORDER BY created_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::CreateProject => {
            let key = payload.get_str("key").unwrap_or("RSCO").trim().to_uppercase();
            let name = payload.get_str("name").unwrap_or("Project").trim();
            let Ok(pid) = random_id("prj").await else { return map_err("id"); };
            if let Err(e) = exec_sql(
                &db,
                "INSERT INTO projects (id, workspace_id, key, name, lead_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                &[pid.clone().into(), ws_id.into(), key.into(), name.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await {
                return map_err(&e.to_string());
            }
            map_ok([("id", BinVal::Str(pid))])
        }
        Opcode::ListSprints => {
            let pid = payload.get_str("project_id").unwrap_or("");
            let items = query_rows(&db, "SELECT * FROM sprints WHERE project_id = ?1 ORDER BY created_at DESC", &[pid.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::CreateSprint => {
            let pid = payload.get_str("project_id").unwrap_or("");
            let name = payload.get_str("name").unwrap_or("Sprint 1");
            let goal = payload.get_str("goal").unwrap_or("");
            let Ok(sid) = random_id("spr").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO sprints (id, project_id, name, goal, status, created_at) VALUES (?1, ?2, ?3, ?4, 'active', ?5)",
                &[sid.clone().into(), pid.into(), name.into(), goal.into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(sid))])
        }
        Opcode::ListIssues => {
            let items = query_rows(&db, "SELECT * FROM issues WHERE workspace_id = ?1 ORDER BY updated_at DESC LIMIT 200", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::CreateIssue => {
            let pid = payload.get_str("project_id").unwrap_or("");
            let itype = payload.get_str("issue_type").unwrap_or("task");
            let title = payload.get_str("title").unwrap_or("Issue");
            let desc = payload.get_str("description").unwrap_or("");
            let pri = payload.get_str("priority").unwrap_or("medium");
            let pts = payload.get_i64("story_points").unwrap_or(0);
            let proj = query_one(&db, "SELECT key FROM projects WHERE id = ?1 AND workspace_id = ?2", &[pid.into(), ws_id.into()]).await.ok().flatten();
            let pkey = proj.as_ref().and_then(|v| v.get_str("key")).unwrap_or("RSCO").to_string();
            let cnt = query_one(&db, "SELECT COUNT(*) AS c FROM issues WHERE project_id = ?1", &[pid.into()]).await.ok().flatten().and_then(|v| v.get_i64("c")).unwrap_or(0) + 1;
            let issue_key = format!("{pkey}-{cnt}");
            let Ok(iid) = random_id("iss").await else { return map_err("id"); };
            if let Err(e) = exec_sql(
                &db,
                "INSERT INTO issues (id, project_id, workspace_id, issue_key, issue_type, title, description, status, priority, story_points, reporter_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'backlog', ?8, ?9, ?10, ?11, ?11)",
                &[iid.clone().into(), pid.into(), ws_id.into(), issue_key.clone().into(), itype.into(), title.into(), desc.into(), pri.into(), (pts as f64).into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await {
                return map_err(&e.to_string());
            }
            let _ = exec_sql(
                &db,
                "INSERT INTO issues_fts (issue_id, workspace_id, issue_key, title, description) VALUES (?1, ?2, ?3, ?4, ?5)",
                &[iid.clone().into(), ws_id.into(), issue_key.clone().into(), title.into(), desc.into()],
            ).await;
            bridge.notify(env, ws_id, "issue.created", &format!("{issue_key}: {title}"), desc, None).await;
            map_ok([("id", BinVal::Str(iid)), ("issue_key", BinVal::Str(issue_key))])
        }
        Opcode::TransitionIssue => {
            let id = payload.get_str("id").unwrap_or("");
            let status = payload.get_str("status").unwrap_or("in_progress");
            let _ = exec_sql(&db, "UPDATE issues SET status = ?1, updated_at = ?2 WHERE id = ?3 AND workspace_id = ?4", &[status.into(), (now as f64).into(), id.into(), ws_id.into()]).await;
            bridge.notify(env, ws_id, "issue.moved", &format!("Issue moved -> {status}"), &format!("Issue {id} transitioned by {}", auth.email), None).await;
            map_ok([("status", BinVal::Str(status.into()))])
        }
        Opcode::AddIssueComment => {
            let iid = payload.get_str("issue_id").unwrap_or("");
            let body = payload.get_str("body").unwrap_or("");
            let Ok(cid) = random_id("cmt").await else { return map_err("id"); };
            let _ = exec_sql(&db, "INSERT INTO issue_comments (id, issue_id, author_id, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)", &[cid.clone().into(), iid.into(), auth.user_id.clone().into(), body.into(), (now as f64).into()]).await;
            map_ok([("id", BinVal::Str(cid))])
        }
        Opcode::ListWikiSpaces => {
            let items = query_rows(&db, "SELECT * FROM wiki_spaces WHERE workspace_id = ?1 ORDER BY created_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::CreateWikiSpace => {
            let key = payload.get_str("key").unwrap_or("DOC").trim().to_uppercase();
            let name = payload.get_str("name").unwrap_or("Docs");
            let Ok(sid) = random_id("wsp").await else { return map_err("id"); };
            let _ = exec_sql(&db, "INSERT INTO wiki_spaces (id, workspace_id, key, name, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", &[sid.clone().into(), ws_id.into(), key.into(), name.into(), auth.user_id.clone().into(), (now as f64).into()]).await;
            map_ok([("id", BinVal::Str(sid))])
        }
        Opcode::ListWikiPages => {
            let items = query_rows(&db, "SELECT * FROM wiki_pages WHERE workspace_id = ?1 ORDER BY updated_at DESC LIMIT 200", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::UpsertWikiPage => {
            let space_id = payload.get_str("space_id").unwrap_or("");
            let title = payload.get_str("title").unwrap_or("Untitled");
            let slug = title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>();
            let body_md = payload.get_str("body_md").unwrap_or("");
            let existing = query_one(&db, "SELECT id, version FROM wiki_pages WHERE space_id = ?1 AND slug = ?2 LIMIT 1", &[space_id.into(), slug.clone().into()]).await.ok().flatten();
            let (pid, ver) = if let Some(row) = existing {
                let id = row.get_str("id").unwrap_or("").to_string();
                let v = row.get_i64("version").unwrap_or(1) + 1;
                let _ = exec_sql(&db, "UPDATE wiki_pages SET title = ?1, body_md = ?2, version = ?3, updated_by = ?4, updated_at = ?5 WHERE id = ?6", &[title.into(), body_md.into(), (v as f64).into(), auth.user_id.clone().into(), (now as f64).into(), id.clone().into()]).await;
                let _ = exec_sql(&db, "DELETE FROM wiki_pages_fts WHERE page_id = ?1", &[id.clone().into()]).await;
                (id, v)
            } else {
                let Ok(id) = random_id("wpg").await else { return map_err("id"); };
                let _ = exec_sql(
                    &db,
                    "INSERT INTO wiki_pages (id, space_id, workspace_id, slug, title, body_md, version, author_id, updated_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7, ?8, ?8)",
                    &[id.clone().into(), space_id.into(), ws_id.into(), slug.into(), title.into(), body_md.into(), auth.user_id.clone().into(), (now as f64).into()],
                ).await;
                (id, 1)
            };
            let rid = random_id("wrev").await.unwrap_or_else(|_| "wrev_0".into());
            let _ = exec_sql(&db, "INSERT INTO wiki_revisions (id, page_id, version, body_md, editor_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", &[rid.into(), pid.clone().into(), (ver as f64).into(), body_md.into(), auth.user_id.clone().into(), (now as f64).into()]).await;
            let _ = exec_sql(&db, "INSERT INTO wiki_pages_fts (page_id, workspace_id, title, body_md) VALUES (?1, ?2, ?3, ?4)", &[pid.clone().into(), ws_id.into(), title.into(), body_md.into()]).await;
            map_ok([("id", BinVal::Str(pid)), ("version", BinVal::Int(ver))])
        }
        Opcode::GetWikiHistory => {
            let pid = payload.get_str("page_id").unwrap_or("");
            let items = query_rows(&db, "SELECT * FROM wiki_revisions WHERE page_id = ?1 ORDER BY version DESC", &[pid.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::ListDeployments => {
            let items = query_rows(&db, "SELECT * FROM repo_deployments WHERE workspace_id = ?1 ORDER BY created_at DESC LIMIT 50", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::RecordDeployment => {
            let pid = payload.get_str("project_id").unwrap_or("");
            let repo = payload.get_str("repo_full_name").unwrap_or("");
            let branch = payload.get_str("branch").unwrap_or("main");
            let env_name = payload.get_str("environment").unwrap_or("production");
            let status = payload.get_str("status").unwrap_or("deployed");
            let Ok(did) = random_id("dep").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO repo_deployments (id, project_id, workspace_id, repo_full_name, branch, environment, status, deployed_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                &[did.clone().into(), pid.into(), ws_id.into(), repo.into(), branch.into(), env_name.into(), status.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            bridge.notify(env, ws_id, "repo.deployed", &format!("Deployed {repo} ({branch}) -> {env_name}"), &format!("Status: {status}"), None).await;
            map_ok([("id", BinVal::Str(did))])
        }
        Opcode::SearchAll => {
            let q = payload.get_str("q").unwrap_or("").trim();
            if q.is_empty() {
                return map_ok([("items", BinVal::Arr(vec![]))]);
            }
            let fts_q = format!("\"{}\"", q.replace('"', ""));
            let mut hits = Vec::new();
            for row in query_rows(&db, "SELECT issue_id AS id, issue_key || ' ' || title AS title, snippet(issues_fts, 4, '[', ']', '...', 18) AS snippet FROM issues_fts WHERE workspace_id = ?1 AND issues_fts MATCH ?2 LIMIT 15", &[ws_id.into(), fts_q.clone().into()]).await.unwrap_or_default() {
                if let BinVal::Map(mut m) = row { m.insert("kind".into(), BinVal::Str("issue".into())); hits.push(BinVal::Map(m)); }
            }
            for row in query_rows(&db, "SELECT page_id AS id, title, snippet(wiki_pages_fts, 3, '[', ']', '...', 18) AS snippet FROM wiki_pages_fts WHERE workspace_id = ?1 AND wiki_pages_fts MATCH ?2 LIMIT 15", &[ws_id.into(), fts_q.clone().into()]).await.unwrap_or_default() {
                if let BinVal::Map(mut m) = row { m.insert("kind".into(), BinVal::Str("wiki".into())); hits.push(BinVal::Map(m)); }
            }
            for row in query_rows(&db, "SELECT memory_id AS id, mem_key AS title, snippet(agent_memory_fts, 4, '[', ']', '...', 18) AS snippet FROM agent_memory_fts WHERE workspace_id = ?1 AND agent_memory_fts MATCH ?2 LIMIT 15", &[ws_id.into(), fts_q.into()]).await.unwrap_or_default() {
                if let BinVal::Map(mut m) = row {
                    let mut out = BTreeMap::new();
                    out.insert("kind".into(), BinVal::Str("memory".into()));
                    if let Some(id) = m.remove("id") { out.insert("id".into(), id); }
                    if let Some(t) = m.remove("title") { out.insert("title".into(), t); }
                    if let Some(s) = m.remove("snippet") { out.insert("snippet".into(), s); }
                    hits.push(BinVal::Map(out));
                }
            }
            map_ok([("items", BinVal::Arr(hits))])
        }
        _ => map_err("unsupported atlassian opcode"),
    }
}
