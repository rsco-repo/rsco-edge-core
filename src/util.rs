use crate::db::{map_err, query_one};
use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use rsco_proto::{AuthSession, BinVal};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use worker::{D1Database, Env, Headers, Result};

type HmacSha256 = Hmac<Sha256>;

#[async_trait(?Send)]
pub trait HostBridge {
    async fn notify(
        &self,
        env: &Env,
        ws_id: &str,
        event: &str,
        title: &str,
        body: &str,
        to_override: Option<&str>,
    );
    async fn hash_password(&self, password: &str) -> Result<String>;
    async fn can_add_domain(&self, env: &Env, db: &D1Database, ws_id: &str) -> std::result::Result<(), String>;
    async fn can_create_mailbox(&self, env: &Env, db: &D1Database, ws_id: &str) -> std::result::Result<(), String>;
    async fn rate_limit(&self, env: &Env, binding: &str, key: &str) -> bool;
    fn apply_security_headers(&self, headers: &Headers, nonce: &str, is_html: bool) -> Result<()>;
}

pub struct OpenDefaultHost;

#[async_trait(?Send)]
impl HostBridge for OpenDefaultHost {
    async fn notify(
        &self,
        env: &Env,
        ws_id: &str,
        event: &str,
        title: &str,
        body: &str,
        to_override: Option<&str>,
    ) {
        if let Ok(q) = env.queue("NOTIFY_QUEUE") {
            let job = crate::db::NotifyJob {
                workspace_id: ws_id.to_string(),
                event_type: event.to_string(),
                title: title.to_string(),
                body: body.to_string(),
                to_override: to_override.map(str::to_string),
            };
            let _ = q.send(&job).await;
        }
    }

    async fn hash_password(&self, password: &str) -> Result<String> {
        let salt = random_bytes(16).await?;
        let mut h = Sha256::new();
        h.update(&salt);
        h.update(password.as_bytes());
        Ok(format!("oss_sha256${}${}", hex::encode(salt), hex::encode(h.finalize())))
    }

    async fn can_add_domain(&self, _env: &Env, _db: &D1Database, _ws_id: &str) -> std::result::Result<(), String> {
        Ok(())
    }

    async fn can_create_mailbox(&self, _env: &Env, _db: &D1Database, _ws_id: &str) -> std::result::Result<(), String> {
        Ok(())
    }

    async fn rate_limit(&self, env: &Env, binding: &str, key: &str) -> bool {
        match env.rate_limiter(binding) {
            Ok(rl) => rl.limit(key.to_string()).await.map(|o| o.success).unwrap_or(true),
            Err(_) => true,
        }
    }

    fn apply_security_headers(&self, headers: &Headers, nonce: &str, is_html: bool) -> Result<()> {
        headers.set("X-Content-Type-Options", "nosniff")?;
        headers.set("X-Frame-Options", "DENY")?;
        headers.set("Referrer-Policy", "no-referrer")?;
        if is_html {
            headers.set(
                "Content-Security-Policy",
                &format!("default-src 'none'; script-src 'nonce-{nonce}' 'strict-dynamic'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"),
            )?;
            headers.set("Cache-Control", "no-store")?;
        }
        Ok(())
    }
}

pub fn now_secs() -> i64 {
    (js_sys::Date::now() / 1000.0) as i64
}

pub async fn random_bytes(len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    getrandom::getrandom(&mut buf).map_err(|e| worker::Error::RustError(format!("rng: {e}")))?;
    Ok(buf)
}

pub async fn random_id(prefix: &str) -> Result<String> {
    let b = random_bytes(12).await?;
    Ok(format!("{prefix}_{}", hex::encode(b)))
}

pub async fn random_token(prefix: &str) -> Result<String> {
    let b = random_bytes(32).await?;
    Ok(format!("{prefix}_{}", URL_SAFE_NO_PAD.encode(b)))
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

pub fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(data);
    hex::encode(mac.finalize().into_bytes())
}

pub async fn require_ws_access(
    db: &D1Database,
    auth: &AuthSession,
    ws_id: &str,
) -> std::result::Result<String, BinVal> {
    if ws_id.is_empty() {
        return Err(map_err("workspace_id required"));
    }
    if auth.role == "super_admin" {
        return Ok("owner".to_string());
    }
    let m = query_one(
        db,
        "SELECT role FROM workspace_members WHERE workspace_id = ?1 AND user_id = ?2 LIMIT 1",
        &[ws_id.into(), auth.user_id.clone().into()],
    )
    .await
    .map_err(|e| map_err(&e.to_string()))?;
    match m.and_then(|v| v.get_str("role").map(|s| s.to_string())) {
        Some(role) => Ok(role),
        None => Err(map_err("forbidden: not a workspace member")),
    }
}

pub fn user_bin(id: &str, email: &str, name: &str, role: &str) -> BinVal {
    let mut m = BTreeMap::new();
    m.insert("id".into(), BinVal::Str(id.into()));
    m.insert("email".into(), BinVal::Str(email.into()));
    m.insert("display_name".into(), BinVal::Str(name.into()));
    m.insert("role".into(), BinVal::Str(role.into()));
    BinVal::Map(m)
}
