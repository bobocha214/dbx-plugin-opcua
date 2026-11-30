//! MCP tool bridge for the DBX built-in AI agent and the external `dbx` MCP server.
//!
//! The host calls the same two JSON-RPC methods for both surfaces:
//!   * `mcp/tools` — pure discovery. Must never open a session or touch a PLC.
//!   * `mcp/call`  — `{ tool, arguments, lifecycle? }` -> MCP `CallToolResult`.
//!
//! Two connection modes:
//!   * host lifecycle — `lifecycle` carries the DBX-resolved connection (secrets included);
//!     arguments never need addresses or credentials.
//!   * plugin-managed device — `arguments.device_id` selects a device from our own
//!     registry (see `devices.rs`), built by `add_device` / `configure_device`.
//! This lets AI/MCP manage multiple IPs and read/write points without the DBX
//! connection center, while reusing the sidecar's existing OPC UA handlers.

use crate::devices::Devices;
use crate::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Host compacts results before giving them to a model; keep our own ceiling too.
const MAX_RESULT_BYTES: usize = 192 * 1024;
/// `browse` in MCP mode is intentionally bounded — the UI handler walks every
/// continuation point, which is far too much text for a model context.
const BROWSE_LIMIT: usize = 200;
const PREVIEW_TTL: Duration = Duration::from_secs(300);
const MAX_READ_MANY: usize = 500;
const MAX_WRITE_MANY: usize = 100;

// ---------------------------------------------------------------------------
// Static tool catalogue
// ---------------------------------------------------------------------------

fn node_id_prop() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 512,
        "description": "OPC UA NodeId，例如 i=85 或 ns=2;s=Channel1.Device1.Tag1"
    })
}

/// Optional plugin-managed device id. When present the call targets that device
/// from the plugin's own registry; when absent it uses the host lifecycle.
fn device_id_prop() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 64,
        "pattern": "^[A-Za-z0-9_-]+$",
        "description": "插件自管设备的 id（用 add_device 创建）。不传则使用 DBX 宿主绑定的连接。"
    })
}

/// Host-injected connection id. DBX strips it from the model-visible schema and
/// fills it in for the bound connection; declared here so older hosts that pass
/// it through arguments are not surprised by an unknown key (same shape as the
/// Modbus plugin).
fn connection_id_prop() -> Value {
    json!({
        "type": "string",
        "description": "DBX 插件连接 id。由宿主自动注入，调用方无需填写。"
    })
}

fn id_prop() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 64,
        "pattern": "^[A-Za-z0-9_-]+$",
        "description": "设备 id，字母/数字/下划线/连字符，最长 64"
    })
}

fn host_prop() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": 253,
        "description": "OPC UA 服务器主机名或 IP，例如 10.0.0.1"
    })
}

fn annotations(read_only: bool, destructive: bool) -> Value {
    json!({
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": read_only,
        "openWorldHint": true
    })
}

/// Discovery only: build the catalogue, no network I/O and no session creation.
/// Tool names are bare (the host adds `opcua__` / `dbx_opcua__` prefixes) and must
/// stay in sync with the `tools` map in manifest.json.
pub fn tools() -> Value {
    let data_types: Vec<&str> = WRITABLE_TYPES
        .iter()
        .copied()
        .chain(std::iter::once("Auto"))
        .collect();
    json!({
        "tools": [
            {
                "name": "roots",
                "description": "列出 OPC UA 地址空间的三个标准根（Objects i=85、Types i=86、Views i=87）。不读取节点值。",
                "inputSchema": { "type": "object", "properties": { "connectionId": connection_id_prop() }, "required": [] },
                "annotations": annotations(true, false)
            },
            {
                "name": "browse",
                "description": "只读浏览某个节点的直接子节点（HierarchicalReferences 前向）。结果最多 200 条并标明是否截断；需要更多层级时请逐层调用，不要假设已取完整棵树。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node_id": node_id_prop(),
                        "device_id": device_id_prop(),
                        "connectionId": connection_id_prop()
                    },
                    "required": ["node_id"]
                },
                "annotations": annotations(true, false)
            },
            {
                "name": "read",
                "description": "只读读取一个节点的 Value、数据类型、状态码与源时间戳。失败会返回服务器状态码，不要把失败当成零值。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node_id": node_id_prop(),
                        "device_id": device_id_prop(),
                        "connectionId": connection_id_prop()
                    },
                    "required": ["node_id"]
                },
                "annotations": annotations(true, false)
            },
            {
                "name": "read_many",
                "description": "一次批量只读多个节点的 Value（最多 500 个）。适合对比监视点位；返回每点独立的状态码。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node_ids": {
                            "type": "array",
                            "items": node_id_prop(),
                            "minItems": 1,
                            "maxItems": MAX_READ_MANY
                        },
                        "device_id": device_id_prop(),
                        "connectionId": connection_id_prop()
                    },
                    "required": ["node_ids"]
                },
                "annotations": annotations(true, false)
            },
            {
                "name": "write",
                "description": "向一个标量节点写入值。传 confirm: true 即下发（调用前会先回读当前值，写入后回读校验）。不传 confirm 则只返回预览与当前值，不下发。也可用两阶段：先不传 confirm 拿到 preview_token，再带相同参数与令牌写入；令牌 5 分钟有效且一次性。数组节点不支持。写入结果不确定时禁止自动重试，先用 read 核对。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "node_id": node_id_prop(),
                        "value": {
                            "type": "string",
                            "description": "字符串形式的标量值；Boolean 可用 true/false、1/0、yes/no。"
                        },
                        "data_type": {
                            "type": "string",
                            "enum": data_types,
                            "description": "默认 Auto，以服务器DataType为准；手动类型仅用于抽象/自定义类型。"
                        },
                        "confirm": {
                            "type": "boolean",
                            "description": "必须为 true 才真正下发。确认已核对目标点位与取值。"
                        },
                        "preview_token": {
                            "type": "string",
                            "description": "可选：两阶段写入时由预览返回的令牌；带上它且业务参数完全一致时才执行写入。"
                        },
                        "device_id": device_id_prop(),
                        "connectionId": connection_id_prop()
                    },
                    "required": ["node_id", "value"]
                },
                "annotations": annotations(false, true)
            },
            {
                "name": "write_many",
                "description": "一次批量写入多个标量点位（最多 100 个）。传 confirm: true 即逐点下发，返回每个点位独立的结果（部分点位被拒绝不影响其它点位）；不传 confirm 只返回逐点预览与当前值。也可用两阶段 preview_token。写入不确定时禁止自动重试，先用 read_many 核对。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "items": {
                            "type": "array",
                            "description": "待写入的点位列表",
                            "minItems": 1,
                            "maxItems": 100,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "node_id": node_id_prop(),
                                    "value": { "type": "string", "description": "字符串形式的标量值" },
                                    "data_type": { "type": "string", "enum": data_types, "description": "默认 Auto" }
                                },
                                "required": ["node_id", "value"],
                                "additionalProperties": false
                            }
                        },
                        "confirm": {
                            "type": "boolean",
                            "description": "必须为 true 才真正下发。"
                        },
                        "device_id": device_id_prop(),
                        "connectionId": connection_id_prop(),
                        "preview_token": { "type": "string", "description": "可选：两阶段写入时由预览返回的令牌" }
                    },
                    "required": ["items"]
                },
                "annotations": annotations(false, true)
            },
            {
                "name": "add_device",
                "description": "在插件自管设备表中新增一个 OPC UA 设备（可不依赖 DBX 宿主）。后续读写工具传 device_id 即可指向它。password 只在本地做混淆存储，不是强加密；请仅在内网可信环境使用。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": id_prop(),
                        "name": { "type": "string", "minLength": 1, "maxLength": 128, "description": "显示名称" },
                        "host": host_prop(),
                        "port": { "type": "integer", "minimum": 1, "maximum": 65535, "default": 4840, "description": "OPC UA 端口，默认 4840" },
                        "username": { "type": "string", "description": "可选用户名" },
                        "password": { "type": "string", "description": "可选密码；写入时不会回显" },
                        "trust_insecure": { "type": "boolean", "default": false, "description": "信任任意服务器证书（不安全），默认 false" },
                        "description": { "type": "string", "description": "备注" }
                    },
                    "required": ["id", "host"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false }
            },
            {
                "name": "configure_device",
                "description": "修改插件自管设备的配置。只更新传入的字段；不传 password 则保留原密码。修改连接参数后旧会话会被丢弃。" ,
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": id_prop(),
                        "name": { "type": "string", "minLength": 1, "maxLength": 128 },
                        "host": host_prop(),
                        "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                        "username": { "type": "string" },
                        "password": { "type": "string", "description": "传入则替换密码" },
                        "trust_insecure": { "type": "boolean" },
                        "description": { "type": "string" }
                    },
                    "required": ["id"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
            },
            {
                "name": "list_devices",
                "description": "列出插件自管的所有设备（不返回密码，只返回 hasPassword 标记）及每个设备的连接状态。",
                "inputSchema": { "type": "object", "properties": { "connectionId": connection_id_prop() }, "required": [] },
                "annotations": annotations(true, false)
            },
            {
                "name": "remove_device",
                "description": "从插件自管设备表删除一个设备，并断开其会话。不影响 DBX 宿主的连接中心。",
                "inputSchema": {
                    "type": "object",
                    "properties": { "id": id_prop() },
                    "required": ["id"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false }
            },
            {
                "name": "connect_device",
                "description": "主动连接一个插件自管设备（读写工具也会按需自动连接）。返回连接状态与服务端信息。",
                "inputSchema": {
                    "type": "object",
                    "properties": { "id": id_prop() },
                    "required": ["id"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": true }
            },
            {
                "name": "disconnect_device",
                "description": "断开一个插件自管设备的会话，不删除设备配置。",
                "inputSchema": {
                    "type": "object",
                    "properties": { "id": id_prop() },
                    "required": ["id"]
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
            }
        ]
    })
}

// ---------------------------------------------------------------------------
// Argument helpers — the host reduces schemas, so validate again ourselves.
// ---------------------------------------------------------------------------

fn required_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("缺少工具参数：{}", key))
}

fn node_id_arg(args: &Value, key: &str) -> Result<String, String> {
    let raw = required_str(args, key)?;
    NodeId::from_str(&raw)
        .map_err(|e| format!("无效的 NodeId '{}'：{}", redact(&raw), e))?;
    Ok(raw)
}

fn node_ids_arg(args: &Value) -> Result<Vec<String>, String> {
    let arr = args
        .get("node_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| "缺少工具参数：node_ids（字符串数组）".to_string())?;
    if arr.is_empty() || arr.len() > MAX_READ_MANY {
        return Err(format!(
            "node_ids 数量必须在 1..={} 之间，实际 {}",
            MAX_READ_MANY,
            arr.len()
        ));
    }
    arr.iter()
        .map(|v| {
            let s = v
                .as_str()
                .ok_or_else(|| "node_ids 的每一项都必须是字符串".to_string())?;
            NodeId::from_str(s)
                .map_err(|e| format!("无效的 NodeId '{}'：{}", redact(s), e))?;
            Ok(s.to_string())
        })
        .collect()
}

/// Redact the common `key=value` / `"key": "value"` credential shapes. Our own
/// errors never contain credentials, but host/tool errors are untrusted text.
fn redact(text: &str) -> String {
    const KEYS: [&str; 6] = [
        "password",
        "passwd",
        "token",
        "secret",
        "authorization",
        "apikey",
    ];
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let lbytes = lower.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        // `preview_token` is an output field the model must read; never redact it.
        if lbytes[i..].starts_with(b"token")
            && i >= 8
            && lbytes[i - 8..i].eq_ignore_ascii_case(b"preview_")
        {
            out.push_str(&text[i..i + 5]);
            i += 5;
            continue;
        }
        // `hasPassword` is a boolean flag meaning "a password is configured",
        // not a credential value. Keep the field name intact for the model.
        if lbytes[i..].starts_with(b"password")
            && i >= 3
            && lbytes[i - 3..i].eq_ignore_ascii_case(b"has")
        {
            out.push_str(&text[i..i + 8]);
            i += 8;
            continue;
        }
        let mut hit = 0usize;
        for key in KEYS {
            if lbytes[i..].starts_with(key.as_bytes()) {
                hit = key.len();
                break;
            }
        }
        if hit > 0 {
            let mut j = i + hit;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'"' || bytes[j] == b'\'') {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'=' || bytes[j] == b':') {
                out.push_str(&text[i..=j]);
                out.push_str("[REDACTED]");
                j += 1;
                while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'"' || bytes[j] == b'\'') {
                    j += 1;
                }
                while j < bytes.len() && !b" \t\r\n,;\"'".contains(&bytes[j]) {
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn finish(text: String, is_error: bool) -> Value {
    let mut text = redact(&text);
    if text.len() > MAX_RESULT_BYTES {
        text.truncate(MAX_RESULT_BYTES);
        while !text.is_char_boundary(text.len()) {
            text.pop();
        }
        text.push_str("\n[结果已截断，请缩小范围或分批调用]");
    }
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error
    })
}

// ---------------------------------------------------------------------------
// Connection binding and session reuse
// ---------------------------------------------------------------------------

fn validate_lifecycle(lifecycle: &Value, conn: &ConnectionFields) -> Result<(), String> {
    let raw = lifecycle
        .get("connection")
        .ok_or_else(|| "缺少 lifecycle.connection，必须由 DBX 宿主绑定连接".to_string())?;
    let provider = format!("{}.connection", PLUGIN_ID);
    for (key, expected) in [
        ("pluginId", PLUGIN_ID),
        ("providerId", provider.as_str()),
        ("pluginProvider", provider.as_str()),
    ] {
        if let Some(actual) = raw.get(key).and_then(Value::as_str) {
            if actual != expected {
                return Err(format!(
                    "lifecycle 绑定了其他插件的连接（{} = {}），拒绝使用",
                    key, actual
                ));
            }
        }
    }
    if conn.id.is_empty() {
        return Err("lifecycle.connection.id 为空".to_string());
    }
    if let Some(bound) = lifecycle.get("connectionId").and_then(Value::as_str) {
        if bound != conn.id {
            return Err("lifecycle.connectionId 与 connection.id 不一致".to_string());
        }
    }
    Ok(())
}

static SESSION_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

/// Reuse the workbench session when the connection identity still matches;
/// otherwise rebuild it from the host-provided lifecycle payload.
async fn ensure_session(lifecycle: &Value, sessions: &Sessions) -> Result<String, String> {
    let _guard = SESSION_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let conn = connection_from(lifecycle)?;
    validate_lifecycle(lifecycle, &conn)?;
    let identity = connection_identity(&conn);

    let stale = {
        let guard = sessions.lock().unwrap();
        match guard.get(&conn.id) {
            Some(existing) if existing.identity == identity => return Ok(conn.id.clone()),
            Some(_) => true,
            None => false,
        }
    };
    if stale {
        let mut guard = sessions.lock().unwrap();
        if let Some(old) = guard.remove(&conn.id) {
            old._loop_handle.abort();
        }
    }
    handle_connect(lifecycle, sessions).await?;
    Ok(conn.id)
}

/// Resolve a call to either a plugin-managed device or the host lifecycle.
/// `args.device_id` selects a device from our own registry; absence means the
/// host-bound connection. Returns the session key and its identity fingerprint.
async fn resolve_target(
    args: &Value,
    lifecycle: Option<&Value>,
    sessions: &Sessions,
    devices: &Devices,
) -> Result<(String, String), String> {
    let device_id = args
        .get("device_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(device_id) = device_id {
        let params = {
            let guard = devices.lock().unwrap();
            guard.connection_params(device_id)?
        };
        let conn = connection_from(&params)?;
        let identity = connection_identity(&conn);
        let conn_id = conn.id.clone();
        // Reuse only while the stored config still produces the same identity.
        let stale = {
            let guard = sessions.lock().unwrap();
            match guard.get(&conn_id) {
                Some(existing) if existing.identity == identity => {
                    return Ok((conn_id, identity));
                }
                Some(_) => true,
                None => false,
            }
        };
        if stale {
            let mut guard = sessions.lock().unwrap();
            if let Some(old) = guard.remove(&conn_id) {
                old._loop_handle.abort();
            }
        }
        handle_connect(&params, sessions).await?;
        Ok((conn_id, identity))
    } else {
        // The host injects the bound connection id as `connectionId`. Reuse a
        // session the workbench already opened for it before demanding a
        // lifecycle payload — external MCP clients often cannot supply one.
        let host_id = args
            .get("connectionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // A workspace connection has no endpoint of its own: the page picks a
        // device, so the live session lives under that device's key.
        if let Some(host_id) = host_id {
            if let Some(hit) = crate::active_session(host_id, sessions) {
                return Ok(hit);
            }
        }

        let lifecycle = lifecycle.ok_or_else(|| {
            "缺少 lifecycle：只能使用 DBX 宿主绑定的连接，或用 device_id 指定自管设备".to_string()
        })?;
        let conn = connection_from(lifecycle)?;
        if let Some(hit) = crate::active_session(&conn.id, sessions) {
            return Ok(hit);
        }
        if conn.host.trim().is_empty() {
            return Err(format!(
                "连接 '{}' 还没有配置 OPC UA 端点：请在工作台「设备」里填写主机/端口并连接，或改用 device_id 指定插件自管设备。",
                conn.id
            ));
        }
        let conn_id = ensure_session(lifecycle, sessions).await?;
        let identity = {
            let guard = sessions.lock().unwrap();
            guard
                .get(&conn_id)
                .map(|s| s.identity.clone())
                .ok_or_else(|| "连接未在会话表中注册".to_string())?
        };
        Ok((conn_id, identity))
    }
}

// ---------------------------------------------------------------------------
// Two-phase write previews
// ---------------------------------------------------------------------------

struct WritePreview {
    conn_id: String,
    identity: String,
    /// (node_id, value, data_type) triples. One element for `write`, N for `write_many`.
    operations: Vec<(String, String, String)>,
    expires_at: Instant,
}

static PREVIEWS: OnceLock<Mutex<HashMap<String, WritePreview>>> = OnceLock::new();
static TOKEN_SEQ: AtomicU64 = AtomicU64::new(0);

fn previews() -> &'static Mutex<HashMap<String, WritePreview>> {
    PREVIEWS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn new_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{:x}-{:x}",
        nanos,
        TOKEN_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn take_preview(token: &str) -> Result<WritePreview, String> {
    let mut store = previews().lock().unwrap();
    store.retain(|_, p| p.expires_at > Instant::now());
    store
        .remove(token)
        .ok_or_else(|| "预览令牌无效或已过期，请重新预览".to_string())
}

fn parse_write_ops(args: &Value) -> Result<Vec<(String, String, String)>, String> {
    let validate_type = |data_type: &str| -> Result<(), String> {
        if data_type != "Auto" && !WRITABLE_TYPES.contains(&data_type) {
            Err(format!(
                "不支持的 data_type: {}（可选 Auto 或 {}）",
                data_type,
                WRITABLE_TYPES.join("/")
            ))
        } else {
            Ok(())
        }
    };
    // Single write: flat node_id/value/data_type.
    if args.get("node_id").is_some() {
        let node_id = node_id_arg(args, "node_id")?;
        let value = scalar_to_string(args.get("value"))
            .ok_or_else(|| "缺少工具参数：value（字符串、数字或布尔）".to_string())?;
        let data_type = args
            .get("data_type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Auto")
            .to_string();
        validate_type(&data_type)?;
        return Ok(vec![(node_id, value, data_type)]);
    }
    // Batch write: items[].
    let items = args
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "缺少工具参数：items（数组）".to_string())?;
    if items.is_empty() || items.len() > MAX_WRITE_MANY {
        return Err(format!(
            "items 数量必须在 1..={} 之间，实际 {}",
            MAX_WRITE_MANY,
            items.len()
        ));
    }
    let mut ops = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let node_id = node_id_arg(item, "node_id")
            .map_err(|e| format!("items[{}]: {}", i, e))?;
        let value = scalar_to_string(item.get("value"))
            .ok_or_else(|| format!("items[{}]: 缺少 value", i))?;
        let data_type = item
            .get("data_type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Auto")
            .to_string();
        validate_type(&data_type).map_err(|e| format!("items[{}]: {}", i, e))?;
        ops.push((node_id, value, data_type));
    }
    Ok(ops)
}

/// Run the parsed write operations against the live session and shape the
/// outcome. Shared by the confirmed single-call path and the two-phase
/// `preview_token` path so both behave identically.
async fn execute_ops(
    conn_id: &str,
    ops: &[(String, String, String)],
    batch: bool,
    sessions: &Sessions,
) -> Result<Value, String> {
    let mut results = Vec::with_capacity(ops.len());
    let mut any_failed = false;
    for (node_id, value, data_type) in ops {
        let params = json!({
            "id": conn_id,
            "nodeId": node_id,
            "value": value,
            "dataType": data_type,
        });
        match handle_write(&params, sessions).await {
            Ok(result) => {
                let succeeded = result.get("success").and_then(Value::as_bool).unwrap_or(false);
                if !succeeded {
                    any_failed = true;
                }
                results.push(json!({
                    "nodeId": node_id,
                    "outcome": if succeeded { "success" } else { "rejected" },
                    "writeResult": result,
                }));
            }
            // The write may or may not have reached the device; never retry blindly.
            Err(e) => {
                any_failed = true;
                results.push(json!({
                    "nodeId": node_id,
                    "outcome": "unknown",
                    "error": e,
                }));
            }
        }
    }
    if batch {
        Ok(json!({
            "executed": true,
            "outcome": if any_failed { "partial_or_failed" } else { "success" },
            "itemCount": results.len(),
            "results": results,
            "message": if any_failed {
                "部分点位写入被拒绝或结果未知；请逐项检查 results，禁止盲目重试。"
            } else {
                "全部点位写入成功且已回读校验。"
            }
        }))
    } else {
        let r = &results[0];
        Ok(json!({
            "executed": true,
            "outcome": r["outcome"],
            "writeResult": r["writeResult"],
            "message": if any_failed {
                "写入被服务器拒绝或回读不一致；请检查 writeResult，不要假设写入已生效。"
            } else {
                "写入成功且已回读校验。"
            }
        }))
    }
}

/// Snapshot the current values of the target nodes, so a write result always
/// carries what it overwrote even when the caller skipped the preview phase.
async fn read_before(
    conn_id: &str,
    ops: &[(String, String, String)],
    sessions: &Sessions,
) -> Vec<Value> {
    let mut before = Vec::with_capacity(ops.len());
    for (node_id, _, _) in ops {
        let current = handle_read(&json!({ "id": conn_id, "nodeId": node_id }), sessions)
            .await
            .ok();
        before.push(json!({
            "nodeId": node_id,
            "currentValue": current.as_ref().and_then(|v| v.get("value").cloned()),
            "currentDataType": current.as_ref().and_then(|v| v.get("dataType").cloned()),
            "currentStatus": current.as_ref().and_then(|v| v.get("status").cloned()),
        }));
    }
    before
}

/// Writer for both `write` (one op) and `write_many` (N ops).
///
/// `confirm: true` writes immediately in a single call — same contract as the
/// Modbus plugin, which is what external MCP clients and the built-in agent
/// actually drive well. Without `confirm` the call only previews and returns a
/// short-lived token; replaying the identical arguments with that token writes.
/// Both paths read the current value first, and neither retries on failure.
async fn write_tool(
    conn_id: &str,
    identity: &str,
    args: &Value,
    sessions: &Sessions,
) -> Result<String, String> {
    let ops = parse_write_ops(args)?;
    let batch = ops.len() > 1 || args.get("items").is_some();

    if args.get("confirm").and_then(Value::as_bool).unwrap_or(false) {
        let before = read_before(conn_id, &ops, sessions).await;
        let mut out = execute_ops(conn_id, &ops, batch, sessions).await?;
        out["confirmed"] = json!(true);
        out["connectionId"] = json!(conn_id);
        out["deviceMode"] = json!(conn_id.starts_with("device:"));
        out["before"] = json!(before);
        return serde_json::to_string_pretty(&out).map_err(|e| format!("生成结果失败: {}", e));
    }

    match args.get("preview_token").and_then(Value::as_str) {
        None => {
            let mut preview_items = read_before(conn_id, &ops, sessions).await;
            for (item, (_, value, data_type)) in preview_items.iter_mut().zip(ops.iter()) {
                item["value"] = json!(value);
                item["dataType"] = json!(data_type);
            }
            let token = new_token();
            let preview = json!({
                "executed": false,
                "preview_token": token,
                "connectionId": conn_id,
                "deviceMode": conn_id.starts_with("device:"),
                "itemCount": ops.len(),
                "items": preview_items,
                "expiresInSeconds": PREVIEW_TTL.as_secs(),
                "message": "仅预览，未写入。带 confirm: true 重新调用即下发，或用完全相同的参数附上 preview_token 再次调用。"
            });
            previews().lock().unwrap().insert(
                token.clone(),
                WritePreview {
                    conn_id: conn_id.to_string(),
                    identity: identity.to_string(),
                    operations: ops,
                    expires_at: Instant::now() + PREVIEW_TTL,
                },
            );
            serde_json::to_string_pretty(&preview).map_err(|e| format!("生成预览失败: {}", e))
        }
        Some(token) => {
            let p = take_preview(token)?;
            if p.conn_id != conn_id || p.identity != identity {
                return Err("连接身份已变化，预览令牌失效，请重新预览".to_string());
            }
            if p.operations != ops {
                return Err("业务参数与预览不一致，预览令牌已作废，请重新预览".to_string());
            }
            let out = execute_ops(conn_id, &p.operations, batch, sessions).await?;
            serde_json::to_string_pretty(&out).map_err(|e| format!("生成结果失败: {}", e))
        }
    }
}

// ---------------------------------------------------------------------------
// Result formatting
// ---------------------------------------------------------------------------

fn text_field(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn format_root(v: &Value) -> String {
    let roots = v.get("roots").and_then(Value::as_array);
    match roots {
        Some(list) => {
            let mut s = String::from("OPC UA 标准根节点：\n");
            for r in list {
                s.push_str(&format!(
                    "{} | {} | {} | {}\n",
                    text_field(r, "nodeId"),
                    text_field(r, "nodeClass"),
                    text_field(r, "browseName"),
                    text_field(r, "displayName")
                ));
            }
            s
        }
        None => v.to_string(),
    }
}

fn format_browse(v: &Value) -> String {
    let node_id = text_field(v, "nodeId");
    let children = v.get("children").and_then(Value::as_array);
    match children {
        Some(list) => {
            let truncated = v.get("truncated").and_then(Value::as_bool).unwrap_or(false);
            let mut s = format!(
                "节点 {} 的子节点：{} 条{}\n格式：nodeId | nodeClass | browseName | displayName\n",
                node_id,
                list.len(),
                if truncated { "（已截断，未取完）" } else { "" }
            );
            for c in list {
                s.push_str(&format!(
                    "{} | {} | {} | {}\n",
                    text_field(c, "nodeId"),
                    text_field(c, "nodeClass"),
                    text_field(c, "browseName"),
                    text_field(c, "displayName")
                ));
            }
            s
        }
        None => v.to_string(),
    }
}

fn format_one(v: &Value) -> String {
    format!(
        "nodeId={} | dataType={} | value={} | status={} | sourceTimestamp={}",
        text_field(v, "nodeId"),
        text_field(v, "dataType"),
        serde_json::to_string(v.get("value").unwrap_or(&Value::Null)).unwrap_or_default(),
        text_field(v, "status"),
        text_field(v, "sourceTimestamp")
    )
}

fn format_many(v: &Value) -> String {
    match v.get("values").and_then(Value::as_array) {
        Some(list) => {
            let mut s = format!("批量读取结果：{} 个节点\n", list.len());
            for item in list {
                s.push_str(&format_one(item));
                s.push('\n');
            }
            s
        }
        None => v.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

async fn call_inner(
    params: &Value,
    sessions: &Sessions,
    devices: &Devices,
) -> Result<String, String> {
    let tool = required_str(params, "tool")?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !arguments.is_object() {
        return Err("arguments 必须是 JSON 对象".to_string());
    }

    // Device-management tools never touch a connection — they only mutate/read
    // the local registry. Handle them before any lifecycle requirement.
    match tool.as_str() {
        "add_device" => {
            let mut guard = devices.lock().unwrap();
            let out = guard.add(&arguments)?;
            return Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()));
        }
        "configure_device" => {
            let id = required_str(&arguments, "id")?;
            let mut guard = devices.lock().unwrap();
            let out = guard.configure(&arguments)?;
            // Identity changes on reconfigure: drop the cached session so the
            // next call reconnects with the new parameters.
            let key = format!("device:{}", id);
            if let Some(old) = sessions.lock().unwrap().remove(&key) {
                old._loop_handle.abort();
            }
            return Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()));
        }
        "list_devices" => {
            let guard = devices.lock().unwrap();
            let mut out = guard.list();
            // Append live connection state per device.
            if let Some(list) = out["devices"].as_array_mut() {
                let sess = sessions.lock().unwrap();
                for d in list.iter_mut() {
                    let key = format!("device:{}", d["id"].as_str().unwrap_or(""));
                    d["connected"] = json!(sess.contains_key(&key));
                }
            }
            return Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()));
        }
        "remove_device" => {
            let id = required_str(&arguments, "id")?;
            let mut guard = devices.lock().unwrap();
            let out = guard.remove(&arguments)?;
            let key = format!("device:{}", id);
            if let Some(old) = sessions.lock().unwrap().remove(&key) {
                old._loop_handle.abort();
            }
            return Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()));
        }
        "connect_device" => {
            let id = required_str(&arguments, "id")?;
            let params = {
                let guard = devices.lock().unwrap();
                guard.connection_params(&id)?
            };
            let conn = connection_from(&params)?;
            let identity = connection_identity(&conn);
            let conn_id = conn.id.clone();
            let reuse = {
                let guard = sessions.lock().unwrap();
                guard.get(&conn_id).map(|s| s.identity == identity).unwrap_or(false)
            };
            if !reuse {
                if let Some(old) = sessions.lock().unwrap().remove(&conn_id) {
                    old._loop_handle.abort();
                }
                handle_connect(&params, sessions).await?;
            }
            let endpoint = {
                let guard = devices.lock().unwrap();
                guard.endpoint(&id)?
            };
            return Ok(serde_json::to_string_pretty(&json!({
                "connected": true,
                "id": id,
                "sessionId": conn_id,
                "endpoint": endpoint
            }))
            .unwrap_or_else(|_| id.clone()));
        }
        "disconnect_device" => {
            let id = required_str(&arguments, "id")?;
            let key = format!("device:{}", id);
            let removed = sessions.lock().unwrap().remove(&key).is_some();
            return Ok(json!({ "id": id, "disconnected": removed }).to_string());
        }
        _ => {}
    }

    let lifecycle = params.get("lifecycle");
    let uses_device = arguments.get("device_id").and_then(Value::as_str).is_some();

    // The host injects the chosen connection as `dbx_connection` when several are open.
    // Reject a mismatch instead of silently writing to another PLC (host path only).
    if !uses_device {
        if let (Some(chosen), Some(lc)) = (
            arguments.get("dbx_connection").and_then(Value::as_str),
            lifecycle,
        ) {
            let bound = extract_conn_id(lc).unwrap_or_default();
            if !bound.is_empty() && chosen != bound {
                return Err("dbx_connection 与 lifecycle 绑定的连接不一致".to_string());
            }
        }
    }

    let (conn_id, identity) =
        resolve_target(&arguments, lifecycle, sessions, devices).await?;

    match tool.as_str() {
        "roots" => Ok(format_root(&handle_root(&json!({}), sessions).await?)),
        "browse" => {
            let node_id = node_id_arg(&arguments, "node_id")?;
            let res = handle_browse(
                &json!({ "id": &conn_id, "nodeId": &node_id, "limit": BROWSE_LIMIT }),
                sessions,
            )
            .await?;
            Ok(format_browse(&res))
        }
        "read" => {
            let node_id = node_id_arg(&arguments, "node_id")?;
            let res = handle_read(&json!({ "id": &conn_id, "nodeId": &node_id }), sessions).await?;
            Ok(format_one(&res))
        }
        "read_many" => {
            let node_ids = node_ids_arg(&arguments)?;
            let res = handle_read_many(&json!({ "id": &conn_id, "nodeIds": node_ids }), sessions).await?;
            Ok(format_many(&res))
        }
        "write" | "write_many" => {
            if arguments.get("preview_token").is_none() {
                log_err("MCP write preview requested".to_string());
            }
            write_tool(&conn_id, &identity, &arguments, sessions).await
        }
        other => Err(format!(
            "未知工具 '{}'（可用：roots, browse, read, read_many, write, write_many, add_device, configure_device, list_devices, remove_device, connect_device, disconnect_device）",
            other
        )),
    }
}

/// `mcp/call` always returns a JSON-RPC *result* containing an MCP CallToolResult.
/// Tool errors belong in `isError`, not in a JSON-RPC error, so clients can show them.
pub async fn call(params: &Value, sessions: &Sessions, devices: &Devices) -> Value {
    match call_inner(params, sessions, devices).await {
        Ok(text) => finish(text, false),
        Err(e) => finish(e, true),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_matches_manifest_tool_names() {
        let tools = tools();
        let names: Vec<&str> = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "roots",
                "browse",
                "read",
                "read_many",
                "write",
                "write_many",
                "add_device",
                "configure_device",
                "list_devices",
                "remove_device",
                "connect_device",
                "disconnect_device"
            ]
        );
        let read_only = tools["tools"][1]["annotations"]["readOnlyHint"]
            .as_bool()
            .unwrap();
        assert!(read_only);
        let write = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "write")
            .unwrap();
        assert_eq!(write["annotations"]["readOnlyHint"], json!(false));
        assert_eq!(write["annotations"]["destructiveHint"], json!(true));
        assert_eq!(write["inputSchema"]["required"], json!(["node_id", "value"]));
        // Every read/browse/write tool accepts device_id.
        for name in ["browse", "read", "read_many", "write", "write_many"] {
            let t = tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap();
            assert!(
                t["inputSchema"]["properties"].get("device_id").is_some(),
                "{} should accept device_id",
                name
            );
        }
    }

    #[test]
    fn write_tools_accept_confirm_and_host_injected_connection() {
        let tools = tools();
        for name in ["write", "write_many"] {
            let t = tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap();
            let props = &t["inputSchema"]["properties"];
            // Modbus-parity contract: one call with confirm:true writes.
            assert!(props.get("confirm").is_some(), "{} should accept confirm", name);
            assert!(
                props.get("connectionId").is_some(),
                "{} should accept the host-injected connectionId",
                name
            );
            // Declaring additionalProperties:false makes the host's injected
            // arguments a schema violation, so it must stay unset.
            assert!(
                t["inputSchema"].get("additionalProperties").is_none(),
                "{} must tolerate host-injected arguments",
                name
            );
            let required = t["inputSchema"]["required"].as_array().unwrap();
            assert!(
                !required.iter().any(|r| r == "confirm"),
                "{} must keep confirm optional so the preview phase still works",
                name
            );
        }
    }

    #[test]
    fn parse_write_ops_single_and_batch() {
        let single = parse_write_ops(&json!({
            "node_id": "i=85", "value": "true", "data_type": "Boolean"
        }))
        .unwrap();
        assert_eq!(single, vec![("i=85".into(), "true".into(), "Boolean".into())]);
        let batch = parse_write_ops(&json!({
            "items": [
                { "node_id": "i=85", "value": "1" },
                { "node_id": "ns=2;s=Tag", "value": "3.14", "data_type": "Double" }
            ]
        }))
        .unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[1].2, "Double");
        assert!(parse_write_ops(&json!({ "items": [] })).is_err());
        assert!(parse_write_ops(&json!({
            "items": [{ "node_id": "i=85", "value": "1", "data_type": "Bogus" }]
        }))
        .is_err());
    }

    #[test]
    fn redaction_masks_secrets_but_keeps_preview_token() {
        let raw = "password=hunter2 preview_token=\"abc-123\" secret: xyz";
        let out = redact(raw);
        assert!(out.contains("password=[REDACTED]"), "{}", out);
        assert!(out.contains("preview_token=\"abc-123\""), "{}", out);
        assert!(out.contains("secret:[REDACTED]"), "{}", out);
    }

    #[test]
    fn redaction_keeps_haspassword_flag() {
        let raw = "{\"hasPassword\": true, \"password\": \"secret1\"}";
        let out = redact(raw);
        assert!(out.contains("\"hasPassword\": true"), "{}", out);
        assert!(out.contains("\"password\":[REDACTED]"), "{}", out);
        assert!(!out.contains("secret1"), "{}", out);
    }

    #[test]
    fn result_is_capped_and_flags_errors() {
        let result = finish("x".repeat(MAX_RESULT_BYTES + 10), true);
        assert_eq!(result["isError"], json!(true));
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("结果已截断"));
    }

    #[test]
    fn node_id_arg_rejects_garbage() {
        assert!(node_id_arg(&json!({ "node_id": "ns=2;s=Good.Tag" }), "node_id").is_ok());
        assert!(node_id_arg(&json!({ "node_id": "not a nodeid" }), "node_id").is_err());
    }
}
