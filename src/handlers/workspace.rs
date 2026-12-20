use crate::db::{exec_sql, map_err, map_ok, query_one, query_rows};
use crate::util::{now_secs, random_id, random_token, require_ws_access, sha256_hex};
use rsco_proto::{AuthSession, BinVal, Opcode};
use worker::Env;

pub async fn handle(env: &Env, opcode: Opcode, payload: &BinVal, auth: &AuthSession) -> BinVal {
    let Ok(db) = env.d1("DB") else { return map_err("db error"); };
    let now = now_secs();
    let root_domain = env.var("ROOT_DOMAIN").map(|v| v.to_string()).unwrap_or_else(|_| "rsco.cc.cd".to_string());

    match opcode {
        Opcode::ListWorkspaces => {
            let items = if auth.role == "super_admin" {
                query_rows(&db, "SELECT id, slug, name, owner_id, plan_tier, created_at FROM workspaces ORDER BY created_at ASC", &[]).await.unwrap_or_default()
            } else {
                query_rows(
                    &db,
                    "SELECT w.id, w.slug, w.name, w.owner_id, w.plan_tier, m.role, w.created_at FROM workspaces w INNER JOIN workspace_members m ON m.workspace_id = w.id WHERE m.user_id = ?1 ORDER BY w.created_at ASC",
                    &[auth.user_id.clone().into()],
                ).await.unwrap_or_default()
            };
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::CreateWorkspace => {
            let name = payload.get_str("name").unwrap_or("Workspace").trim();
            let raw_slug = payload.get_str("slug").unwrap_or("ws").trim().to_lowercase();
            let Ok(wid) = random_id("ws").await else { return map_err("id"); };
            let slug = format!("{raw_slug}-{}", &wid[3..8]);
            if let Err(e) = exec_sql(
                &db,
                "INSERT INTO workspaces (id, slug, name, owner_id, plan_tier, created_at) VALUES (?1, ?2, ?3, ?4, 'free', ?5)",
                &[wid.clone().into(), slug.clone().into(), name.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await {
                return map_err(&e.to_string());
            }
            let _ = exec_sql(
                &db,
                "INSERT INTO workspace_members (workspace_id, user_id, role, created_at) VALUES (?1, ?2, 'owner', ?3)",
                &[wid.clone().into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            let ws = query_one(&db, "SELECT * FROM workspaces WHERE id = ?1", &[wid.into()]).await.ok().flatten().unwrap_or(BinVal::Null);
            map_ok([("workspace", ws)])
        }
        Opcode::ListMembers => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
            let items = query_rows(
                &db,
                "SELECT m.workspace_id, m.user_id, m.role, m.permissions_json, u.email, u.display_name FROM workspace_members m INNER JOIN users u ON u.id = m.user_id WHERE m.workspace_id = ?1",
                &[ws_id.into()],
            ).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::InviteMember => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            let Ok(role) = require_ws_access(&db, auth, ws_id).await else { return map_err("forbidden"); };
            if role != "owner" && role != "admin" {
                return map_err("admin required");
            }
            let email = payload.get_str("email").unwrap_or("").trim().to_lowercase();
            let target_role = payload.get_str("role").unwrap_or("member");
            let Ok(Some(u)) = query_one(&db, "SELECT id FROM users WHERE email = ?1 LIMIT 1", &[email.into()]).await else {
                return map_err("user email not found");
            };
            let uid = u.get_str("id").unwrap_or("").to_string();
            let _ = exec_sql(
                &db,
                "INSERT OR REPLACE INTO workspace_members (workspace_id, user_id, role, invited_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                &[ws_id.into(), uid.into(), target_role.into(), auth.user_id.clone().into(), (now as f64).into()],
            ).await;
            map_ok([("added", BinVal::Bool(true))])
        }
        Opcode::CreateShareGrant => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
            let resource_type = payload.get_str("resource_type").unwrap_or("workspace");
            let resource_id = payload.get_str("resource_id").unwrap_or(ws_id);
            let grantee_type = payload.get_str("grantee_type").unwrap_or("public_link");
            let grantee_id = payload.get_str("grantee_id").unwrap_or("");
            let access_level = payload.get_str("access_level").unwrap_or("read");
            let scope_fields_json = payload.get_str("scope_fields_json").unwrap_or("{}");
            let Ok(gid) = random_id("shr").await else { return map_err("id"); };
            let raw_tok = random_token("sh").await.unwrap_or_else(|_| "sh_0".into());
            let tok_hash = if grantee_type == "public_link" { Some(sha256_hex(raw_tok.as_bytes())) } else { None };
            let _ = exec_sql(
                &db,
                "INSERT INTO share_grants (id, workspace_id, resource_type, resource_id, grantee_type, grantee_id, access_level, scope_fields_json, link_token_hash, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                &[
                    gid.clone().into(),
                    ws_id.into(),
                    resource_type.into(),
                    resource_id.into(),
                    grantee_type.into(),
                    grantee_id.into(),
                    access_level.into(),
                    scope_fields_json.into(),
                    tok_hash.map(|s| s.into()).unwrap_or(worker::wasm_bindgen::JsValue::NULL),
                    auth.user_id.clone().into(),
                    (now as f64).into(),
                ],
            ).await;
            let url = if grantee_type == "public_link" {
                format!("https://{root_domain}/share/{raw_tok}")
            } else {
                String::new()
            };
            map_ok([("id", BinVal::Str(gid)), ("share_url", BinVal::Str(url))])
        }
        Opcode::ListShareGrants => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
            let items = query_rows(&db, "SELECT id, resource_type, resource_id, grantee_type, grantee_id, access_level, scope_fields_json, created_at FROM share_grants WHERE workspace_id = ?1 ORDER BY created_at DESC", &[ws_id.into()]).await.unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }
        Opcode::RevokeShareGrant => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await { return e; }
            let id = payload.get_str("id").unwrap_or("");
            let _ = exec_sql(&db, "DELETE FROM share_grants WHERE id = ?1 AND workspace_id = ?2", &[id.into(), ws_id.into()]).await;
            map_ok([("revoked", BinVal::Bool(true))])
        }
        _ => map_err("unsupported workspace opcode"),
    }
}
