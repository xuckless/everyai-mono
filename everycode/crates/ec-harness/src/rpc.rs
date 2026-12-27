//! JSON-RPC over lines, as Codex and ACP agents speak it. `T` says what each
//! call was for, so its answer finds its way without a table of ids.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::session::Session;

pub struct Rpc<T> {
    next: u64,
    waiting: HashMap<u64, T>,
}

impl<T> Default for Rpc<T> {
    fn default() -> Self {
        Self {
            next: 1,
            waiting: HashMap::new(),
        }
    }
}

pub struct RpcError {
    pub code: i64,
    pub message: String,
}

pub enum Incoming<T> {
    Reply(T, Result<Value, RpcError>),
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Note {
        method: String,
        params: Value,
    },
}

impl<T> Rpc<T> {
    pub fn call(&mut self, s: &Session, method: &str, params: Value, what: T) {
        s.write(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}));
        self.waiting.insert(self.next, what);
        self.next += 1;
    }

    /// `None` for answers nobody waits for and anything that isn't JSON-RPC.
    pub fn read(&mut self, mut msg: Value) -> Option<Incoming<T>> {
        let id = msg.get("id").filter(|id| !id.is_null()).cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str).map(str::to_owned) else {
            let what = self.waiting.remove(&id?.as_u64()?)?;
            let result = match msg.get("error") {
                Some(e) => Err(RpcError::of(e)),
                None => Ok(msg["result"].take()),
            };
            return Some(Incoming::Reply(what, result));
        };
        let params = msg["params"].take();
        Some(match id {
            Some(id) => Incoming::Request { id, method, params },
            None => Incoming::Note { method, params },
        })
    }
}

impl RpcError {
    fn of(e: &Value) -> Self {
        let mut message = e["message"].as_str().unwrap_or("unknown error").to_owned();
        let detail = [&e["data"], &e["data"]["message"], &e["data"]["details"]]
            .into_iter()
            .find_map(Value::as_str);
        if let Some(detail) = detail.filter(|d| !message.contains(d)) {
            message = format!("{message}: {detail}");
        }
        Self {
            code: e["code"].as_i64().unwrap_or(0),
            message,
        }
    }
}

pub fn notify(s: &Session, method: &str, params: Value) {
    s.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
}

pub fn reply(s: &Session, id: &Value, result: Value) {
    s.write(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

/// The answer to a request everycode has no use for, so nobody waits on it.
pub fn reject(s: &Session, id: &Value, method: &str) {
    let message = format!("everycode doesn't support {method}");
    s.write(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": message}}));
}

/// A request id as our contract's string.
pub fn id_text(id: &Value) -> String {
    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
}
