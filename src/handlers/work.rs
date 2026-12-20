use crate::db::{exec_sql, map_err, map_ok, query_rows};
use crate::util::{now_secs, random_id, require_ws_access, HostBridge};
use rsco_proto::{AuthSession, BinVal, Opcode};
use std::collections::BTreeMap;
use worker::{D1Database, Env};

async fn recompute_task_progress(db: &D1Database, task_id: &str, now: i64) {
    let Ok(items) = query_rows(db, "SELECT weight, completed FROM task_checklist_items WHERE task_id = ?1", &[task_id.into()]).await else {
        return;
    };
    if items.is_empty() {
        return;
    }
    let mut total_w = 0i64;
    let mut done_w = 0i64;
    for item in &items {
        let w = item.get_i64("weight").unwrap_or(1).max(1);
        total_w += w;
        if item.get_i64("completed").unwrap_or(0) != 0 {
            done_w += w;
        }
    }
    let pct = if total_w > 0 { (done_w * 100) / total_w } else { 0 };
    let _ = exec_sql(db, "UPDATE tasks SET progress_pct = ?1, updated_at = ?2 WHERE id = ?3", &[(pct as f64).into(), (now as f64).into(), task_id.into()]).await;
}

pub async fn handle(env: &Env, opcode: Opcode, payload: &BinVal, auth: &AuthSession, bridge: &dyn HostBridge) -> BinVal {
    let Ok(db) = env.d1("DB") else { return map_err("db error"); };
    let ws_id = payload.get_str("workspace_id").unwrap_or("");
    if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
    let now = now_secs();

    match opcode {
        Opcode::ListTasks => {
            let tasks = query_rows(&db, "SELECT * FROM tasks WHERE workspace_id = ?1 ORDER BY updated_at DESC LIMIT 100", &[ws_id.into()]).await.unwrap_or_default();
            let checks = query_rows(&db, "SELECT c.* FROM task_checklist_items c INNER JOIN tasks t ON t.id = c.task_id WHERE t.workspace_id = ?1 ORDER BY c.sort_order ASC", &[ws_id.into()]).await.unwrap_or_default();
            let mut enriched = Vec::with_capacity(tasks.len());
            for t in tasks {
                if let BinVal::Map(mut m) = t {
                    let tid = m.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let list: Vec<BinVal> = checks.iter().filter(|c| c.get_str("task_id") == Some(&tid)).cloned().collect();
                    m.insert("checklist".into(), BinVal::Arr(list));
                    enriched.push(BinVal::Map(m));
                }
            }
            map_ok([("items", BinVal::Arr(enriched))])
        }
        Opcode::CreateTask => {
            let title = payload.get_str("title").unwrap_or("Task").trim();
            let priority = payload.get_str("priority").unwrap_or("medium");
            let req_appr = if payload.get_bool("requires_approval").unwrap_or(false) { 1.0 } else { 0.0 };
            let Ok(tid) = random_id("tsk").await else { return map_err("id"); };
            if let Err(e) = exec_sql(
                &db,
                "INSERT INTO tasks (id, workspace_id, title, status, priority, progress_pct, reporter_id, requires_approval, created_at, updated_at) VALUES (?1, ?2, ?3, 'todo', ?4, 0, ?5, ?6, ?7, ?7)",
                &[tid.clone().into(), ws_id.into(), title.into(), priority.into(), auth.user_id.clone().into(), req_appr.into(), (now as f64).into()],
            ).await {
                return map_err(&e.to_string());
            }
            bridge.notify(env, ws_id, "task.created", &format!("Task created: {title}"), &format!("Created by {} ({priority})", auth.email), None).await;
            map_ok([("id", BinVal::Str(tid))])
        }
        Opcode::UpdateTask => {
            let id = payload.get_str("id").unwrap_or("");
            let status = payload.get_str("status").unwrap_or("in_progress");
            let pct = payload.get_i64("progress_pct").unwrap_or(0).clamp(0, 100);
            let _ = exec_sql(&db, "UPDATE tasks SET status = ?1, progress_pct = ?2, updated_at = ?3 WHERE id = ?4 AND workspace_id = ?5", &[status.into(), (pct as f64).into(), (now as f64).into(), id.into(), ws_id.into()]).await;
            map_ok([("updated", BinVal::Bool(true))])
        }
        Opcode::AddChecklistItem => {
            let tid = payload.get_str("task_id").unwrap_or("");
            let title = payload.get_str("title").unwrap_or("Step").trim();
            let weight = payload.get_i64("weight").unwrap_or(1).max(1);
            let Ok(cid) = random_id("chk").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO task_checklist_items (id, task_id, title, weight, completed, sort_order) VALUES (?1, ?2, ?3, ?4, 0, ?5)",
                &[cid.clone().into(), tid.into(), title.into(), (weight as f64).into(), (now as f64).into()],
            ).await;
            recompute_task_progress(&db, tid, now).await;
            map_ok([("id", BinVal::Str(cid))])
        }
        Opcode::ToggleChecklistItem => {
            let tid = payload.get_str("task_id").unwrap_or("");
            let iid = payload.get_str("item_id").unwrap_or("");
            let completed = if payload.get_bool("completed").unwrap_or(false) { 1.0 } else { 0.0 };
            let _ = exec_sql(
                &db,
                "UPDATE task_checklist_items SET completed = ?1, completed_by = ?2, completed_at = ?3 WHERE id = ?4 AND task_id = ?5",
                &[completed.into(), auth.user_id.clone().into(), (now as f64).into(), iid.into(), tid.into()],
            ).await;
            recompute_task_progress(&db, tid, now).await;
            map_ok([("toggled", BinVal::Bool(true))])
        }
        Opcode::ListApprovals => {
            let items = query_rows(&db, "SELECT * FROM approvals WHERE workspace_id = ?1 ORDER BY created_at DESC LIMIT 100", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::RequestApproval => {
            let target_type = payload.get_str("target_type").unwrap_or("task");
            let target_id = payload.get_str("target_id").unwrap_or("");
            let title = payload.get_str("title").unwrap_or("Approval Request");
            let summary = payload.get_str("summary").unwrap_or("");
            let Ok(aid) = random_id("apr").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO approvals (id, workspace_id, target_type, target_id, title, summary, requested_by, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8)",
                &[aid.clone().into(), ws_id.into(), target_type.into(), target_id.into(), title.into(), summary.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            bridge.notify(env, ws_id, "approval.requested", &format!("Approval needed: {title}"), &format!("Requested by {} on {target_type}:{target_id}\n{summary}", auth.email), None).await;
            map_ok([("id", BinVal::Str(aid))])
        }
        Opcode::DecideApproval => {
            let id = payload.get_str("id").unwrap_or("");
            let status = payload.get_str("status").unwrap_or("approved");
            let note = payload.get_str("note").unwrap_or("");
            let _ = exec_sql(
                &db,
                "UPDATE approvals SET status = ?1, decided_by = ?2, decision_note = ?3, decided_at = ?4 WHERE id = ?5 AND workspace_id = ?6",
                &[status.into(), auth.user_id.clone().into(), note.into(), (now as f64).into(), id.into(), ws_id.into()],
            ).await;
            if status == "approved" {
                let _ = exec_sql(
                    &db,
                    "UPDATE tasks SET status = 'approved', updated_at = ?1 WHERE id = (SELECT target_id FROM approvals WHERE id = ?2 AND target_type = 'task')",
                    &[(now as f64).into(), id.into()],
                ).await;
            }
            bridge.notify(env, ws_id, "approval.decided", &format!("Approval {status}: {id}"), &format!("Decided by {}: {note}", auth.email), None).await;
            map_ok([("decided", BinVal::Bool(true))])
        }
        Opcode::ListCalendarEvents => {
            let items = query_rows(
                &db,
                "SELECT * FROM calendar_events WHERE workspace_id = ?1 AND (visibility <> 'private' OR owner_id = ?2) ORDER BY starts_at ASC LIMIT 200",
                &[ws_id.into(), auth.user_id.clone().into()],
            ).await.unwrap_or_default();
            // Apply busy_only redaction for non-owners
            let out: Vec<BinVal> = items.into_iter().map(|ev| {
                if ev.get_str("visibility") == Some("busy_only") && ev.get_str("owner_id") != Some(&auth.user_id) {
                    let mut m = BTreeMap::new();
                    if let Some(id) = ev.get("id") { m.insert("id".into(), id.clone()); }
                    if let Some(s) = ev.get("starts_at") { m.insert("starts_at".into(), s.clone()); }
                    if let Some(e) = ev.get("ends_at") { m.insert("ends_at".into(), e.clone()); }
                    if let Some(tz) = ev.get("timezone") { m.insert("timezone".into(), tz.clone()); }
                    m.insert("title".into(), BinVal::Str("Busy".into()));
                    m.insert("visibility".into(), BinVal::Str("busy_only".into()));
                    BinVal::Map(m)
                } else {
                    ev
                }
            }).collect();
            map_ok([("items", BinVal::Arr(out))])
        }
        Opcode::CreateCalendarEvent => {
            let title = payload.get_str("title").unwrap_or("Event");
            let starts_at = payload.get_i64("starts_at").unwrap_or(now);
            let ends_at = payload.get_i64("ends_at").unwrap_or(now + 3600);
            let tz = payload.get_str("timezone").unwrap_or("UTC");
            let rrule = payload.get_str("rrule").unwrap_or("");
            let vis = payload.get_str("visibility").unwrap_or("workspace");
            let Ok(eid) = random_id("cal").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO calendar_events (id, workspace_id, owner_id, title, starts_at, ends_at, timezone, rrule, visibility, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                &[eid.clone().into(), ws_id.into(), auth.user_id.clone().into(), title.into(), (starts_at as f64).into(), (ends_at as f64).into(), tz.into(), rrule.into(), vis.into(), (now as f64).into()],
            ).await;
            bridge.notify(env, ws_id, "calendar.created", &format!("Calendar: {title}"), &format!("Starts: {starts_at} ({tz})"), None).await;
            map_ok([("id", BinVal::Str(eid))])
        }
        Opcode::DeleteCalendarEvent => {
            let id = payload.get_str("id").unwrap_or("");
            let _ = exec_sql(&db, "DELETE FROM calendar_events WHERE id = ?1 AND workspace_id = ?2", &[id.into(), ws_id.into()]).await;
            map_ok([("deleted", BinVal::Bool(true))])
        }
        _ => map_err("unsupported work opcode"),
    }
}
