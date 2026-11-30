//! Plugin-managed device registry for multi-device OPC UA access.
//!
//! DBX owns its own connection store (secrets in the host secret store), and MCP
//! cannot create or configure those connections — the sidecar only ever sees a
//! resolved `lifecycle`. This registry is the plugin's *own* device list so AI /
//! MCP tools can add, configure and use OPC UA endpoints by a short `device_id`.
//!
//! Storage: `%APPDATA%/dbx-opcua/devices.json` on Windows,
//! `$HOME/.config/dbx-opcua/devices.json` elsewhere. Passwords are obfuscated
//! (XOR + hex) to avoid clear-text on disk. This is **not** strong encryption —
//! it only stops casual reading; treat the file as sensitive.

use crate::log_err;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const MASK: &[u8] = b"dbx-opcua-device-secret-v1";
const DEFAULT_PORT: u16 = 4840;
const MAX_DEVICES: usize = 256;

fn registry_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("dbx-opcua").join("devices.json");
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        if !home.is_empty() {
            return PathBuf::from(home)
                .join(".config")
                .join("dbx-opcua")
                .join("devices.json");
        }
    }
    std::env::temp_dir().join("dbx-opcua-devices.json")
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let b = s.as_bytes();
    let val = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in b.chunks(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

/// Obfuscate a secret for at-rest storage. Not cryptography — see module docs.
pub fn obfuscate(plain: &str) -> String {
    let masked: Vec<u8> = plain
        .as_bytes()
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ MASK[i % MASK.len()])
        .collect();
    hex_encode(&masked)
}

pub fn deobfuscate(enc: &str) -> Option<String> {
    let bytes = hex_decode(enc)?;
    let plain: Vec<u8> = bytes
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ MASK[i % MASK.len()])
        .collect();
    String::from_utf8(plain).ok()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password_enc: Option<String>,
    #[serde(default)]
    pub trust_insecure: bool,
    #[serde(default)]
    pub description: String,
}

impl DeviceConfig {
    fn password(&self) -> Option<String> {
        self.password_enc.as_ref().and_then(|s| deobfuscate(s))
    }

    fn public(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "host": self.host,
            "port": self.port,
            "username": self.username,
            "hasPassword": self.password_enc.is_some(),
            "trustInsecure": self.trust_insecure,
            "description": self.description,
        })
    }

    /// Build the params shape `connection_from()` expects, with a namespaced id
    /// so plugin-managed devices never collide with DBX host connections.
    fn connection_params(&self) -> Value {
        let mut v = json!({
            "id": format!("device:{}", self.id),
            "host": self.host,
            "port": self.port,
            "trust_insecure": self.trust_insecure,
        });
        if let Some(user) = &self.username {
            v["username"] = json!(user);
        }
        if let Some(pass) = self.password() {
            v["password"] = json!(pass);
            v["secret"] = json!(pass);
        }
        v
    }
}

#[derive(Default, Serialize, Deserialize)]
struct RegistryFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    devices: Vec<DeviceConfig>,
}

fn default_version() -> u32 {
    1
}

pub type Devices = Arc<Mutex<DeviceRegistry>>;

pub struct DeviceRegistry {
    devices: HashMap<String, DeviceConfig>,
    path: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn read_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

impl DeviceRegistry {
    pub fn new() -> Self {
        let path = registry_path();
        let mut devices = HashMap::new();
        if path.exists() {
            match fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<RegistryFile>(&text) {
                    Ok(file) => {
                        for d in file.devices {
                            if valid_id(&d.id) {
                                devices.insert(d.id.clone(), d);
                            }
                        }
                    }
                    Err(e) => log_err(format!(
                        "设备注册表解析失败（{}），将以空表启动：{}",
                        path.display(),
                        e
                    )),
                },
                Err(e) => log_err(format!("读取设备注册表失败：{}", e)),
            }
        }
        Self { devices, path }
    }

    fn save(&self) -> Result<(), String> {
        let file = RegistryFile {
            version: 1,
            devices: self.devices.values().cloned().collect(),
        };
        let text = serde_json::to_string_pretty(&file)
            .map_err(|e| format!("序列化设备注册表失败：{}", e))?;
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("创建设备目录失败：{}", e))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(|e| format!("写入设备注册表失败：{}", e))?;
        // On Windows rename fails if the destination exists; remove it first.
        if self.path.exists() {
            fs::remove_file(&self.path).map_err(|e| format!("替换设备注册表失败：{}", e))?;
        }
        fs::rename(&tmp, &self.path).map_err(|e| format!("提交设备注册表失败：{}", e))?;
        Ok(())
    }

    pub fn add(&mut self, args: &Value) -> Result<Value, String> {
        if self.devices.len() >= MAX_DEVICES {
            return Err(format!("设备数量已达上限 {}", MAX_DEVICES));
        }
        let id = read_str(args, "id").ok_or_else(|| "缺少设备参数：id".to_string())?;
        if !valid_id(&id) {
            return Err("id 只能包含字母、数字、下划线和连字符，长度 1..64".to_string());
        }
        if self.devices.contains_key(&id) {
            return Err(format!("设备 '{}' 已存在；请改用 configure_device", id));
        }
        let name = read_str(args, "name").unwrap_or_else(|| id.clone());
        let host = read_str(args, "host").ok_or_else(|| "缺少设备参数：host".to_string())?;
        let port = match args.get("port") {
            Some(Value::Number(n)) => n
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| "port 必须是 1..65535 的整数".to_string())?,
            Some(Value::String(s)) => s
                .parse::<u16>()
                .ok()
                .filter(|v| *v > 0)
                .ok_or_else(|| "port 必须是 1..65535 的整数".to_string())?,
            None => DEFAULT_PORT,
            _ => return Err("port 必须是 1..65535 的整数".to_string()),
        };
        let password = read_str(args, "password").or_else(|| read_str(args, "secret"));
        let cfg = DeviceConfig {
            id: id.clone(),
            name,
            host,
            port,
            username: read_str(args, "username"),
            password_enc: password.map(|p| obfuscate(&p)),
            trust_insecure: args
                .get("trust_insecure")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            description: read_str(args, "description").unwrap_or_default(),
        };
        let out = cfg.public();
        self.devices.insert(id, cfg);
        self.save()?;
        Ok(out)
    }

    pub fn configure(&mut self, args: &Value) -> Result<Value, String> {
        let id = read_str(args, "id").ok_or_else(|| "缺少设备参数：id".to_string())?;
        let cfg = self
            .devices
            .get_mut(&id)
            .ok_or_else(|| format!("设备 '{}' 不存在", id))?;

        if let Some(v) = read_str(args, "name") {
            cfg.name = v;
        }
        if let Some(v) = read_str(args, "host") {
            cfg.host = v;
        }
        if let Some(v) = args.get("port") {
            cfg.port = match v {
                Value::Number(n) => n
                    .as_u64()
                    .and_then(|x| u16::try_from(x).ok())
                    .filter(|x| *x > 0)
                    .ok_or_else(|| "port 必须是 1..65535 的整数".to_string())?,
                Value::String(s) => s
                    .parse::<u16>()
                    .ok()
                    .filter(|x| *x > 0)
                    .ok_or_else(|| "port 必须是 1..65535 的整数".to_string())?,
                _ => return Err("port 必须是 1..65535 的整数".to_string()),
            };
        }
        if args.get("username").is_some() {
            cfg.username = read_str(args, "username");
        }
        if args.get("password").is_some() || args.get("secret").is_some() {
            let pass = read_str(args, "password").or_else(|| read_str(args, "secret"));
            cfg.password_enc = pass.map(|p| obfuscate(&p));
        }
        if let Some(v) = args.get("trust_insecure").and_then(Value::as_bool) {
            cfg.trust_insecure = v;
        }
        if args.get("description").is_some() {
            cfg.description = read_str(args, "description").unwrap_or_default();
        }
        let out = cfg.public();
        self.save()?;
        Ok(out)
    }

    pub fn remove(&mut self, args: &Value) -> Result<Value, String> {
        let id = read_str(args, "id").ok_or_else(|| "缺少设备参数：id".to_string())?;
        self.devices
            .remove(&id)
            .ok_or_else(|| format!("设备 '{}' 不存在", id))?;
        self.save()?;
        Ok(json!({ "id": id, "removed": true }))
    }

    pub fn list(&self) -> Value {
        let mut list: Vec<Value> = self.devices.values().map(|d| d.public()).collect();
        list.sort_by(|a, b| {
            a["id"]
                .as_str()
                .unwrap_or("")
                .cmp(b["id"].as_str().unwrap_or(""))
        });
        json!({ "devices": list, "count": list.len(), "path": self.path.display().to_string() })
    }

    pub fn get(&self, id: &str) -> Option<&DeviceConfig> {
        self.devices.get(id)
    }

    pub fn connection_params(&self, id: &str) -> Result<Value, String> {
        self.get(id)
            .map(|d| d.connection_params())
            .ok_or_else(|| format!("设备 '{}' 不存在；请先用 add_device 添加", id))
    }

    pub fn endpoint(&self, id: &str) -> Result<String, String> {
        self.get(id)
            .map(|d| format!("opc.tcp://{}:{}", d.host, d.port))
            .ok_or_else(|| format!("设备 '{}' 不存在", id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obfuscation_round_trip_and_not_cleartext() {
        let secret = "hunter2";
        let enc = obfuscate(secret);
        assert_ne!(enc, secret);
        assert!(!enc.contains(secret));
        assert_eq!(deobfuscate(&enc).as_deref(), Some(secret));
        assert_eq!(deobfuscate("xyz"), None);
    }

    #[test]
    fn id_validation() {
        assert!(valid_id("plc-01"));
        assert!(valid_id("Line_A"));
        assert!(!valid_id(""));
        assert!(!valid_id("a/b"));
        assert!(!valid_id("a b"));
        assert!(!valid_id(&"x".repeat(65)));
    }

    #[test]
    fn device_connection_params_namespace_and_secret() {
        let cfg = DeviceConfig {
            id: "plc1".into(),
            name: "PLC 1".into(),
            host: "10.0.0.1".into(),
            port: 4840,
            username: Some("opc".into()),
            password_enc: Some(obfuscate("pass")),
            trust_insecure: false,
            description: String::new(),
        };
        let p = cfg.connection_params();
        assert_eq!(p["id"], json!("device:plc1"));
        assert_eq!(p["password"], json!("pass"));
        assert_eq!(p["secret"], json!("pass"));
        let public = cfg.public();
        assert!(public.get("password").is_none());
        assert_eq!(public["hasPassword"], json!(true));
    }
}
