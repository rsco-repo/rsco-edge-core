use crate::aws::store_blob;
use crate::db::{exec_sql, query_one, query_rows};
use crate::util::{now_secs, random_id};
use base64::{engine::general_purpose::STANDARD as B64_STD, Engine as _};
use rsco_proto::parse_raw_email;
use worker::{console_log, Context, Env, ForwardableEmailMessage, Result};

#[derive(serde::Serialize)]
pub struct LambdaIndexQueueJob {
    pub kind: String,
    pub workspace_id: String,
    pub mailbox_id: String,
    pub message_id: String,
    pub folder: String,
    pub from_addr: String,
    pub subject: String,
    pub body_text: String,
    pub snippet: String,
    pub attachment_names: Vec<String>,
    pub raw_s3_key: String,
    pub received_at: i64,
}

async fn resolve_target_mailbox(
    db: &worker::D1Database,
    to_addr: &str,
) -> Option<(String, String, String, String)> {
    let clean = to_addr.trim().to_ascii_lowercase();
    let (_, domain) = clean.split_once('@')?;

    // 1. Exact mailbox match
    if let Ok(Some(row)) = query_one(
        db,
        "SELECT id, workspace_id, domain_id, address FROM mailboxes WHERE address = ?1 AND status = 'active' LIMIT 1",
        &[clean.clone().into()],
    )
    .await
    {
        return Some((
            row.get_str("id").unwrap_or("").to_string(),
            row.get_str("workspace_id").unwrap_or("").to_string(),
            row.get_str("domain_id").unwrap_or("").to_string(),
            row.get_str("address").unwrap_or("").to_string(),
        ));
    }

    // 2. Alias match
    if let Ok(Some(row)) = query_one(
        db,
        "SELECT m.id, m.workspace_id, m.domain_id, m.address FROM mail_aliases a INNER JOIN mailboxes m ON m.id = a.target_mailbox_id WHERE a.alias_address = ?1 AND m.status = 'active' LIMIT 1",
        &[clean.clone().into()],
    )
    .await
    {
        return Some((
            row.get_str("id").unwrap_or("").to_string(),
            row.get_str("workspace_id").unwrap_or("").to_string(),
            row.get_str("domain_id").unwrap_or("").to_string(),
            row.get_str("address").unwrap_or("").to_string(),
        ));
    }

    // 3. Domain catch-all fallback
    if let Ok(Some(row)) = query_one(
        db,
        "SELECT m.id, m.workspace_id, m.domain_id, m.address FROM mail_domains d INNER JOIN mailboxes m ON m.id = d.catch_all_mailbox_id WHERE d.domain = ?1 AND m.status = 'active' LIMIT 1",
        &[domain.into()],
    )
    .await
    {
        return Some((
            row.get_str("id").unwrap_or("").to_string(),
            row.get_str("workspace_id").unwrap_or("").to_string(),
            row.get_str("domain_id").unwrap_or("").to_string(),
            row.get_str("address").unwrap_or("").to_string(),
        ));
    }

    None
}

pub async fn handle_inbound_email(
    message: ForwardableEmailMessage,
    env: Env,
    _ctx: Context,
) -> Result<()> {
    let rcpt = message.to();
    let envelope_from = message.from();
    let raw_bytes = message.raw_bytes().await?;
    if let Err(err) = ingest_raw_mime(&env, &envelope_from, &rcpt, &raw_bytes).await {
        if err.starts_with("550 ") {
            message.set_reject(&err);
            return Ok(());
        }
        return Err(worker::Error::RustError(err));
    }
    Ok(())
}

pub async fn ingest_raw_mime(
    env: &Env,
    envelope_from: &str,
    rcpt: &str,
    raw_bytes: &[u8],
) -> std::result::Result<(), String> {
    let db = env.d1("DB").map_err(|e| e.to_string())?;

    let Some((mailbox_id, workspace_id, _domain_id, mailbox_addr)) =
        resolve_target_mailbox(&db, rcpt).await
    else {
        console_log!("Rejecting inbound email to unknown mailbox: {}", rcpt);
        return Err(format!("550 5.1.1 Unknown recipient mailbox <{rcpt}>"));
    };

    let parsed = parse_raw_email(raw_bytes);
    let now = now_secs();
    let msg_id = random_id("msg").await.unwrap_or_else(|_| format!("msg_{now}"));

    // Evaluate tenant inbound rules (Zoho-style filters)
    let mut folder = "inbox".to_string();
    let mut is_starred = 0.0;
    let mut labels: Vec<String> = Vec::new();
    let from_eff = if parsed.from_addr.is_empty() {
        envelope_from.to_ascii_lowercase()
    } else {
        parsed.from_addr.clone()
    };

    if let Ok(rules) = query_rows(
        &db,
        "SELECT match_field, match_value, action_kind, action_value FROM mail_rules WHERE workspace_id = ?1 AND (mailbox_id IS NULL OR mailbox_id = ?2) AND enabled = 1 ORDER BY priority ASC",
        &[workspace_id.clone().into(), mailbox_id.clone().into()],
    )
    .await
    {
        for r in rules {
            let mf = r.get_str("match_field").unwrap_or("subject");
            let mv = r.get_str("match_value").unwrap_or("").to_ascii_lowercase();
            if mv.is_empty() {
                continue;
            }
            let hay = match mf {
                "from" => from_eff.to_ascii_lowercase(),
                "to" => rcpt.to_ascii_lowercase(),
                _ => parsed.subject.to_ascii_lowercase(),
            };
            if hay.contains(&mv) {
                let ak = r.get_str("action_kind").unwrap_or("folder");
                let av = r.get_str("action_value").unwrap_or("inbox");
                match ak {
                    "folder" => folder = av.to_string(),
                    "trash" => folder = "trash".to_string(),
                    "star" => is_starred = 1.0,
                    "label" => labels.push(av.to_string()),
                    _ => {}
                }
            }
        }
    }

    // Thread lookup by In-Reply-To / References
    let mut thread_id = String::new();
    if !parsed.in_reply_to.is_empty() {
        if let Ok(Some(t)) = query_one(
            &db,
            "SELECT thread_id FROM mail_messages WHERE workspace_id = ?1 AND mailbox_id = ?2 AND rfc_message_id = ?3 LIMIT 1",
            &[workspace_id.clone().into(), mailbox_id.clone().into(), parsed.in_reply_to.clone().into()],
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
            &[thread_id.clone().into(), workspace_id.clone().into(), mailbox_id.clone().into(), parsed.subject.clone().into(), (now as f64).into()],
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

    // Persist raw RFC5322 email to S3 (with R2 fallback)
    let raw_key = format!("tenants/{workspace_id}/raw/{msg_id}.eml");
    let _ = store_blob(&env, &raw_key, "message/rfc822", &raw_bytes, now).await;

    // Persist parsed attachments to S3 (with R2 fallback)
    let mut att_names = Vec::new();
    for att in &parsed.attachments {
        let att_id = random_id("att").await.unwrap_or_else(|_| format!("att_{now}"));
        let safe_name = att.filename.replace(['/', '\\'], "_");
        let att_key = format!("tenants/{workspace_id}/att/{msg_id}/{att_id}-{safe_name}");
        let backend = store_blob(&env, &att_key, &att.content_type, &att.bytes, now)
            .await
            .unwrap_or("r2");
        let _ = exec_sql(
            &db,
            "INSERT INTO mail_attachments (id, workspace_id, message_id, filename, content_type, size_bytes, sha256_hex, storage_backend, storage_key, content_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            &[
                att_id.into(),
                workspace_id.clone().into(),
                msg_id.clone().into(),
                att.filename.clone().into(),
                att.content_type.clone().into(),
                (att.size_bytes as f64).into(),
                att.sha256_hex.clone().into(),
                backend.into(),
                att_key.into(),
                att.content_id.clone().into(),
                (now as f64).into(),
            ],
        )
        .await;
        att_names.push(att.filename.clone());
    }

    let to_list = if parsed.to_addrs.is_empty() {
        vec![mailbox_addr]
    } else {
        parsed.to_addrs.clone()
    };
    let to_json = serde_json::to_string(&to_list).unwrap_or_else(|_| "[]".into());
    let cc_json = serde_json::to_string(&parsed.cc_addrs).unwrap_or_else(|_| "[]".into());
    let labels_json = serde_json::to_string(&labels).unwrap_or_else(|_| "[]".into());

    let _ = exec_sql(
        &db,
        "INSERT INTO mail_messages (id, workspace_id, mailbox_id, thread_id, rfc_message_id, in_reply_to, direction, folder, from_addr, from_name, to_json, cc_json, reply_to, subject, snippet, text_body, html_body, labels_json, is_read, is_starred, has_attachments, s3_raw_key, delivery_status, size_bytes, received_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'inbound', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 0, ?18, ?19, ?20, 'delivered', ?21, ?22, ?22)",
        &[
            msg_id.clone().into(),
            workspace_id.clone().into(),
            mailbox_id.clone().into(),
            thread_id.into(),
            parsed.message_id.clone().into(),
            parsed.in_reply_to.clone().into(),
            folder.clone().into(),
            from_eff.clone().into(),
            parsed.from_name.clone().into(),
            to_json.into(),
            cc_json.into(),
            parsed.reply_to.clone().into(),
            parsed.subject.clone().into(),
            parsed.snippet.clone().into(),
            parsed.text_body.clone().into(),
            parsed.html_body.clone().into(),
            labels_json.into(),
            is_starred.into(),
            (if parsed.attachments.is_empty() { 0.0 } else { 1.0 }).into(),
            raw_key.clone().into(),
            (raw_bytes.len() as f64).into(),
            (now as f64).into(),
        ],
    )
    .await;

    let _ = exec_sql(
        &db,
        "UPDATE mailboxes SET used_bytes = used_bytes + ?1 WHERE id = ?2",
        &[(raw_bytes.len() as f64).into(), mailbox_id.clone().into()],
    )
    .await;

    let _ = exec_sql(
        &db,
        "INSERT INTO mail_fts (message_id, workspace_id, mailbox_id, from_addr, subject, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        &[
            msg_id.clone().into(),
            workspace_id.clone().into(),
            mailbox_id.clone().into(),
            from_eff.clone().into(),
            parsed.subject.clone().into(),
            parsed.text_body.clone().into(),
        ],
    )
    .await;

    if crate::aws::AwsCreds::read(env).has_ddb() {
        let _ = crate::aws::ddb_put_event(env, &workspace_id, &msg_id, "mail.received", &from_eff, &parsed.subject, now).await;
    }
    if let Ok(q) = env.queue("NOTIFY_QUEUE") {
        let _ = q
            .send(&serde_json::json!({
                "kind": "aws_index_email",
                "workspace_id": workspace_id,
                "mailbox_id": mailbox_id,
                "message_id": msg_id,
                "folder": folder,
                "from_addr": from_eff,
                "subject": parsed.subject,
                "body_text": parsed.text_body.chars().take(12000).collect::<String>(),
                "snippet": parsed.snippet,
                "attachment_names": att_names,
                "raw_s3_key": raw_key,
                "raw_b64": if raw_bytes.len() <= 200_000 { B64_STD.encode(&raw_bytes) } else { String::new() },
                "received_at": now
            }))
            .await;
    }

    Ok(())
}
