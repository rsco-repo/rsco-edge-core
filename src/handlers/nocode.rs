use crate::db::{exec_sql, map_err, map_ok, query_one, query_rows};
use crate::util::{now_secs, random_id, require_ws_access, HostBridge};
use rsco_proto::{AuthSession, BinVal, Opcode};
use worker::Env;

pub async fn handle(env: &Env, opcode: Opcode, payload: &BinVal, auth: &AuthSession, bridge: &dyn HostBridge) -> BinVal {
    let Ok(db) = env.d1("DB") else { return map_err("db error"); };
    let ws_id = payload.get_str("workspace_id").unwrap_or("");
    if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
    let now = now_secs();

    match opcode {
        Opcode::ListCollections => {
            let items = query_rows(&db, "SELECT * FROM nc_collections WHERE workspace_id = ?1 ORDER BY updated_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::CreateCollection => {
            let slug = payload.get_str("slug").unwrap_or("items").trim().to_lowercase();
            let name = payload.get_str("name").unwrap_or("Items");
            let schema = payload.get_str("schema").unwrap_or("title:text");
            let fields: Vec<serde_json::Value> = schema
                .split(',')
                .filter_map(|p| {
                    let mut it = p.trim().split(':');
                    let fname = it.next()?.trim();
                    if fname.is_empty() { return None; }
                    let ftype = it.next().unwrap_or("text").trim();
                    Some(serde_json::json!({ "name": fname, "type": ftype }))
                })
                .collect();
            let Ok(cid) = random_id("col").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO nc_collections (id, workspace_id, slug, name, schema_json, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                &[cid.clone().into(), ws_id.into(), slug.into(), name.into(), serde_json::to_string(&fields).unwrap_or_else(|_| "[]".into()).into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(cid))])
        }
        Opcode::ListRecords => {
            let col_id = payload.get_str("collection_id").unwrap_or("");
            let items = query_rows(&db, "SELECT * FROM nc_records WHERE collection_id = ?1 AND workspace_id = ?2 ORDER BY created_at DESC LIMIT 200", &[col_id.into(), ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::InsertRecord => {
            let col_id = payload.get_str("collection_id").unwrap_or("");
            let data_json = payload.get_str("data_json").unwrap_or("{}");
            if serde_json::from_str::<serde_json::Value>(data_json).is_err() {
                return map_err("invalid record JSON");
            }
            let Ok(rid) = random_id("rec").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO nc_records (id, collection_id, workspace_id, data_json, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                &[rid.clone().into(), col_id.into(), ws_id.into(), data_json.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            bridge.notify(env, ws_id, "record.inserted", &format!("No-Code record created in {col_id}"), data_json, None).await;
            map_ok([("id", BinVal::Str(rid))])
        }
        Opcode::UpdateRecord => {
            let rid = payload.get_str("id").unwrap_or("");
            let data_json = payload.get_str("data_json").unwrap_or("{}");
            if rid.is_empty() || serde_json::from_str::<serde_json::Value>(data_json).is_err() {
                return map_err("invalid record update");
            }
            let _ = exec_sql(
                &db,
                "UPDATE nc_records SET data_json = ?1, updated_at = ?2 WHERE id = ?3 AND workspace_id = ?4",
                &[data_json.into(), (now as f64).into(), rid.into(), ws_id.into()],
            ).await;
            map_ok([("updated", BinVal::Bool(true))])
        }
        Opcode::DeleteRecord => {
            let rid = payload.get_str("id").unwrap_or("");
            if rid.is_empty() { return map_err("missing record id"); }
            let _ = exec_sql(
                &db,
                "DELETE FROM nc_records WHERE id = ?1 AND workspace_id = ?2",
                &[rid.into(), ws_id.into()],
            ).await;
            map_ok([("deleted", BinVal::Bool(true))])
        }
        Opcode::UpdateCollection => {
            let cid = payload.get_str("id").unwrap_or("");
            if cid.is_empty() { return map_err("missing collection id"); }
            let name_opt = payload.get_str("name").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let schema_json = payload.get_str("schema_json").unwrap_or("");
            if !schema_json.is_empty() && serde_json::from_str::<serde_json::Value>(schema_json).is_err() {
                return map_err("invalid schema JSON");
            }
            if let Some(name) = name_opt {
                if !schema_json.is_empty() {
                    let _ = exec_sql(
                        &db,
                        "UPDATE nc_collections SET name = ?1, schema_json = ?2, updated_at = ?3 WHERE id = ?4 AND workspace_id = ?5",
                        &[name.into(), schema_json.into(), (now as f64).into(), cid.into(), ws_id.into()],
                    ).await;
                } else {
                    let _ = exec_sql(
                        &db,
                        "UPDATE nc_collections SET name = ?1, updated_at = ?2 WHERE id = ?3 AND workspace_id = ?4",
                        &[name.into(), (now as f64).into(), cid.into(), ws_id.into()],
                    ).await;
                }
            } else if !schema_json.is_empty() {
                let _ = exec_sql(
                    &db,
                    "UPDATE nc_collections SET schema_json = ?1, updated_at = ?2 WHERE id = ?3 AND workspace_id = ?4",
                    &[schema_json.into(), (now as f64).into(), cid.into(), ws_id.into()],
                ).await;
            }
            map_ok([("updated", BinVal::Bool(true))])
        }
        Opcode::ListSites => {
            let items = query_rows(&db, "SELECT * FROM nc_sites WHERE workspace_id = ?1 ORDER BY created_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::UpsertSite => {
            let sub = payload.get_str("subdomain").unwrap_or("portal").trim().to_lowercase();
            let title = payload.get_str("title").unwrap_or("Site");
            if let Ok(Some(row)) = query_one(&db, "SELECT id FROM nc_sites WHERE subdomain = ?1 AND workspace_id = ?2", &[sub.clone().into(), ws_id.into()]).await {
                let id = row.get_str("id").unwrap_or("").to_string();
                let _ = exec_sql(&db, "UPDATE nc_sites SET title = ?1 WHERE id = ?2", &[title.into(), id.clone().into()]).await;
                return map_ok([("id", BinVal::Str(id))]);
            }
            let Ok(sid) = random_id("sit").await else { return map_err("id"); };
            if let Err(e) = exec_sql(
                &db,
                "INSERT INTO nc_sites (id, workspace_id, subdomain, title, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                &[sid.clone().into(), ws_id.into(), sub.into(), title.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await {
                return map_err(&e.to_string());
            }
            map_ok([("id", BinVal::Str(sid))])
        }
        Opcode::ListPages => {
            let site_id = payload.get_str("site_id").unwrap_or("");
            let items = query_rows(&db, "SELECT * FROM nc_pages WHERE site_id = ?1 AND workspace_id = ?2", &[site_id.into(), ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::UpsertPage => {
            let site_id = payload.get_str("site_id").unwrap_or("");
            let path = payload.get_str("path").unwrap_or("/");
            let title = payload.get_str("title").unwrap_or("Home");
            let blocks_json = payload.get_str("blocks_json").unwrap_or("[]");
            let custom_css = payload.get_str("custom_css").unwrap_or("");
            let existing = query_one(&db, "SELECT id FROM nc_pages WHERE site_id = ?1 AND path = ?2", &[site_id.into(), path.into()]).await.ok().flatten();
            let pid = if let Some(row) = existing {
                let id = row.get_str("id").unwrap_or("").to_string();
                let _ = exec_sql(
                    &db,
                    "UPDATE nc_pages SET title = ?1, blocks_json = ?2, custom_css = ?3, updated_at = ?4 WHERE id = ?5",
                    &[title.into(), blocks_json.into(), custom_css.into(), (now as f64).into(), id.clone().into()],
                ).await;
                id
            } else {
                let Ok(id) = random_id("pag").await else { return map_err("id"); };
                let _ = exec_sql(
                    &db,
                    "INSERT INTO nc_pages (id, site_id, workspace_id, path, title, blocks_json, custom_css, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    &[id.clone().into(), site_id.into(), ws_id.into(), path.into(), title.into(), blocks_json.into(), custom_css.into(), (now as f64).into()],
                ).await;
                id
            };
            map_ok([("id", BinVal::Str(pid))])
        }
        Opcode::ListAutomations => {
            let items = query_rows(&db, "SELECT * FROM nc_automations WHERE workspace_id = ?1 ORDER BY created_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::CreateAutomation => {
            let name = payload.get_str("name").unwrap_or("Automation");
            let trigger_event = payload.get_str("trigger_event").unwrap_or("*");
            let actions_json = payload.get_str("actions_json").unwrap_or("[]");
            let Ok(aid) = random_id("aut").await else { return map_err("id"); };
            let _ = exec_sql(
                &db,
                "INSERT INTO nc_automations (id, workspace_id, name, trigger_event, actions_json, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                &[aid.clone().into(), ws_id.into(), name.into(), trigger_event.into(), actions_json.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            map_ok([("id", BinVal::Str(aid))])
        }
        _ => map_err("unsupported nocode opcode"),
    }
}
