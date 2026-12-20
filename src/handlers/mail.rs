use crate::aws::{
    ddb_put_event, doh_query, invoke_lambda, load_blob, ses_create_domain_identity,
    ses_send_raw_email, ses_verify_email_identity, store_blob, AwsCreds,
};
use crate::db::{exec_sql, map_err, map_ok, query_one, query_rows};
use crate::mail_inbound::ingest_raw_mime;
use crate::util::{now_secs, random_bytes, random_id, require_ws_access, sha256_hex, HostBridge};
use rsco_proto::{build_raw_mime, sanitize_email_html, AuthSession, BinVal, MimeAttachmentInput, Opcode};
use std::collections::BTreeMap;
use worker::Env;

fn parse_addrs(val: &BinVal, key: &str) -> Vec<String> {
    if let Some(arr) = val.get(key).and_then(|v| match v {
        BinVal::Arr(a) => Some(a),
        _ => None,
    }) {
        return arr
            .iter()
            .filter_map(|x| x.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.contains('@'))
            .collect();
    }
    val.get_str(key)
        .unwrap_or("")
        .split([',', ';'])
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.contains('@'))
        .collect()
}

fn is_valid_hostname(d: &str) -> bool {
    if d.len() < 4 || d.len() > 253 || !d.contains('.') || d.starts_with('.') || d.ends_with('.') {
        return false;
    }
    let labels: Vec<&str> = d.split('.').collect();
    if labels.len() < 2 || labels.last().map(|t| t.len() < 2).unwrap_or(true) {
        return false;
    }
    labels.iter().all(|lbl| {
        !lbl.is_empty()
            && lbl.len() <= 63
            && !lbl.starts_with('-')
            && !lbl.ends_with('-')
            && lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn infra_bin(env: &Env) -> BinVal {
    let creds = AwsCreds::read(env);
    let mut m = BTreeMap::new();
    m.insert("aws_region".into(), BinVal::Str(creds.region.clone()));
    m.insert("ses_ready".into(), BinVal::Bool(creds.has_iam()));
    m.insert("s3_ready".into(), BinVal::Bool(creds.has_s3()));
    m.insert("s3_bucket".into(), BinVal::Str(creds.s3_bucket.clone()));
    m.insert("lambda_ready".into(), BinVal::Bool(creds.has_lambda()));
    m.insert("lambda_fn".into(), BinVal::Str(creds.lambda_fn.clone()));
    m.insert("ddb_ready".into(), BinVal::Bool(creds.has_ddb()));
    m.insert("ddb_table".into(), BinVal::Str(creds.ddb_table.clone()));
    m.insert("inbound_mode".into(), BinVal::Str("rsco-edge-ingress".into()));
    m.insert("outbound_mode".into(), BinVal::Str("rsco-mail-relay".into()));
    m.insert("free_startup_mode".into(), BinVal::Bool(true));
    BinVal::Map(m)
}

async fn folder_counts(db: &worker::D1Database, mbx_id: &str) -> BinVal {
    let mut m = BTreeMap::new();
    for f in ["inbox", "sent", "drafts", "archive", "spam", "trash"] {
        let row = query_one(
            db,
            "SELECT COUNT(*) AS c, COALESCE(SUM(CASE WHEN is_read = 0 THEN 1 ELSE 0 END), 0) AS u FROM mail_messages WHERE mailbox_id = ?1 AND folder = ?2",
            &[mbx_id.into(), f.into()],
        )
        .await
        .ok()
        .flatten();
        let total = row.as_ref().and_then(|r| r.get_i64("c")).unwrap_or(0);
        let unread = row.as_ref().and_then(|r| r.get_i64("u")).unwrap_or(0);
        m.insert(format!("{f}_total"), BinVal::Int(total));
        m.insert(format!("{f}_unread"), BinVal::Int(unread));
    }
    let starred = query_one(
        db,
        "SELECT COUNT(*) AS c FROM mail_messages WHERE mailbox_id = ?1 AND is_starred = 1 AND folder <> 'trash'",
        &[mbx_id.into()],
    )
    .await
    .ok()
    .flatten()
    .and_then(|r| r.get_i64("c"))
    .unwrap_or(0);
    m.insert("starred_total".into(), BinVal::Int(starred));
    BinVal::Map(m)
}

pub async fn handle(env: &Env, opcode: Opcode, payload: &BinVal, auth: &AuthSession, bridge: &dyn HostBridge) -> BinVal {
    let Ok(db) = env.d1("DB") else { return map_err("db error"); };
    let now = now_secs();

    match opcode {
        Opcode::MailBootstrap => {
            let workspaces = if auth.role == "super_admin" {
                query_rows(&db, "SELECT id, slug, name, plan_tier FROM workspaces ORDER BY created_at ASC", &[])
                    .await
                    .unwrap_or_default()
            } else {
                query_rows(
                    &db,
                    "SELECT w.id, w.slug, w.name, w.plan_tier, m.role FROM workspaces w INNER JOIN workspace_members m ON m.workspace_id = w.id WHERE m.user_id = ?1 ORDER BY w.created_at ASC",
                    &[auth.user_id.clone().into()],
                )
                .await
                .unwrap_or_default()
            };

            let req_ws = payload.get_str("workspace_id").unwrap_or("");
            let req_slug = payload.get_str("org").unwrap_or("");
            let active_ws = workspaces
                .iter()
                .find(|w| (!req_ws.is_empty() && w.get_str("id") == Some(req_ws)) || (!req_slug.is_empty() && w.get_str("slug") == Some(req_slug)))
                .or_else(|| workspaces.first());

            let active_ws_id = active_ws
                .and_then(|w| w.get_str("id"))
                .unwrap_or("")
                .to_string();
            let active_slug = active_ws
                .and_then(|w| w.get_str("slug"))
                .unwrap_or("rsco")
                .to_string();

            let mailboxes = if active_ws_id.is_empty() {
                Vec::new()
            } else if auth.role == "super_admin" {
                query_rows(&db, "SELECT * FROM mailboxes WHERE workspace_id = ?1 ORDER BY is_primary DESC, address ASC", &[active_ws_id.clone().into()])
                    .await
                    .unwrap_or_default()
            } else {
                query_rows(&db, "SELECT * FROM mailboxes WHERE workspace_id = ?1 AND user_id = ?2 ORDER BY is_primary DESC, address ASC", &[active_ws_id.clone().into(), auth.user_id.clone().into()])
                    .await
                    .unwrap_or_default()
            };

            let req_mbx = payload.get_str("mailbox_id").unwrap_or("");
            let active_mbx_id = mailboxes
                .iter()
                .find(|m| !req_mbx.is_empty() && m.get_str("id") == Some(req_mbx))
                .or_else(|| mailboxes.first())
                .and_then(|m| m.get_str("id"))
                .unwrap_or("")
                .to_string();

            let domains = if active_ws_id.is_empty() {
                Vec::new()
            } else {
                query_rows(&db, "SELECT * FROM mail_domains WHERE workspace_id = ?1 ORDER BY created_at ASC", &[active_ws_id.clone().into()])
                    .await
                    .unwrap_or_default()
            };
            let counts = if active_mbx_id.is_empty() {
                BinVal::Map(BTreeMap::new())
            } else {
                folder_counts(&db, &active_mbx_id).await
            };

            map_ok([
                ("workspaces", BinVal::Arr(workspaces)),
                ("active_workspace_id", BinVal::Str(active_ws_id)),
                ("active_org_slug", BinVal::Str(active_slug)),
                ("mailboxes", BinVal::Arr(mailboxes)),
                ("active_mailbox_id", BinVal::Str(active_mbx_id)),
                ("domains", BinVal::Arr(domains)),
                ("counts", counts),
                ("infra", infra_bin(env)),
            ])
        }

        Opcode::ListMessages => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let mbx_id = payload.get_str("mailbox_id").unwrap_or("");
            let folder = payload.get_str("folder").unwrap_or("inbox");
            let limit = payload.get_i64("limit").unwrap_or(50).clamp(1, 100);
            let offset = payload.get_i64("offset").unwrap_or(0).max(0);

            let items = match folder {
                "starred" => query_rows(
                    &db,
                    "SELECT id, thread_id, direction, folder, from_addr, from_name, to_json, subject, snippet, labels_json, is_read, is_starred, has_attachments, delivery_status, delivery_error, lambda_indexed, received_at FROM mail_messages WHERE workspace_id = ?1 AND mailbox_id = ?2 AND is_starred = 1 AND folder <> 'trash' ORDER BY received_at DESC LIMIT ?3 OFFSET ?4",
                    &[ws_id.into(), mbx_id.into(), (limit as f64).into(), (offset as f64).into()],
                ).await.unwrap_or_default(),
                "unread" => query_rows(
                    &db,
                    "SELECT id, thread_id, direction, folder, from_addr, from_name, to_json, subject, snippet, labels_json, is_read, is_starred, has_attachments, delivery_status, delivery_error, lambda_indexed, received_at FROM mail_messages WHERE workspace_id = ?1 AND mailbox_id = ?2 AND is_read = 0 AND folder = 'inbox' ORDER BY received_at DESC LIMIT ?3 OFFSET ?4",
                    &[ws_id.into(), mbx_id.into(), (limit as f64).into(), (offset as f64).into()],
                ).await.unwrap_or_default(),
                _ => query_rows(
                    &db,
                    "SELECT id, thread_id, direction, folder, from_addr, from_name, to_json, subject, snippet, labels_json, is_read, is_starred, has_attachments, delivery_status, delivery_error, lambda_indexed, received_at FROM mail_messages WHERE workspace_id = ?1 AND mailbox_id = ?2 AND folder = ?3 ORDER BY received_at DESC LIMIT ?4 OFFSET ?5",
                    &[ws_id.into(), mbx_id.into(), folder.into(), (limit as f64).into(), (offset as f64).into()],
                ).await.unwrap_or_default(),
            };
            let counts = folder_counts(&db, mbx_id).await;
            map_ok([("items", BinVal::Arr(items)), ("counts", counts)])
        }

        Opcode::SearchMail => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let mbx_id = payload.get_str("mailbox_id").unwrap_or("");
            let q = payload.get_str("q").unwrap_or("").trim();
            if q.is_empty() {
                return map_ok([("items", BinVal::Arr(Vec::new())), ("backend", BinVal::Str("none".into()))]);
            }

            // Try AWS Lambda S3 full-text indexer first if configured
            if AwsCreds::read(env).has_lambda() {
                if let Ok(res) = invoke_lambda(
                    env,
                    serde_json::json!({
                        "action": "search",
                        "workspace_id": ws_id,
                        "mailbox_id": mbx_id,
                        "q": q,
                        "limit": 40
                    }),
                    now,
                )
                .await
                {
                    if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        if let Some(hits) = res.pointer("/data/hits").and_then(|v| v.as_array()) {
                            let ids: Vec<String> = hits
                                .iter()
                                .filter_map(|h| h.get("message_id").and_then(|s| s.as_str()).map(String::from))
                                .collect();
                            if !ids.is_empty() {
                                let mut out = Vec::new();
                                for mid in ids {
                                    if let Ok(Some(row)) = query_one(
                                        &db,
                                        "SELECT id, thread_id, direction, folder, from_addr, from_name, to_json, subject, snippet, labels_json, is_read, is_starred, has_attachments, delivery_status, lambda_indexed, received_at FROM mail_messages WHERE id = ?1 AND workspace_id = ?2 LIMIT 1",
                                        &[mid.into(), ws_id.into()],
                                    ).await {
                                        out.push(row);
                                    }
                                }
                                return map_ok([("items", BinVal::Arr(out)), ("backend", BinVal::Str("aws-lambda-s3".into()))]);
                            }
                        }
                    }
                }
            }

            // Fallback cleanly to edge D1 FTS5 unicode61 index
            let clean_q = format!("\"{}\"", q.replace('"', ""));
            let items = query_rows(
                &db,
                "SELECT m.id, m.thread_id, m.direction, m.folder, m.from_addr, m.from_name, m.to_json, m.subject, m.snippet, m.labels_json, m.is_read, m.is_starred, m.has_attachments, m.delivery_status, m.lambda_indexed, m.received_at FROM mail_messages m INNER JOIN mail_fts f ON f.message_id = m.id WHERE m.workspace_id = ?1 AND (?2 = '' OR m.mailbox_id = ?2) AND mail_fts MATCH ?3 ORDER BY m.received_at DESC LIMIT 40",
                &[ws_id.into(), mbx_id.into(), clean_q.into()],
            )
            .await
            .unwrap_or_default();
            map_ok([("items", BinVal::Arr(items)), ("backend", BinVal::Str("edge-fts5".into()))])
        }

        Opcode::GetMessage => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let msg_id = payload.get_str("id").unwrap_or("");
            let Ok(Some(msg)) = query_one(
                &db,
                "SELECT * FROM mail_messages WHERE id = ?1 AND workspace_id = ?2 LIMIT 1",
                &[msg_id.into(), ws_id.into()],
            )
            .await
            else {
                return map_err("message not found");
            };
            if msg.get_i64("is_read").unwrap_or(1) == 0 {
                let _ = exec_sql(&db, "UPDATE mail_messages SET is_read = 1 WHERE id = ?1", &[msg_id.into()]).await;
            }
            let thread_id = msg.get_str("thread_id").unwrap_or("");
            let thread_msgs = query_rows(
                &db,
                "SELECT id, direction, from_addr, from_name, to_json, cc_json, subject, snippet, text_body, html_body, is_read, delivery_status, delivery_error, ses_message_id, s3_raw_key, received_at FROM mail_messages WHERE thread_id = ?1 AND workspace_id = ?2 ORDER BY received_at ASC",
                &[thread_id.into(), ws_id.into()],
            )
            .await
            .unwrap_or_default();
            let attachments = query_rows(
                &db,
                "SELECT id, message_id, filename, content_type, size_bytes, sha256_hex, storage_backend, storage_key FROM mail_attachments WHERE workspace_id = ?1 AND message_id IN (SELECT id FROM mail_messages WHERE thread_id = ?2)",
                &[ws_id.into(), thread_id.into()],
            )
            .await
            .unwrap_or_default();

            map_ok([
                ("message", msg),
                ("thread", BinVal::Arr(thread_msgs)),
                ("attachments", BinVal::Arr(attachments)),
            ])
        }

        Opcode::UploadAttachment => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let filename = payload.get_str("filename").unwrap_or("attachment.bin").replace(['/', '\\'], "_");
            let content_type = payload.get_str("content_type").unwrap_or("application/octet-stream");
            let data = match payload.get("bytes") {
                Some(BinVal::Bytes(b)) => b.as_slice(),
                _ => return map_err("attachment bytes missing"),
            };
            if data.len() > 8 * 1024 * 1024 {
                return map_err("attachment exceeds 8 MiB edge limit");
            }
            let att_id = random_id("att").await.unwrap_or_else(|_| format!("att_{now}"));
            let digest = sha256_hex(data);
            let key = format!("tenants/{ws_id}/staged/{att_id}-{filename}");
            let backend = match store_blob(env, &key, content_type, data, now).await {
                Ok(b) => b,
                Err(e) => return map_err(&e),
            };
            map_ok([
                ("id", BinVal::Str(att_id)),
                ("filename", BinVal::Str(filename)),
                ("content_type", BinVal::Str(content_type.to_string())),
                ("size_bytes", BinVal::Int(data.len() as i64)),
                ("sha256_hex", BinVal::Str(digest)),
                ("storage_backend", BinVal::Str(backend.to_string())),
                ("storage_key", BinVal::Str(key)),
            ])
        }

        Opcode::DownloadAttachment => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let att_id = payload.get_str("id").unwrap_or("");
            let Ok(Some(att)) = query_one(
                &db,
                "SELECT filename, content_type, storage_backend, storage_key FROM mail_attachments WHERE id = ?1 AND workspace_id = ?2 LIMIT 1",
                &[att_id.into(), ws_id.into()],
            )
            .await
            else {
                return map_err("attachment not found");
            };
            let backend = att.get_str("storage_backend").unwrap_or("r2");
            let key = att.get_str("storage_key").unwrap_or("");
            match load_blob(env, backend, key, now).await {
                Ok(bytes) => map_ok([
                    ("filename", BinVal::Str(att.get_str("filename").unwrap_or("file").to_string())),
                    ("content_type", BinVal::Str(att.get_str("content_type").unwrap_or("application/octet-stream").to_string())),
                    ("bytes", BinVal::Bytes(bytes)),
                ]),
                Err(e) => map_err(&e),
            }
        }

        Opcode::SaveDraft | Opcode::SendEmail => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let is_draft = opcode == Opcode::SaveDraft;
            let mbx_id = payload.get_str("mailbox_id").unwrap_or("");
            let Ok(Some(mbx)) = query_one(
                &db,
                "SELECT id, address, display_name, user_id FROM mailboxes WHERE id = ?1 AND workspace_id = ?2 LIMIT 1",
                &[mbx_id.into(), ws_id.into()],
            )
            .await
            else {
                return map_err("sender mailbox not found");
            };
            if auth.role != "super_admin" && mbx.get_str("user_id") != Some(auth.user_id.as_str()) {
                return map_err("forbidden mailbox sender");
            }
            let from_addr = mbx.get_str("address").unwrap_or("").to_string();
            let from_name = mbx.get_str("display_name").unwrap_or("").to_string();
            let domain_part = from_addr.split('@').nth(1).unwrap_or("rsco.cc.cd");

            let to = parse_addrs(payload, "to");
            let cc = parse_addrs(payload, "cc");
            let bcc = parse_addrs(payload, "bcc");
            if !is_draft && to.is_empty() && cc.is_empty() && bcc.is_empty() {
                return map_err("at least one recipient email required");
            }

            let subject = payload.get_str("subject").unwrap_or("(No Subject)").trim().to_string();
            let text_body = payload.get_str("text_body").unwrap_or("").to_string();
            let html_body = sanitize_email_html(payload.get_str("html_body").unwrap_or(""));
            let snippet: String = if !text_body.trim().is_empty() {
                text_body.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(180).collect()
            } else {
                subject.clone()
            };
            let in_reply_to = payload.get_str("in_reply_to").unwrap_or("").to_string();
            let existing_draft_id = payload.get_str("draft_id").unwrap_or("");

            // Resolve staged attachments
            let mut staged_atts: Vec<(String, String, String, String, String, Vec<u8>)> = Vec::new();
            if let Some(BinVal::Arr(arr)) = payload.get("attachments") {
                for a in arr {
                    let aid = a.get_str("id").unwrap_or("").to_string();
                    let fname = a.get_str("filename").unwrap_or("file.bin").to_string();
                    let ctype = a.get_str("content_type").unwrap_or("application/octet-stream").to_string();
                    let sb = a.get_str("storage_backend").unwrap_or("r2").to_string();
                    let sk = a.get_str("storage_key").unwrap_or("").to_string();
                    let sha = a.get_str("sha256_hex").unwrap_or("").to_string();
                    if !sk.is_empty() {
                        if let Ok(bytes) = load_blob(env, &sb, &sk, now).await {
                            staged_atts.push((aid, fname, ctype, sb, sha, bytes));
                        }
                    }
                }
            }

            let msg_id = if !existing_draft_id.is_empty() {
                existing_draft_id.to_string()
            } else {
                random_id("msg").await.unwrap_or_else(|_| format!("msg_{now}"))
            };
            let rfc_id = format!("<{msg_id}@{domain_part}>");

            // Find or create thread
            let mut thread_id = payload.get_str("thread_id").unwrap_or("").to_string();
            if thread_id.is_empty() && !in_reply_to.is_empty() {
                if let Ok(Some(t)) = query_one(
                    &db,
                    "SELECT thread_id FROM mail_messages WHERE rfc_message_id = ?1 AND workspace_id = ?2 LIMIT 1",
                    &[in_reply_to.clone().into(), ws_id.into()],
                )
                .await
                {
                    thread_id = t.get_str("thread_id").unwrap_or("").to_string();
                }
            }
            if thread_id.is_empty() {
                thread_id = random_id("thr").await.unwrap_or_else(|_| format!("thr_{now}"));
                let _ = exec_sql(
                    &db,
                    "INSERT INTO mail_threads (id, workspace_id, mailbox_id, subject, last_message_at, message_count) VALUES (?1, ?2, ?3, ?4, ?5, 1)",
                    &[thread_id.clone().into(), ws_id.into(), mbx_id.into(), subject.clone().into(), (now as f64).into()],
                )
                .await;
            } else {
                let _ = exec_sql(
                    &db,
                    "UPDATE mail_threads SET last_message_at = ?1, message_count = message_count + 1 WHERE id = ?2",
                    &[(now as f64).into(), thread_id.clone().into()],
                )
                .await;
            }

            let mime_inputs: Vec<MimeAttachmentInput<'_>> = staged_atts
                .iter()
                .map(|(_, f, ct, _, _, b)| MimeAttachmentInput {
                    filename: f,
                    content_type: ct,
                    bytes: b,
                })
                .collect();
            let raw_mime = build_raw_mime(
                &from_name,
                &from_addr,
                &to,
                &cc,
                Some(&from_addr),
                &subject,
                &text_body,
                &html_body,
                &rfc_id,
                if in_reply_to.is_empty() { None } else { Some(in_reply_to.as_str()) },
                if in_reply_to.is_empty() { None } else { Some(in_reply_to.as_str()) },
                &mime_inputs,
                &msg_id,
            );

            let (folder, direction, delivery_status, ses_id, delivery_err, sandbox_unverified) = if is_draft {
                ("drafts", "draft", "draft", String::new(), String::new(), Vec::new())
            } else {
                // 1. Enforce automated bounce/complaint suppression before sending
                let all_rcpts: Vec<String> = to.iter().chain(cc.iter()).chain(bcc.iter()).cloned().collect();
                for rcpt in &all_rcpts {
                    if let Ok(Some(sup)) = query_one(
                        &db,
                        "SELECT reason FROM mail_suppressions WHERE email = ?1 LIMIT 1",
                        &[rcpt.clone().into()],
                    )
                    .await
                    {
                        let rsn = sup.get_str("reason").unwrap_or("suppressed");
                        return map_err(&format!("Recipient {rcpt} is suppressed ({rsn}) to protect sender reputation."));
                    }
                }

                // 2. Partition local RSCO-hosted recipients vs external internet recipients
                let mut internal_rcpts: Vec<String> = Vec::new();
                let mut ext_to: Vec<String> = Vec::new();
                let mut ext_cc: Vec<String> = Vec::new();
                let mut ext_bcc: Vec<String> = Vec::new();

                for (bucket, kind) in [(&to, "to"), (&cc, "cc"), (&bcc, "bcc")] {
                    for rcpt in bucket {
                        let dom_part = rcpt.split('@').nth(1).unwrap_or("");
                        let is_local = query_one(
                            &db,
                            "SELECT 1 AS ok FROM mail_domains WHERE domain = ?1 AND mx_verified = 1 LIMIT 1",
                            &[dom_part.into()],
                        )
                        .await
                        .ok()
                        .flatten()
                        .is_some();
                        if is_local {
                            internal_rcpts.push(rcpt.clone());
                        } else if kind == "to" {
                            ext_to.push(rcpt.clone());
                        } else if kind == "cc" {
                            ext_cc.push(rcpt.clone());
                        } else {
                            ext_bcc.push(rcpt.clone());
                        }
                    }
                }

                for rcpt in &internal_rcpts {
                    let _ = ingest_raw_mime(env, &from_addr, rcpt, &raw_mime).await;
                }

                if ext_to.is_empty() && ext_cc.is_empty() && ext_bcc.is_empty() {
                    ("sent", "outbound", "delivered", "internal-edge-delivery".to_string(), String::new(), Vec::new())
                } else {
                    let formatted_from = if from_name.is_empty() {
                        from_addr.clone()
                    } else {
                        format!("{from_name} <{from_addr}>")
                    };
                    match ses_send_raw_email(env, &formatted_from, &ext_to, &ext_cc, &ext_bcc, &raw_mime, now).await {
                        Ok(sid) => ("sent", "outbound", "sent", sid, String::new(), Vec::new()),
                        Err(err) => {
                            let mut unverified = Vec::new();
                            if err.contains("not verified") {
                                for r in ext_to.iter().chain(ext_cc.iter()).chain(ext_bcc.iter()) {
                                    if err.contains(r.as_str()) {
                                        unverified.push(r.clone());
                                    }
                                }
                            }
                            let clean_err = if !unverified.is_empty() {
                                format!(
                                    "Outbound relay is in Sandbox verification mode: recipient(s) [{}] are not yet verified. Click 'Verify Recipient in Sandbox' below to send them a 1-click verification email, or retry after SES Production approval.",
                                    unverified.join(", ")
                                )
                            } else {
                                err
                            };
                            ("sent", "outbound", "failed", String::new(), clean_err, unverified)
                        }
                    }
                }
            };

            let raw_s3_key = format!("tenants/{ws_id}/raw/{msg_id}.eml");
            let _ = store_blob(env, &raw_s3_key, "message/rfc822", &raw_mime, now).await;

            if !existing_draft_id.is_empty() {
                let _ = exec_sql(&db, "DELETE FROM mail_messages WHERE id = ?1 AND workspace_id = ?2", &[msg_id.clone().into(), ws_id.into()]).await;
                let _ = exec_sql(&db, "DELETE FROM mail_fts WHERE message_id = ?1", &[msg_id.clone().into()]).await;
            }

            let _ = exec_sql(
                &db,
                "INSERT INTO mail_messages (id, workspace_id, mailbox_id, thread_id, rfc_message_id, in_reply_to, direction, folder, from_addr, from_name, to_json, cc_json, bcc_json, subject, snippet, text_body, html_body, is_read, has_attachments, s3_raw_key, ses_message_id, delivery_status, delivery_error, size_bytes, received_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 1, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?24)",
                &[
                    msg_id.clone().into(),
                    ws_id.into(),
                    mbx_id.into(),
                    thread_id.clone().into(),
                    rfc_id.into(),
                    in_reply_to.into(),
                    direction.into(),
                    folder.into(),
                    from_addr.clone().into(),
                    from_name.into(),
                    serde_json::to_string(&to).unwrap_or_else(|_| "[]".into()).into(),
                    serde_json::to_string(&cc).unwrap_or_else(|_| "[]".into()).into(),
                    serde_json::to_string(&bcc).unwrap_or_else(|_| "[]".into()).into(),
                    subject.clone().into(),
                    snippet.clone().into(),
                    text_body.clone().into(),
                    html_body.into(),
                    (if staged_atts.is_empty() { 0.0 } else { 1.0 }).into(),
                    raw_s3_key.clone().into(),
                    ses_id.clone().into(),
                    delivery_status.into(),
                    delivery_err.clone().into(),
                    (raw_mime.len() as f64).into(),
                    (now as f64).into(),
                ],
            )
            .await;

            for (aid, fname, ctype, sb, sha, bytes) in &staged_atts {
                let att_key = format!("tenants/{ws_id}/att/{msg_id}/{aid}-{fname}");
                let real_sb = store_blob(env, &att_key, ctype, bytes, now).await.unwrap_or("r2");
                let final_sb = if real_sb == "s3" || sb == "r2" { real_sb } else { sb.as_str() };
                let _ = exec_sql(
                    &db,
                    "INSERT INTO mail_attachments (id, workspace_id, message_id, filename, content_type, size_bytes, sha256_hex, storage_backend, storage_key, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    &[
                        aid.clone().into(),
                        ws_id.into(),
                        msg_id.clone().into(),
                        fname.clone().into(),
                        ctype.clone().into(),
                        (bytes.len() as f64).into(),
                        sha.clone().into(),
                        final_sb.into(),
                        att_key.into(),
                        (now as f64).into(),
                    ],
                )
                .await;
            }

            let _ = exec_sql(
                &db,
                "INSERT INTO mail_fts (message_id, workspace_id, mailbox_id, from_addr, subject, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                &[msg_id.clone().into(), ws_id.into(), mbx_id.into(), from_addr.clone().into(), subject.clone().into(), text_body.clone().into()],
            )
            .await;

            if !is_draft {
                if AwsCreds::read(env).has_ddb() {
                    let _ = ddb_put_event(env, ws_id, &msg_id, "mail.sent", &from_addr, &subject, now).await;
                }
                if let Ok(q) = env.queue("NOTIFY_QUEUE") {
                    let _ = q
                        .send(&serde_json::json!({
                            "kind": "aws_index_email",
                            "workspace_id": ws_id,
                            "mailbox_id": mbx_id,
                            "message_id": msg_id,
                            "folder": folder,
                            "from_addr": from_addr,
                            "subject": subject,
                            "body_text": text_body.chars().take(12000).collect::<String>(),
                            "snippet": snippet,
                            "attachment_names": staged_atts.iter().map(|(_, f, ..)| f.clone()).collect::<Vec<_>>(),
                            "raw_s3_key": raw_s3_key,
                            "received_at": now
                        }))
                        .await;
                }
            }

            map_ok([
                ("id", BinVal::Str(msg_id)),
                ("thread_id", BinVal::Str(thread_id)),
                ("delivery_status", BinVal::Str(delivery_status.into())),
                ("ses_message_id", BinVal::Str(ses_id)),
                ("delivery_error", BinVal::Str(delivery_err)),
                (
                    "sandbox_unverified",
                    BinVal::Arr(sandbox_unverified.into_iter().map(BinVal::Str).collect()),
                ),
            ])
        }

        Opcode::MutateMessage => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let msg_id = payload.get_str("id").unwrap_or("");
            let op = payload.get_str("op").unwrap_or("");
            match op {
                "read" => {
                    let val = if payload.get_bool("value").unwrap_or(true) { 1.0 } else { 0.0 };
                    let _ = exec_sql(&db, "UPDATE mail_messages SET is_read = ?1 WHERE id = ?2 AND workspace_id = ?3", &[val.into(), msg_id.into(), ws_id.into()]).await;
                }
                "star" => {
                    let val = if payload.get_bool("value").unwrap_or(true) { 1.0 } else { 0.0 };
                    let _ = exec_sql(&db, "UPDATE mail_messages SET is_starred = ?1 WHERE id = ?2 AND workspace_id = ?3", &[val.into(), msg_id.into(), ws_id.into()]).await;
                }
                "move" => {
                    let folder = payload.get_str("folder").unwrap_or("archive");
                    let _ = exec_sql(&db, "UPDATE mail_messages SET folder = ?1 WHERE id = ?2 AND workspace_id = ?3", &[folder.into(), msg_id.into(), ws_id.into()]).await;
                }
                "delete_forever" => {
                    let _ = exec_sql(&db, "DELETE FROM mail_messages WHERE id = ?1 AND workspace_id = ?2", &[msg_id.into(), ws_id.into()]).await;
                    let _ = exec_sql(&db, "DELETE FROM mail_fts WHERE message_id = ?1", &[msg_id.into()]).await;
                    if AwsCreds::read(env).has_lambda() {
                        let _ = invoke_lambda(env, serde_json::json!({"action": "delete_email", "workspace_id": ws_id, "message_id": msg_id}), now).await;
                    }
                }
                _ => return map_err("unknown mutation"),
            }
            map_ok([("updated", BinVal::Bool(true))])
        }

        Opcode::ListMailDomains => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let items = query_rows(&db, "SELECT * FROM mail_domains WHERE workspace_id = ?1 ORDER BY created_at ASC", &[ws_id.into()])
                .await
                .unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }

        Opcode::AddMailDomain => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            let Ok(role) = require_ws_access(&db, auth, ws_id).await else {
                return map_err("forbidden");
            };
            if role != "owner" && role != "admin" {
                return map_err("admin role required to add domain");
            }
            if let Err(msg) = bridge.can_add_domain(env, &db, ws_id).await {
                return map_err(&msg);
            }
            let domain = payload.get_str("domain").unwrap_or("").trim().trim_end_matches('.').to_ascii_lowercase();
            let mail_from = payload.get_str("mail_from_sub").unwrap_or("bounce").trim().to_ascii_lowercase();
            if !is_valid_hostname(&domain) {
                return map_err("valid domain or subdomain hostname required (e.g. company.com or mail.company.com)");
            }
            let root_domain = env.var("ROOT_DOMAIN").map(|v| v.to_string()).unwrap_or_else(|_| "rsco.cc.cd".into());
            if domain == root_domain && auth.role != "super_admin" {
                return map_err("root platform domain is reserved");
            }
            let suffix = format!(".{root_domain}");
            let is_managed_sub = domain.ends_with(&suffix);
            if is_managed_sub && auth.role != "super_admin" {
                let prefix = domain.strip_suffix(&suffix).unwrap_or("");
                if matches!(prefix, "www" | "mail" | "auth" | "admin" | "app" | "cal" | "wiki" | "nocode" | "sites" | "api" | "mcp" | "_spf" | "bounce" | "mx" | "mx1" | "mx2" | "mx3") || prefix.contains('.') {
                    return map_err("choose a single custom subdomain prefix like yourstartup.rsco.cc.cd");
                }
            }
            if let Ok(Some(_)) = query_one(&db, "SELECT id FROM mail_domains WHERE domain = ?1 LIMIT 1", &[domain.clone().into()]).await {
                return map_err("domain already registered on platform");
            }
            let rb = random_bytes(12).await.unwrap_or_else(|_| vec![1; 12]);
            let verify_tok = if is_managed_sub {
                "rsco-verification=subdomain-verified".to_string()
            } else {
                format!("rsco-verification={}", hex::encode(rb))
            };
            let did = random_id("dom").await.unwrap_or_else(|_| format!("dom_{now}"));
            let region = env.var("AWS_REGION").map(|v| v.to_string()).unwrap_or_else(|_| "ap-south-1".into());
            let dkim_raw = payload.get_str("dkim_tokens_csv").unwrap_or("");
            let mut dkim_tokens: Vec<String> = dkim_raw
                .split([',', '\n', ' '])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if dkim_tokens.is_empty() && !is_managed_sub && AwsCreds::read(env).has_iam() {
                if let Ok(auto_tokens) = ses_create_domain_identity(env, &domain, &mail_from, now).await {
                    dkim_tokens = auto_tokens;
                }
            }
            let dkim_json = serde_json::to_string(&dkim_tokens).unwrap_or_else(|_| "[]".into());
            let auto_flag = if is_managed_sub { 1.0 } else { 0.0 };
            let _ = exec_sql(
                &db,
                "INSERT INTO mail_domains (id, workspace_id, domain, verify_token, txt_verified, mx_verified, dkim_verified, spf_verified, dmarc_verified, mail_from_sub, dkim_tokens_json, outbound_mode, inbound_mode, aws_region, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?5, ?5, ?5, ?6, ?7, 'rsco-mail-relay', 'rsco-edge-ingress', ?8, ?9)",
                &[did.clone().into(), ws_id.into(), domain.clone().into(), verify_tok.clone().into(), auto_flag.into(), mail_from.into(), dkim_json.into(), region.into(), (now as f64).into()],
            )
            .await;
            if AwsCreds::read(env).has_ddb() {
                let _ = ddb_put_event(env, ws_id, &did, "domain.added", &auth.email, &domain, now).await;
            }
            let row = query_one(&db, "SELECT * FROM mail_domains WHERE id = ?1", &[did.into()]).await.ok().flatten().unwrap_or(BinVal::Null);
            map_ok([("domain", row)])
        }

        Opcode::VerifyMailDomain => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let dom_id = payload.get_str("id").unwrap_or("");
            let Ok(Some(dom)) = query_one(
                &db,
                "SELECT * FROM mail_domains WHERE id = ?1 AND workspace_id = ?2 LIMIT 1",
                &[dom_id.into(), ws_id.into()],
            )
            .await
            else {
                return map_err("domain not found");
            };
            let host = dom.get_str("domain").unwrap_or("");
            let verify_tok = dom.get_str("verify_token").unwrap_or("");
            let root_domain = env.var("ROOT_DOMAIN").map(|v| v.to_string()).unwrap_or_else(|_| "rsco.cc.cd".into());

            // Optional DKIM token update submitted in verify call
            let updated_dkim_csv = payload.get_str("dkim_tokens_csv").unwrap_or("").trim();
            let dkim_tokens: Vec<String> = if !updated_dkim_csv.is_empty() {
                let list: Vec<String> = updated_dkim_csv
                    .split([',', '\n', ' '])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let _ = exec_sql(
                    &db,
                    "UPDATE mail_domains SET dkim_tokens_json = ?1 WHERE id = ?2",
                    &[serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()).into(), dom_id.into()],
                )
                .await;
                list
            } else {
                serde_json::from_str(dom.get_str("dkim_tokens_json").unwrap_or("[]")).unwrap_or_default()
            };

            let txt_vals = doh_query(host, "TXT").await.unwrap_or_default();
            let mx_vals = doh_query(host, "MX").await.unwrap_or_default();
            let dmarc_vals = doh_query(&format!("_dmarc.{host}"), "TXT").await.unwrap_or_default();

            let is_managed_sub = host.ends_with(&format!(".{root_domain}")) && verify_tok == "rsco-verification=subdomain-verified";
            let txt_ok = host == root_domain
                || verify_tok == "rsco-verification=root-verified"
                || is_managed_sub
                || txt_vals.iter().any(|t| t.contains(verify_tok));
            let spf_ok = is_managed_sub
                || txt_vals.iter().any(|t| {
                    t.contains("v=spf1")
                        && (t.contains("include:_spf.rsco.cc.cd") || t.contains("include:amazonses.com"))
                });
            let mx_ok = is_managed_sub
                || mx_vals.iter().any(|m| {
                    m.contains("route1.mx.cloudflare.net")
                        || m.contains("mx.cloudflare.net")
                        || m.contains("inbound-smtp.")
                        || m.contains(&root_domain)
                });
            let dmarc_ok = is_managed_sub || dmarc_vals.iter().any(|d| d.contains("v=DMARC1"));

            let mut dkim_hits = 0usize;
            for tok in &dkim_tokens {
                let cname_vals = doh_query(&format!("{tok}._domainkey.{host}"), "CNAME")
                    .await
                    .unwrap_or_default();
                if cname_vals.iter().any(|c| c.contains(&format!("{tok}.dkim.amazonses.com"))) {
                    dkim_hits += 1;
                }
            }
            let dkim_ok = is_managed_sub || (!dkim_tokens.is_empty() && dkim_hits == dkim_tokens.len());

            if AwsCreds::read(env).has_ddb() {
                let _ = ddb_put_event(env, ws_id, dom_id, "domain.verified", &auth.email, &format!("{host} txt={txt_ok} mx={mx_ok} dkim={dkim_ok}"), now).await;
            }

            let _ = exec_sql(
                &db,
                "UPDATE mail_domains SET txt_verified = ?1, mx_verified = ?2, dkim_verified = ?3, spf_verified = ?4, dmarc_verified = ?5, last_checked_at = ?6 WHERE id = ?7",
                &[
                    (if txt_ok { 1.0 } else { 0.0 }).into(),
                    (if mx_ok { 1.0 } else { 0.0 }).into(),
                    (if dkim_ok { 1.0 } else { 0.0 }).into(),
                    (if spf_ok { 1.0 } else { 0.0 }).into(),
                    (if dmarc_ok { 1.0 } else { 0.0 }).into(),
                    (now as f64).into(),
                    dom_id.into(),
                ],
            )
            .await;

            let updated = query_one(&db, "SELECT * FROM mail_domains WHERE id = ?1", &[dom_id.into()]).await.ok().flatten().unwrap_or(BinVal::Null);
            map_ok([
                ("domain", updated),
                ("checks", BinVal::Map({
                    let mut m = BTreeMap::new();
                    m.insert("txt".into(), BinVal::Bool(txt_ok));
                    m.insert("mx".into(), BinVal::Bool(mx_ok));
                    m.insert("dkim".into(), BinVal::Bool(dkim_ok));
                    m.insert("dkim_matched".into(), BinVal::Int(dkim_hits as i64));
                    m.insert("dkim_expected".into(), BinVal::Int(dkim_tokens.len() as i64));
                    m.insert("spf".into(), BinVal::Bool(spf_ok));
                    m.insert("dmarc".into(), BinVal::Bool(dmarc_ok));
                    m
                })),
            ])
        }

        Opcode::ListMailboxes => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let items = query_rows(
                &db,
                "SELECT m.*, u.email AS owner_email FROM mailboxes m INNER JOIN users u ON u.id = m.user_id WHERE m.workspace_id = ?1 ORDER BY m.created_at ASC",
                &[ws_id.into()],
            )
            .await
            .unwrap_or_default();
            map_ok([("items", BinVal::Arr(items))])
        }

        Opcode::CreateMailbox => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            let Ok(role) = require_ws_access(&db, auth, ws_id).await else {
                return map_err("forbidden");
            };
            if role != "owner" && role != "admin" {
                return map_err("admin required to create mailboxes");
            }
            if let Err(msg) = bridge.can_create_mailbox(env, &db, ws_id).await {
                return map_err(&msg);
            }
            let dom_id = payload.get_str("domain_id").unwrap_or("");
            let local_part = payload.get_str("local_part").unwrap_or("").trim().to_ascii_lowercase();
            let display_name = payload.get_str("display_name").unwrap_or(&local_part).trim().to_string();
            let owner_email = payload.get_str("owner_email").unwrap_or("").trim().to_ascii_lowercase();
            let initial_password = payload.get_str("password").unwrap_or("");

            if local_part.is_empty() || !local_part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
                return map_err("valid local_part required (letters, digits, ., _, -)");
            }
            let Ok(Some(dom)) = query_one(&db, "SELECT id, domain FROM mail_domains WHERE id = ?1 AND workspace_id = ?2 LIMIT 1", &[dom_id.into(), ws_id.into()]).await else {
                return map_err("domain not found");
            };
            let host = dom.get_str("domain").unwrap_or("");
            let addr = format!("{local_part}@{host}");
            if let Ok(Some(_)) = query_one(&db, "SELECT id FROM mailboxes WHERE address = ?1 LIMIT 1", &[addr.clone().into()]).await {
                return map_err("mailbox address already exists");
            }

            let target_uid = if owner_email.is_empty() || owner_email == auth.email {
                auth.user_id.clone()
            } else if let Ok(Some(u)) = query_one(&db, "SELECT id FROM users WHERE email = ?1 LIMIT 1", &[owner_email.clone().into()]).await {
                u.get_str("id").unwrap_or(&auth.user_id).to_string()
            } else if initial_password.len() >= 8 {
                let new_uid = random_id("usr").await.unwrap_or_else(|_| format!("usr_{now}"));
                let pw_hash = bridge.hash_password(initial_password).await.unwrap_or_default();
                let _ = exec_sql(
                    &db,
                    "INSERT INTO users (id, email, display_name, password_hash, role, email_verified_at, status, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'user', ?5, 'active', ?5, ?5)",
                    &[new_uid.clone().into(), owner_email.into(), display_name.clone().into(), pw_hash.into(), (now as f64).into()],
                ).await;
                let _ = exec_sql(
                    &db,
                    "INSERT OR IGNORE INTO workspace_members (workspace_id, user_id, role, created_at) VALUES (?1, ?2, 'member', ?3)",
                    &[ws_id.into(), new_uid.clone().into(), (now as f64).into()],
                ).await;
                new_uid
            } else {
                return map_err("user not found; provide 8+ char password to auto-create user");
            };

            let mid = random_id("mbx").await.unwrap_or_else(|_| format!("mbx_{now}"));
            let _ = exec_sql(
                &db,
                "INSERT INTO mailboxes (id, workspace_id, domain_id, user_id, address, local_part, display_name, quota_mb, is_primary, is_catch_all, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 5120, 0, 0, 'active', ?8)",
                &[mid.clone().into(), ws_id.into(), dom_id.into(), target_uid.into(), addr.clone().into(), local_part.into(), display_name.into(), (now as f64).into()],
            )
            .await;
            map_ok([("id", BinVal::Str(mid)), ("address", BinVal::Str(addr))])
        }

        Opcode::UpdateMailbox => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let mid = payload.get_str("id").unwrap_or("");
            if let Some(catch_dom) = payload.get_str("set_catch_all_domain_id") {
                let _ = exec_sql(&db, "UPDATE mailboxes SET is_catch_all = CASE WHEN id = ?1 THEN 1 ELSE 0 END WHERE domain_id = ?2", &[mid.into(), catch_dom.into()]).await;
                let _ = exec_sql(&db, "UPDATE mail_domains SET catch_all_mailbox_id = ?1 WHERE id = ?2 AND workspace_id = ?3", &[mid.into(), catch_dom.into(), ws_id.into()]).await;
            }
            if let Some(status) = payload.get_str("status") {
                let _ = exec_sql(&db, "UPDATE mailboxes SET status = ?1 WHERE id = ?2 AND workspace_id = ?3", &[status.into(), mid.into(), ws_id.into()]).await;
            }
            if let Some(sig) = payload.get_str("signature_html") {
                let _ = exec_sql(&db, "UPDATE mailboxes SET signature_html = ?1 WHERE id = ?2 AND workspace_id = ?3", &[sanitize_email_html(sig).into(), mid.into(), ws_id.into()]).await;
            }
            map_ok([("updated", BinVal::Bool(true))])
        }

        Opcode::ListAliasesAndRules => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let aliases = query_rows(
                &db,
                "SELECT a.*, m.address AS target_address FROM mail_aliases a INNER JOIN mailboxes m ON m.id = a.target_mailbox_id WHERE a.workspace_id = ?1 ORDER BY a.created_at DESC",
                &[ws_id.into()],
            )
            .await
            .unwrap_or_default();
            let rules = query_rows(&db, "SELECT * FROM mail_rules WHERE workspace_id = ?1 ORDER BY priority ASC, created_at DESC", &[ws_id.into()])
                .await
                .unwrap_or_default();
            map_ok([("aliases", BinVal::Arr(aliases)), ("rules", BinVal::Arr(rules))])
        }

        Opcode::SaveAliasOrRule => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let kind = payload.get_str("kind").unwrap_or("alias");
            if kind == "alias" {
                let dom_id = payload.get_str("domain_id").unwrap_or("");
                let local = payload.get_str("local_part").unwrap_or("").trim().to_ascii_lowercase();
                let target_mbx = payload.get_str("target_mailbox_id").unwrap_or("");
                let Ok(Some(dom)) = query_one(&db, "SELECT domain FROM mail_domains WHERE id = ?1 AND workspace_id = ?2 LIMIT 1", &[dom_id.into(), ws_id.into()]).await else {
                    return map_err("domain not found");
                };
                let alias_addr = format!("{local}@{}", dom.get_str("domain").unwrap_or(""));
                let aid = random_id("als").await.unwrap_or_else(|_| format!("als_{now}"));
                let _ = exec_sql(
                    &db,
                    "INSERT INTO mail_aliases (id, workspace_id, domain_id, alias_address, target_mailbox_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    &[aid.clone().into(), ws_id.into(), dom_id.into(), alias_addr.into(), target_mbx.into(), (now as f64).into()],
                ).await;
                return map_ok([("id", BinVal::Str(aid))]);
            }
            let rid = random_id("rul").await.unwrap_or_else(|_| format!("rul_{now}"));
            let name = payload.get_str("name").unwrap_or("Rule");
            let match_field = payload.get_str("match_field").unwrap_or("subject");
            let match_value = payload.get_str("match_value").unwrap_or("");
            let action_kind = payload.get_str("action_kind").unwrap_or("folder");
            let action_value = payload.get_str("action_value").unwrap_or("archive");
            let mbx_id = payload.get_str("mailbox_id").filter(|s| !s.is_empty());
            let _ = exec_sql(
                &db,
                "INSERT INTO mail_rules (id, workspace_id, mailbox_id, name, match_field, match_value, action_kind, action_value, enabled, priority, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, 100, ?9)",
                &[
                    rid.clone().into(),
                    ws_id.into(),
                    mbx_id.map(|s| s.into()).unwrap_or(worker::wasm_bindgen::JsValue::NULL),
                    name.into(),
                    match_field.into(),
                    match_value.into(),
                    action_kind.into(),
                    action_value.into(),
                    (now as f64).into(),
                ],
            )
            .await;
            map_ok([("id", BinVal::Str(rid))])
        }

        Opcode::InfraStatus => map_ok([("infra", infra_bin(env))]),

        Opcode::TestAwsPipeline => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let target = payload.get_str("target").unwrap_or("all");
            let mut results = BTreeMap::new();

            if target == "all" || target == "s3" {
                let probe_key = format!("tenants/{ws_id}/health/probe-{now}.txt");
                let r = store_blob(env, &probe_key, "text/plain", b"rsco-s3-ok", now).await;
                results.insert("storage".into(), BinVal::Str(match r {
                    Ok(b) => format!("ok:{b}:{probe_key}"),
                    Err(e) => format!("err:{e}"),
                }));
            }
            if target == "all" || target == "lambda" {
                let r = invoke_lambda(env, serde_json::json!({"action": "health"}), now).await;
                results.insert("lambda".into(), BinVal::Str(match r {
                    Ok(v) => format!("ok:{}", v.to_string()),
                    Err(e) => format!("err:{e}"),
                }));
            }
            if target == "all" || target == "ddb" {
                let r = ddb_put_event(env, ws_id, &format!("probe_{now}"), "infra.probe", &auth.email, "always-free-dynamodb", now).await;
                results.insert("ddb".into(), BinVal::Str(match r {
                    Ok(()) => "ok:rsco-events".to_string(),
                    Err(e) => format!("err:{e}"),
                }));
            }
            map_ok([("results", BinVal::Map(results)), ("infra", infra_bin(env))])
        }

        Opcode::VerifySandboxRecipient => {
            let ws_id = payload.get_str("workspace_id").unwrap_or("");
            if let Err(e) = require_ws_access(&db, auth, ws_id).await {
                return e;
            }
            let email = payload.get_str("email").unwrap_or("").trim().to_ascii_lowercase();
            if !email.contains('@') || !email.contains('.') || email.len() > 254 {
                return map_err("valid recipient email required");
            }
            if let Ok(Some(sup)) = query_one(
                &db,
                "SELECT reason FROM mail_suppressions WHERE email = ?1 LIMIT 1",
                &[email.clone().into()],
            )
            .await
            {
                let rsn = sup.get_str("reason").unwrap_or("suppressed");
                return map_err(&format!("{email} is suppressed ({rsn})"));
            }
            match ses_verify_email_identity(env, &email, now).await {
                Ok(status) => {
                    if AwsCreds::read(env).has_ddb() {
                        let _ = ddb_put_event(env, ws_id, &format!("vfy_{now}"), "ses.sandbox_verify", &auth.email, &format!("{email}:{status}"), now).await;
                    }
                    map_ok([
                        ("status", BinVal::Str(status.into())),
                        ("email", BinVal::Str(email)),
                    ])
                }
                Err(e) => map_err(&e),
            }
        }

        _ => map_err("unsupported mail opcode"),
    }
}
