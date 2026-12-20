use rsco_proto::BinVal;
use serde::Serialize;
use std::collections::BTreeMap;
use worker::{D1Database, Result};

pub fn json_to_bin(v: &serde_json::Value) -> BinVal {
    match v {
        serde_json::Value::Null => BinVal::Null,
        serde_json::Value::Bool(b) => BinVal::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                BinVal::Int(i)
            } else {
                BinVal::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => BinVal::Str(s.clone()),
        serde_json::Value::Array(a) => BinVal::Arr(a.iter().map(json_to_bin).collect()),
        serde_json::Value::Object(m) => {
            let mut out = BTreeMap::new();
            for (k, val) in m {
                out.insert(k.clone(), json_to_bin(val));
            }
            BinVal::Map(out)
        }
    }
}

pub fn bin_to_json(v: &BinVal) -> serde_json::Value {
    match v {
        BinVal::Null => serde_json::Value::Null,
        BinVal::Bool(b) => serde_json::Value::Bool(*b),
        BinVal::Int(i) => serde_json::json!(i),
        BinVal::Float(f) => serde_json::json!(f),
        BinVal::Str(s) => serde_json::Value::String(s.clone()),
        BinVal::Bytes(b) => serde_json::Value::String(hex::encode(b)),
        BinVal::Arr(a) => serde_json::Value::Array(a.iter().map(bin_to_json).collect()),
        BinVal::Map(m) => {
            let mut out = serde_json::Map::new();
            for (k, val) in m {
                out.insert(k.clone(), bin_to_json(val));
            }
            serde_json::Value::Object(out)
        }
    }
}

pub fn map_ok<const N: usize>(pairs: [(&str, BinVal); N]) -> BinVal {
    let mut m = BTreeMap::new();
    m.insert("ok".to_string(), BinVal::Bool(true));
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    BinVal::Map(m)
}

pub fn map_err(msg: &str) -> BinVal {
    let mut m = BTreeMap::new();
    m.insert("ok".to_string(), BinVal::Bool(false));
    m.insert("err".to_string(), BinVal::Str(msg.to_string()));
    BinVal::Map(m)
}

pub async fn query_rows(db: &D1Database, sql: &str, params: &[worker::wasm_bindgen::JsValue]) -> Result<Vec<BinVal>> {
    let res = db.prepare(sql).bind(params)?.all().await?;
    let raw_rows: Vec<serde_json::Value> = res.results()?;
    Ok(raw_rows.iter().map(json_to_bin).collect())
}

pub async fn query_one(db: &D1Database, sql: &str, params: &[worker::wasm_bindgen::JsValue]) -> Result<Option<BinVal>> {
    let res = db.prepare(sql).bind(params)?.first::<serde_json::Value>(None).await?;
    Ok(res.as_ref().map(json_to_bin))
}

pub async fn exec_sql(db: &D1Database, sql: &str, params: &[worker::wasm_bindgen::JsValue]) -> Result<()> {
    db.prepare(sql).bind(params)?.run().await?;
    Ok(())
}

#[derive(Serialize)]
pub struct NotifyJob {
    pub workspace_id: String,
    pub event_type: String,
    pub title: String,
    pub body: String,
    pub to_override: Option<String>,
}
