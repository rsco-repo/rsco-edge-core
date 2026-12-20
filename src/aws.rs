use base64::{engine::general_purpose::STANDARD as B64_STD, Engine as _};
use rsco_proto::sign_aws_request;
use serde::{Deserialize, Serialize};
use worker::{Env, Fetch, Headers, Method, Request, RequestInit};

#[derive(Clone, Debug)]
pub struct AwsCreds {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
    pub region: String,
    pub s3_bucket: String,
    pub lambda_fn: String,
    pub lambda_url: String,
    pub ddb_table: String,
}

impl AwsCreds {
    pub fn read(env: &Env) -> Self {
        let access_key = env
            .secret("AWS_ACCESS_KEY_ID")
            .map(|s| s.to_string())
            .or_else(|_| env.var("AWS_ACCESS_KEY_ID").map(|v| v.to_string()))
            .unwrap_or_default();
        let secret_key = env
            .secret("AWS_SECRET_ACCESS_KEY")
            .map(|s| s.to_string())
            .or_else(|_| env.var("AWS_SECRET_ACCESS_KEY").map(|v| v.to_string()))
            .unwrap_or_default();
        let session_token = env
            .secret("AWS_SESSION_TOKEN")
            .map(|s| s.to_string())
            .ok()
            .filter(|s| !s.trim().is_empty());
        let region = env
            .var("AWS_REGION")
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "ap-south-1".to_string());
        let s3_bucket = env
            .var("AWS_S3_BUCKET")
            .map(|v| v.to_string())
            .unwrap_or_default();
        let lambda_fn = env
            .var("AWS_LAMBDA_FUNCTION")
            .map(|v| v.to_string())
            .unwrap_or_default();
        let lambda_url = env
            .secret("AWS_LAMBDA_URL")
            .map(|s| s.to_string())
            .or_else(|_| env.var("AWS_LAMBDA_URL").map(|v| v.to_string()))
            .unwrap_or_default();
        let ddb_table = env
            .var("AWS_DDB_TABLE")
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "rsco-events".to_string());

        Self {
            access_key: access_key.trim().to_string(),
            secret_key: secret_key.trim().to_string(),
            session_token,
            region: region.trim().to_string(),
            s3_bucket: s3_bucket.trim().to_string(),
            lambda_fn: lambda_fn.trim().to_string(),
            lambda_url: lambda_url.trim().to_string(),
            ddb_table: ddb_table.trim().to_string(),
        }
    }

    pub fn has_iam(&self) -> bool {
        !self.access_key.is_empty() && !self.secret_key.is_empty()
    }
    pub fn has_s3(&self) -> bool {
        self.has_iam() && !self.s3_bucket.is_empty()
    }
    pub fn has_lambda(&self) -> bool {
        !self.lambda_url.is_empty() || (self.has_iam() && !self.lambda_fn.is_empty())
    }
    pub fn has_ddb(&self) -> bool {
        self.has_iam() && !self.ddb_table.is_empty()
    }
}

async fn signed_aws_fetch_extra(
    creds: &AwsCreds,
    service: &str,
    method: Method,
    host: &str,
    path: &str,
    query: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    unix_secs: i64,
) -> std::result::Result<(u16, Vec<u8>), String> {
    let m_str = match method {
        Method::Get => "GET",
        Method::Put => "PUT",
        Method::Post => "POST",
        Method::Delete => "DELETE",
        Method::Head => "HEAD",
        _ => "POST",
    };
    let signed = sign_aws_request(
        &creds.access_key,
        &creds.secret_key,
        creds.session_token.as_deref(),
        &creds.region,
        service,
        m_str,
        host,
        path,
        query,
        extra_headers,
        body,
        unix_secs,
    );

    let url = if query.is_empty() {
        format!("https://{host}{path}")
    } else {
        format!("https://{host}{path}?{query}")
    };

    let hdrs = Headers::new();
    let _ = hdrs.set("Authorization", &signed.authorization);
    let _ = hdrs.set("x-amz-date", &signed.amz_date);
    let _ = hdrs.set("x-amz-content-sha256", &signed.content_sha256);
    if let Some(ref tok) = signed.security_token {
        let _ = hdrs.set("x-amz-security-token", tok);
    }
    for (k, v) in extra_headers {
        let _ = hdrs.set(k, v);
    }

    let mut init = RequestInit::new();
    init.with_method(method);
    init.with_headers(hdrs);
    if !body.is_empty() {
        let arr = js_sys::Uint8Array::from(body);
        init.with_body(Some(arr.into()));
    }

    let req = Request::new_with_init(&url, &init).map_err(|e| format!("cloud req: {e}"))?;
    let mut resp = Fetch::Request(req).send().await.map_err(|e| format!("cloud fetch: {e}"))?;
    let status = resp.status_code();
    let bytes = resp.bytes().await.unwrap_or_default();
    Ok((status, bytes))
}

async fn signed_aws_fetch(
    creds: &AwsCreds,
    service: &str,
    method: Method,
    host: &str,
    path: &str,
    query: &str,
    content_type: Option<&str>,
    body: &[u8],
    unix_secs: i64,
) -> std::result::Result<(u16, Vec<u8>), String> {
    let mut extra = Vec::new();
    if let Some(ct) = content_type {
        extra.push(("content-type", ct));
    }
    let m_str = match method {
        Method::Get => "GET",
        Method::Put => "PUT",
        Method::Post => "POST",
        Method::Delete => "DELETE",
        Method::Head => "HEAD",
        _ => "POST",
    };
    let signed = sign_aws_request(
        &creds.access_key,
        &creds.secret_key,
        creds.session_token.as_deref(),
        &creds.region,
        service,
        m_str,
        host,
        path,
        query,
        &extra,
        body,
        unix_secs,
    );

    let url = if query.is_empty() {
        format!("https://{host}{path}")
    } else {
        format!("https://{host}{path}?{query}")
    };

    let hdrs = Headers::new();
    let _ = hdrs.set("Authorization", &signed.authorization);
    let _ = hdrs.set("x-amz-date", &signed.amz_date);
    let _ = hdrs.set("x-amz-content-sha256", &signed.content_sha256);
    if let Some(ref tok) = signed.security_token {
        let _ = hdrs.set("x-amz-security-token", tok);
    }
    if let Some(ct) = content_type {
        let _ = hdrs.set("Content-Type", ct);
    }

    let mut init = RequestInit::new();
    init.with_method(method);
    init.with_headers(hdrs);
    if !body.is_empty() {
        let arr = js_sys::Uint8Array::from(body);
        init.with_body(Some(arr.into()));
    }

    let req = Request::new_with_init(&url, &init).map_err(|e| format!("aws req: {e}"))?;
    let mut resp = Fetch::Request(req).send().await.map_err(|e| format!("aws fetch: {e}"))?;
    let status = resp.status_code();
    let bytes = resp.bytes().await.unwrap_or_default();
    Ok((status, bytes))
}

#[derive(Serialize)]
struct SesOutboundReq<'a> {
    #[serde(rename = "FromEmailAddress")]
    from_email_address: &'a str,
    #[serde(rename = "Destination")]
    destination: SesDestination<'a>,
    #[serde(rename = "Content")]
    content: SesContent,
    #[serde(rename = "ConfigurationSetName", skip_serializing_if = "Option::is_none")]
    configuration_set_name: Option<&'a str>,
}

#[derive(Serialize)]
struct SesDestination<'a> {
    #[serde(rename = "ToAddresses")]
    to_addresses: &'a [String],
    #[serde(rename = "CcAddresses", skip_serializing_if = "Vec::is_empty")]
    cc_addresses: Vec<String>,
    #[serde(rename = "BccAddresses", skip_serializing_if = "Vec::is_empty")]
    bcc_addresses: Vec<String>,
}

#[derive(Serialize)]
struct SesContent {
    #[serde(rename = "Raw")]
    raw: SesRaw,
}

#[derive(Serialize)]
struct SesRaw {
    #[serde(rename = "Data")]
    data: String,
}

#[derive(Deserialize)]
struct SesSendResp {
    #[serde(rename = "MessageId")]
    message_id: Option<String>,
}

pub async fn ses_send_raw_email(
    env: &Env,
    from_addr: &str,
    to: &[String],
    cc: &[String],
    bcc: &[String],
    raw_mime: &[u8],
    unix_secs: i64,
) -> std::result::Result<String, String> {
    let creds = AwsCreds::read(env);
    if !creds.has_iam() {
        return Err("Mail relay credentials not configured yet".to_string());
    }
    let payload = SesOutboundReq {
        from_email_address: from_addr,
        destination: SesDestination {
            to_addresses: to,
            cc_addresses: cc.to_vec(),
            bcc_addresses: bcc.to_vec(),
        },
        content: SesContent {
            raw: SesRaw {
                data: B64_STD.encode(raw_mime),
            },
        },
        configuration_set_name: Some("rsco-transactional"),
    };
    let json_bytes = serde_json::to_vec(&payload).map_err(|e| format!("ses json: {e}"))?;
    let host = format!("email.{}.amazonaws.com", creds.region);
    let (status, resp_bytes) = signed_aws_fetch(
        &creds,
        "ses",
        Method::Post,
        &host,
        "/v2/email/outbound-emails",
        "",
        Some("application/json"),
        &json_bytes,
        unix_secs,
    )
    .await?;

    if status >= 400 {
        let msg = String::from_utf8_lossy(&resp_bytes);
        return Err(format!("Mail relay HTTP {status}: {msg}"));
    }
    let parsed: SesSendResp = serde_json::from_slice(&resp_bytes).unwrap_or(SesSendResp { message_id: None });
    Ok(parsed.message_id.unwrap_or_else(|| "relay_accepted".to_string()))
}

#[derive(Deserialize)]
struct SesIdentityResp {
    #[serde(rename = "DkimAttributes")]
    dkim_attributes: Option<SesDkimAttrs>,
}

#[derive(Deserialize)]
struct SesDkimAttrs {
    #[serde(rename = "Tokens")]
    tokens: Option<Vec<String>>,
}

/// Automatically provisions a mail domain identity in the relay and returns DKIM tokens.
pub async fn ses_create_domain_identity(
    env: &Env,
    domain: &str,
    mail_from_sub: &str,
    unix_secs: i64,
) -> std::result::Result<Vec<String>, String> {
    let creds = AwsCreds::read(env);
    if !creds.has_iam() {
        return Err("Mail relay credentials not configured".to_string());
    }
    let host = format!("email.{}.amazonaws.com", creds.region);
    let body = serde_json::to_vec(&serde_json::json!({
        "EmailIdentity": domain
    }))
    .map_err(|e| format!("relay json: {e}"))?;
    let (status, resp_bytes) = signed_aws_fetch(
        &creds,
        "ses",
        Method::Post,
        &host,
        "/v2/email/identities",
        "",
        Some("application/json"),
        &body,
        unix_secs,
    )
    .await?;

    let tokens = if status < 300 {
        serde_json::from_slice::<SesIdentityResp>(&resp_bytes)
            .ok()
            .and_then(|r| r.dkim_attributes)
            .and_then(|d| d.tokens)
            .unwrap_or_default()
    } else if status == 409 {
        let (st2, b2) = signed_aws_fetch(
            &creds,
            "ses",
            Method::Get,
            &host,
            &format!("/v2/email/identities/{domain}"),
            "",
            None,
            b"",
            unix_secs,
        )
        .await?;
        if st2 >= 400 {
            return Err(format!("Relay identity lookup HTTP {st2}"));
        }
        serde_json::from_slice::<SesIdentityResp>(&b2)
            .ok()
            .and_then(|r| r.dkim_attributes)
            .and_then(|d| d.tokens)
            .unwrap_or_default()
    } else {
        return Err(format!("Relay identity HTTP {status}: {}", String::from_utf8_lossy(&resp_bytes)));
    };

    if !mail_from_sub.is_empty() {
        let mf_body = serde_json::to_vec(&serde_json::json!({
            "MailFromDomain": format!("{mail_from_sub}.{domain}"),
            "BehaviorOnMxFailure": "USE_DEFAULT_VALUE"
        }))
        .unwrap_or_default();
        let _ = signed_aws_fetch(
            &creds,
            "ses",
            Method::Put,
            &host,
            &format!("/v2/email/identities/{domain}/mail-from"),
            "",
            Some("application/json"),
            &mf_body,
            unix_secs,
        )
        .await;
    }

    Ok(tokens)
}

#[derive(Deserialize)]
struct SesGetIdentityStatusResp {
    #[serde(rename = "VerifiedForSendingStatus")]
    verified: Option<bool>,
}

/// Sends an official SES Sandbox verification link to a test recipient email (or confirms it is already verified).
pub async fn ses_verify_email_identity(
    env: &Env,
    email: &str,
    unix_secs: i64,
) -> std::result::Result<&'static str, String> {
    let creds = AwsCreds::read(env);
    if !creds.has_iam() {
        return Err("Mail relay credentials not configured".to_string());
    }
    let clean = email.trim().to_ascii_lowercase();
    let host = format!("email.{}.amazonaws.com", creds.region);

    let (st_get, body_get) = signed_aws_fetch(
        &creds,
        "ses",
        Method::Get,
        &host,
        &format!("/v2/email/identities/{clean}"),
        "",
        None,
        b"",
        unix_secs,
    )
    .await?;
    if st_get < 300 {
        if let Ok(parsed) = serde_json::from_slice::<SesGetIdentityStatusResp>(&body_get) {
            if parsed.verified == Some(true) {
                return Ok("already_verified");
            }
        }
        // Delete unverified stale identity so AWS re-dispatches a fresh verification email cleanly
        let _ = signed_aws_fetch(
            &creds,
            "ses",
            Method::Delete,
            &host,
            &format!("/v2/email/identities/{clean}"),
            "",
            None,
            b"",
            unix_secs,
        )
        .await;
    }

    let body = serde_json::to_vec(&serde_json::json!({ "EmailIdentity": clean }))
        .map_err(|e| format!("relay json: {e}"))?;
    let (st_post, body_post) = signed_aws_fetch(
        &creds,
        "ses",
        Method::Post,
        &host,
        "/v2/email/identities",
        "",
        Some("application/json"),
        &body,
        unix_secs,
    )
    .await?;
    if st_post >= 400 {
        return Err(format!("Sandbox verify HTTP {st_post}: {}", String::from_utf8_lossy(&body_post)));
    }
    Ok("verification_sent")
}

/// Logs an always-free provisioned DynamoDB event record (`5 RCU / 5 WCU`, 90-day TTL).
pub async fn ddb_put_event(
    env: &Env,
    ws_id: &str,
    event_id: &str,
    event_type: &str,
    actor: &str,
    detail: &str,
    unix_secs: i64,
) -> std::result::Result<(), String> {
    let creds = AwsCreds::read(env);
    if !creds.has_ddb() {
        return Err("Always-free DynamoDB event table credentials not configured".to_string());
    }
    let host = format!("dynamodb.{}.amazonaws.com", creds.region);
    let ttl = unix_secs + 90 * 86_400;
    let body = serde_json::to_vec(&serde_json::json!({
        "TableName": creds.ddb_table,
        "Item": {
            "PK": { "S": format!("WS#{ws_id}") },
            "SK": { "S": format!("{unix_secs}#{event_id}") },
            "event_type": { "S": event_type },
            "actor": { "S": actor },
            "detail": { "S": detail },
            "ttl": { "N": ttl.to_string() }
        }
    }))
    .map_err(|e| format!("ddb json: {e}"))?;
    let (status, resp_bytes) = signed_aws_fetch_extra(
        &creds,
        "dynamodb",
        Method::Post,
        &host,
        "/",
        "",
        &[
            ("content-type", "application/x-amz-json-1.0"),
            ("x-amz-target", "DynamoDB_20120810.PutItem"),
        ],
        &body,
        unix_secs,
    )
    .await?;
    if status >= 400 {
        return Err(format!("EventDB HTTP {status}: {}", String::from_utf8_lossy(&resp_bytes)));
    }
    Ok(())
}

pub async fn store_blob(
    env: &Env,
    key: &str,
    content_type: &str,
    bytes: &[u8],
    unix_secs: i64,
) -> std::result::Result<&'static str, String> {
    let creds = AwsCreds::read(env);
    if creds.has_s3() {
        let host = format!("s3.{}.amazonaws.com", creds.region);
        let path = format!("/{}/{}", creds.s3_bucket, key.trim_start_matches('/'));
        let (status, body) = signed_aws_fetch(
            &creds,
            "s3",
            Method::Put,
            &host,
            &path,
            "",
            Some(content_type),
            bytes,
            unix_secs,
        )
        .await?;
        if status < 400 {
            return Ok("s3");
        }
        return Err(format!("S3 PUT HTTP {status}: {}", String::from_utf8_lossy(&body)));
    }
    let r2 = env.bucket("ASSETS_R2").map_err(|e| format!("R2 binding: {e}"))?;
    r2.put(key, bytes.to_vec())
        .execute()
        .await
        .map_err(|e| format!("R2 put: {e}"))?;
    Ok("r2")
}

pub async fn load_blob(
    env: &Env,
    backend: &str,
    key: &str,
    unix_secs: i64,
) -> std::result::Result<Vec<u8>, String> {
    if backend == "s3" {
        let creds = AwsCreds::read(env);
        if !creds.has_s3() {
            return Err("S3 credentials missing for stored object".to_string());
        }
        let host = format!("s3.{}.amazonaws.com", creds.region);
        let path = format!("/{}/{}", creds.s3_bucket, key.trim_start_matches('/'));
        let (status, body) = signed_aws_fetch(
            &creds,
            "s3",
            Method::Get,
            &host,
            &path,
            "",
            None,
            b"",
            unix_secs,
        )
        .await?;
        if status >= 400 {
            return Err(format!("S3 GET HTTP {status}"));
        }
        return Ok(body);
    }

    let r2 = env.bucket("ASSETS_R2").map_err(|e| format!("R2 binding: {e}"))?;
    let Some(obj) = r2.get(key).execute().await.map_err(|e| format!("R2 get: {e}"))? else {
        return Err("attachment not found in R2".to_string());
    };
    let Some(body) = obj.body() else {
        return Ok(Vec::new());
    };
    body.bytes().await.map_err(|e| format!("R2 bytes: {e}"))
}

pub async fn invoke_lambda(
    env: &Env,
    payload: serde_json::Value,
    unix_secs: i64,
) -> std::result::Result<serde_json::Value, String> {
    let creds = AwsCreds::read(env);
    let body = serde_json::to_vec(&payload).map_err(|e| format!("lambda json: {e}"))?;

    if !creds.lambda_url.is_empty() {
        let hdrs = Headers::new();
        let _ = hdrs.set("Content-Type", "application/json");
        let mut init = RequestInit::new();
        init.with_method(Method::Post);
        init.with_headers(hdrs);
        let arr = js_sys::Uint8Array::from(body.as_slice());
        init.with_body(Some(arr.into()));
        let req = Request::new_with_init(&creds.lambda_url, &init).map_err(|e| format!("lambda url req: {e}"))?;
        let mut resp = Fetch::Request(req).send().await.map_err(|e| format!("lambda url fetch: {e}"))?;
        let status = resp.status_code();
        let bytes = resp.bytes().await.unwrap_or_default();
        if status >= 400 {
            return Err(format!("Lambda URL HTTP {status}: {}", String::from_utf8_lossy(&bytes)));
        }
        return serde_json::from_slice(&bytes).map_err(|e| format!("lambda decode: {e}"));
    }

    if !creds.has_iam() || creds.lambda_fn.is_empty() {
        return Err("Search indexer not configured".to_string());
    }
    let host = format!("lambda.{}.amazonaws.com", creds.region);
    let path = format!("/2015-03-31/functions/{}/invocations", creds.lambda_fn);
    let (status, bytes) = signed_aws_fetch(
        &creds,
        "lambda",
        Method::Post,
        &host,
        &path,
        "",
        Some("application/json"),
        &body,
        unix_secs,
    )
    .await?;
    if status >= 400 {
        return Err(format!("Lambda HTTP {status}: {}", String::from_utf8_lossy(&bytes)));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("lambda decode: {e}"))
}

#[derive(Deserialize)]
struct DohResponse {
    #[serde(rename = "Status")]
    status: i32,
    #[serde(rename = "Answer")]
    answer: Option<Vec<DohAnswer>>,
}

#[derive(Deserialize)]
struct DohAnswer {
    data: String,
}

pub async fn doh_query(name: &str, rtype: &str) -> std::result::Result<Vec<String>, String> {
    let url = format!("https://cloudflare-dns.com/dns-query?name={name}&type={rtype}");
    let hdrs = Headers::new();
    let _ = hdrs.set("Accept", "application/dns-json");
    let mut init = RequestInit::new();
    init.with_method(Method::Get);
    init.with_headers(hdrs);
    let req = Request::new_with_init(&url, &init).map_err(|e| format!("doh req: {e}"))?;
    let mut resp = Fetch::Request(req).send().await.map_err(|e| format!("doh fetch: {e}"))?;
    let parsed: DohResponse = resp.json().await.map_err(|e| format!("doh json: {e}"))?;
    if parsed.status != 0 {
        return Ok(Vec::new());
    }
    Ok(parsed
        .answer
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.data.trim_matches('"').to_string())
        .collect())
}
