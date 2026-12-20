use crate::aws::{ddb_put_event, AwsCreds};
use crate::db::{exec_sql, map_err, map_ok, query_one, query_rows};
use crate::util::{now_secs, random_id, require_ws_access, HostBridge};
use rsco_proto::{AuthSession, BinVal, Opcode};
use std::collections::BTreeMap;
use worker::{D1Database, Env};

pub async fn handle_public_booking(
    env: &Env,
    opcode: Opcode,
    payload: &BinVal,
    bridge: &dyn HostBridge,
) -> BinVal {
    let Ok(db) = env.d1("DB") else { return map_err("db error"); };
    let now = now_secs();
    let slug = payload.get_str("slug").unwrap_or("").trim().to_ascii_lowercase();
    if slug.is_empty() {
        return map_err("booking slug required");
    }
    let Ok(Some(link)) = query_one(
        &db,
        "SELECT b.*, w.name AS workspace_name, u.display_name AS host_name, u.email AS host_email FROM booking_links b INNER JOIN workspaces w ON w.id = b.workspace_id INNER JOIN users u ON u.id = b.owner_id WHERE b.slug = ?1 AND b.active = 1 LIMIT 1",
        &[slug.clone().into()],
    )
    .await
    else {
        return map_err("booking page not found or inactive");
    };

    let ws_id = link.get_str("workspace_id").unwrap_or("").to_string();
    let owner_id = link.get_str("owner_id").unwrap_or("").to_string();
    let link_id = link.get_str("id").unwrap_or("").to_string();

    match opcode {
        Opcode::GetPublicBookingPage => {
            let busy = query_rows(
                &db,
                "SELECT starts_at, ends_at FROM calendar_events WHERE workspace_id = ?1 AND starts_at >= ?2 ORDER BY starts_at ASC LIMIT 80",
                &[ws_id.into(), (now as f64).into()],
            )
            .await
            .unwrap_or_default();
            map_ok([("booking", link), ("busy_slots", BinVal::Arr(busy))])
        }
        Opcode::BookAppointment => {
            let guest_name = payload.get_str("guest_name").unwrap_or("Guest").trim();
            let guest_email = payload.get_str("guest_email").unwrap_or("").trim().to_ascii_lowercase();
            let notes = payload.get_str("notes").unwrap_or("");
            let starts_at = payload.get_i64("starts_at").unwrap_or(0);
            let dur_mins = link.get_i64("duration_mins").unwrap_or(30).max(15);
            let ends_at = payload.get_i64("ends_at").unwrap_or(starts_at + dur_mins * 60);
            let tz = payload.get_str("timezone").unwrap_or_else(|| link.get_str("timezone").unwrap_or("UTC"));
            if !guest_email.contains('@') || starts_at <= now {
                return map_err("valid guest email and future start time required");
            }
            if let Ok(Some(_)) = query_one(
                &db,
                "SELECT id FROM calendar_events WHERE workspace_id = ?1 AND owner_id = ?2 AND starts_at < ?3 AND ends_at > ?4 LIMIT 1",
                &[ws_id.clone().into(), owner_id.clone().into(), (ends_at as f64).into(), (starts_at as f64).into()],
            ).await {
                return map_err("selected slot was just booked; please pick another time");
            }
            let Ok(eid) = random_id("cal").await else { return map_err("id"); };
            let Ok(aid) = random_id("apt").await else { return map_err("id"); };
            let title = format!("{}: {}", link.get_str("title").unwrap_or("Meeting"), guest_name);
            let loc = link.get_str("location").unwrap_or("RSCO Meeting Room");
            let att_json = serde_json::to_string(&[&guest_email]).unwrap_or_else(|_| "[]".into());
            let _ = exec_sql(
                &db,
                "INSERT INTO calendar_events (id, workspace_id, owner_id, title, description, location, starts_at, ends_at, timezone, rrule, visibility, meeting_url, attendees_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '', 'workspace', ?6, ?10, ?11, ?11)",
                &[
                    eid.clone().into(),
                    ws_id.clone().into(),
                    owner_id.into(),
                    title.clone().into(),
                    notes.into(),
                    loc.into(),
                    (starts_at as f64).into(),
                    (ends_at as f64).into(),
                    tz.into(),
                    att_json.into(),
                    (now as f64).into(),
                ],
            )
            .await;
            let _ = exec_sql(
                &db,
                "INSERT INTO booking_appointments (id, booking_link_id, workspace_id, calendar_event_id, guest_name, guest_email, notes, starts_at, ends_at, timezone, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'confirmed', ?11)",
                &[
                    aid.clone().into(),
                    link_id.into(),
                    ws_id.clone().into(),
                    eid.clone().into(),
                    guest_name.into(),
                    guest_email.clone().into(),
                    notes.into(),
                    (starts_at as f64).into(),
                    (ends_at as f64).into(),
                    tz.into(),
                    (now as f64).into(),
                ],
            )
            .await;
            bridge.notify(env, &ws_id, "booking.confirmed", &format!("Confirmed: {title}"), &format!("Guest: {guest_name} <{guest_email}>\nLocation: {loc}\nTime: {starts_at} ({tz})\nNotes: {notes}"), Some(&guest_email)).await;
            let host_email = link.get_str("host_email").unwrap_or("");
            if !host_email.is_empty() {
                bridge.notify(env, &ws_id, "booking.confirmed", &format!("New Booking: {title}"), &format!("Guest: {guest_name} <{guest_email}>\nTime: {starts_at} ({tz})"), Some(host_email)).await;
            }
            if AwsCreds::read(env).has_ddb() {
                let _ = ddb_put_event(env, &ws_id, &aid, "booking.confirmed", &guest_email, &title, now).await;
            }
            map_ok([("appointment_id", BinVal::Str(aid)), ("event_id", BinVal::Str(eid))])
        }
        _ => map_err("unsupported public booking opcode"),
    }
}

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
            let desc = payload.get_str("description").unwrap_or("");
            let loc = payload.get_str("location").unwrap_or("");
            let meeting_url = payload.get_str("meeting_url").unwrap_or("");
            let attendees = payload.get_str("attendees_csv").unwrap_or("");
            let att_vec: Vec<String> = attendees.split([',', ';']).map(|s| s.trim().to_ascii_lowercase()).filter(|s| s.contains('@')).collect();
            let att_json = serde_json::to_string(&att_vec).unwrap_or_else(|_| "[]".into());
            let starts_at = payload.get_i64("starts_at").unwrap_or(now);
            let ends_at = payload.get_i64("ends_at").unwrap_or(now + 3600);
            let tz = payload.get_str("timezone").unwrap_or("UTC");
            let rrule = payload.get_str("rrule").unwrap_or("");
            let vis = payload.get_str("visibility").unwrap_or("workspace");
            let Ok(eid) = random_id("cal").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO calendar_events (id, workspace_id, owner_id, title, description, location, starts_at, ends_at, timezone, rrule, visibility, meeting_url, attendees_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
                &[eid.clone().into(), ws_id.into(), auth.user_id.clone().into(), title.into(), desc.into(), loc.into(), (starts_at as f64).into(), (ends_at as f64).into(), tz.into(), rrule.into(), vis.into(), meeting_url.into(), att_json.into(), (now as f64).into()],
            ).await;
            bridge.notify(env, ws_id, "calendar.created", &format!("Calendar: {title}"), &format!("Starts: {starts_at} ({tz})"), None).await;
            for guest in &att_vec {
                bridge.notify(env, ws_id, "calendar.invite", &format!("Invitation: {title}"), &format!("Organizer: {}\nStarts: {starts_at} ({tz})\nLocation: {loc}\n{desc}", auth.email), Some(guest)).await;
            }
            if AwsCreds::read(env).has_ddb() {
                let _ = ddb_put_event(env, ws_id, &eid, "calendar.created", &auth.email, title, now).await;
            }
            map_ok([("id", BinVal::Str(eid))])
        }
        Opcode::UpdateCalendarEvent => {
            let id = payload.get_str("id").unwrap_or("");
            let title = payload.get_str("title").unwrap_or("Event");
            let desc = payload.get_str("description").unwrap_or("");
            let loc = payload.get_str("location").unwrap_or("");
            let starts_at = payload.get_i64("starts_at").unwrap_or(now);
            let ends_at = payload.get_i64("ends_at").unwrap_or(now + 3600);
            let tz = payload.get_str("timezone").unwrap_or("UTC");
            let rrule = payload.get_str("rrule").unwrap_or("");
            let vis = payload.get_str("visibility").unwrap_or("workspace");
            let _ = exec_sql(
                &db,
                "UPDATE calendar_events SET title = ?1, description = ?2, location = ?3, starts_at = ?4, ends_at = ?5, timezone = ?6, rrule = ?7, visibility = ?8, updated_at = ?9 WHERE id = ?10 AND workspace_id = ?11",
                &[title.into(), desc.into(), loc.into(), (starts_at as f64).into(), (ends_at as f64).into(), tz.into(), rrule.into(), vis.into(), (now as f64).into(), id.into(), ws_id.into()],
            ).await;
            map_ok([("updated", BinVal::Bool(true))])
        }
        Opcode::DeleteCalendarEvent => {
            let id = payload.get_str("id").unwrap_or("");
            let _ = exec_sql(&db, "DELETE FROM calendar_events WHERE id = ?1 AND workspace_id = ?2", &[id.into(), ws_id.into()]).await;
            map_ok([("deleted", BinVal::Bool(true))])
        }
        Opcode::ListBookingLinks => {
            let items = query_rows(&db, "SELECT * FROM booking_links WHERE workspace_id = ?1 ORDER BY created_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::SaveBookingLink => {
            let raw_slug = payload.get_str("slug").unwrap_or("").trim().to_ascii_lowercase();
            let slug: String = raw_slug.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            let title = payload.get_str("title").unwrap_or("30 Min Intro Call").trim();
            let dur = payload.get_i64("duration_mins").unwrap_or(30).clamp(15, 240);
            let tz = payload.get_str("timezone").unwrap_or("UTC");
            let loc = payload.get_str("location").unwrap_or("RSCO Meeting Room");
            if slug.len() < 3 {
                return map_err("booking slug must be at least 3 characters (letters, digits, -)");
            }
            let bid = random_id("bkl").await.unwrap_or_else(|_| format!("bkl_{now}"));
            let _ = exec_sql(
                &db,
                "INSERT INTO booking_links (id, workspace_id, owner_id, slug, title, duration_mins, timezone, location, active, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9) ON CONFLICT(slug) DO UPDATE SET title = excluded.title, duration_mins = excluded.duration_mins, timezone = excluded.timezone, location = excluded.location, active = 1 WHERE workspace_id = excluded.workspace_id",
                &[bid.clone().into(), ws_id.into(), auth.user_id.clone().into(), slug.clone().into(), title.into(), (dur as f64).into(), tz.into(), loc.into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(bid)), ("slug", BinVal::Str(slug))])
        }
        Opcode::DeleteBookingLink => {
            let id = payload.get_str("id").unwrap_or("");
            let _ = exec_sql(&db, "DELETE FROM booking_links WHERE id = ?1 AND workspace_id = ?2", &[id.into(), ws_id.into()]).await;
            map_ok([("deleted", BinVal::Bool(true))])
        }
        Opcode::ListAppointments => {
            let items = query_rows(&db, "SELECT * FROM booking_appointments WHERE workspace_id = ?1 ORDER BY starts_at ASC LIMIT 100", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        _ => map_err("unsupported work opcode"),
    }
}
