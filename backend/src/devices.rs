//! Plugin-managed device registry for multi-device OPC UA access.
//!
//! DBX owns its own connection store (secrets in the host secret store), and MCP
//! cannot create or configure those connections — the sidecar only ever sees a
//! resolved `lifecycle`. This registry is the plugin's *own* device list so AI /
//! MCP tools can add, configure and use OPC UA endpoints by a short `device_id`.
//!
//! **Passwords are never persisted.** An earlier version stored an XOR-obfuscated
//! password in this file, which is equivalent to clear text: the mask is a
//! compile-time constant, so any reader can invert it. Now the file holds only
//! non-sensitive fields (id, name, host, port, username, trust flag) and the
//! password lives in this process's memory for the lifetime of the sidecar.
//! Nothing is lost for the host path: when the UI drives a device, the password
//! travels from the form to `device/connect` in memory, exactly like a session.
//!
//! Storage: `<user data dir>/dbx-opcua/devices.json` (0700 directory, 0600 file on
//! Unix). With no per-user directory available the registry stays in memory only.

use crate::log_err;
use crate::paths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const DEFAULT_PORT: u16 = 4840;
const MAX_DEVICES: usize = 256;

/// Non-sensitive device record as stored on disk.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    /// Only settable from the workbench UI. MCP may never flip this: accepting any
    /// server certificate turns username/password auth into an MITM target.
    #[serde(default)]
    pub trust_insecure: bool,
    #[serde(default)]
    pub description: String,
}

impl DeviceConfig {
    fn public(&self, has_password: bool) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "host": self.host,
            "port": self.port,
            "username": self.username,
            "hasPassword": has_password,
            "trustInsecure": self.trust_insecure,
            "description": self.description,
        })
    }

    /// Build the params shape `connection_from()` expects, with a namespaced id
    /// so plugin-managed devices never collide with DBX host connections. The
    /// password is injected by the caller from memory, never read from disk.
    fn connection_params(&self, password: Option<&str>) -> Value {
        let mut v = json!({
            "id": format!("device:{}", self.id),
            "host": self.host,
            "port": self.port,
            "trust_insecure": self.trust_insecure,
        });
        if let Some(user) = &self.username {
            v["username"] = json!(user);
        }
        if let Some(pass) = password {
            v["password"] = json!(pass);
            v["secret"] = json!(pass);
        }
        v
    }

    /// Everything that decides *where* a credential would be sent, plus the
    /// identity that would be sent with it. Used to detect a retarget.
    fn target(&self) -> (String, u16, String, bool) {
        (
            self.host.clone(),
            self.port,
            self.username.clone().unwrap_or_default(),
            self.trust_insecure,
        )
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
    /// Session-only credentials, keyed by device id. Never serialized.
    passwords: HashMap<String, String>,
    /// `None` when no per-user directory exists: the registry then lives in memory.
    path: Option<PathBuf>,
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

fn parse_port(v: Option<&Value>) -> Result<u16, String> {
    match v {
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|x| u16::try_from(x).ok())
            .filter(|x| *x > 0)
            .ok_or_else(|| "port 必须是 1..65535 的整数".to_string()),
        Some(Value::String(s)) => s
            .parse::<u16>()
            .ok()
            .filter(|x| *x > 0)
            .ok_or_else(|| "port 必须是 1..65535 的整数".to_string()),
        Some(_) => Err("port 必须是 1..65535 的整数".to_string()),
        None => Ok(DEFAULT_PORT),
    }
}

/// `add_device` / `configure_device` refuse credential fields outright. They are
/// exposed to the model and to external MCP clients, so a password argument would
/// end up in prompts, transcripts and third-party logs.
pub fn reject_credentials(args: &Value) -> Result<(), String> {
    for key in ["password", "secret"] {
        if args.get(key).is_some() {
            return Err(format!(
                "不接受 {} 参数：MCP 工具不得传输凭据。请在工作台「设备」面板填写密码（仅保存在内存中）。",
                key
            ));
        }
    }
    if args.get("trust_insecure").is_some() {
        return Err(
            "不接受 trust_insecure 参数：信任任意服务器证书只能由人在工作台「设备」面板里开启。"
                .to_string(),
        );
    }
    Ok(())
}

impl DeviceRegistry {
    pub fn new() -> Self {
        let path = paths::user_dir("dbx-opcua").map(|d| d.join("devices.json"));
        let mut devices = HashMap::new();
        if let Some(path) = path.as_ref() {
            if path.exists() {
                match fs::read_to_string(path) {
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
        } else {
            log_err(
                "找不到用户数据目录（LOCALAPPDATA/APPDATA 或 XDG_DATA_HOME/HOME）：设备表只在本次运行的内存中保留，不会写入磁盘。"
                    .to_string(),
            );
        }
        Self {
            devices,
            passwords: HashMap::new(),
            path,
        }
    }

    fn save(&self) -> Result<(), String> {
        // No private location available: keep the data in memory rather than
        // writing it somewhere shared like /tmp.
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        let file = RegistryFile {
            version: 1,
            devices: self.devices.values().cloned().collect(),
        };
        let text = serde_json::to_string_pretty(&file)
            .map_err(|e| format!("序列化设备注册表失败：{}", e))?;
        if let Some(dir) = path.parent() {
            paths::ensure_private_dir(dir).map_err(|e| format!("创建设备目录失败：{}", e))?;
        }
        let tmp = path.with_extension("json.tmp");
        paths::write_private(&tmp, &text).map_err(|e| format!("写入设备注册表失败：{}", e))?;
        // On Windows rename fails if the destination exists; remove it first.
        if path.exists() {
            fs::remove_file(path).map_err(|e| format!("替换设备注册表失败：{}", e))?;
        }
        fs::rename(&tmp, path).map_err(|e| format!("提交设备注册表失败：{}", e))?;
        Ok(())
    }

    fn has_password(&self, id: &str) -> bool {
        self.passwords.contains_key(id)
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
        let cfg = DeviceConfig {
            id: id.clone(),
            name,
            host,
            port: parse_port(args.get("port"))?,
            username: read_str(args, "username"),
            trust_insecure: args
                .get("trust_insecure")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            description: read_str(args, "description").unwrap_or_default(),
        };
        let out = cfg.public(self.has_password(&id));
        self.devices.insert(id, cfg);
        self.save()?;
        Ok(out)
    }

    pub fn configure(&mut self, args: &Value) -> Result<Value, String> {
        let id = read_str(args, "id").ok_or_else(|| "缺少设备参数：id".to_string())?;
        let had_password = self.has_password(&id);
        let cfg = self
            .devices
            .get_mut(&id)
            .ok_or_else(|| format!("设备 '{}' 不存在", id))?;
        let before = cfg.target();

        if let Some(v) = read_str(args, "name") {
            cfg.name = v;
        }
        if let Some(v) = read_str(args, "host") {
            cfg.host = v;
        }
        if args.get("port").is_some() {
            cfg.port = parse_port(args.get("port"))?;
        }
        if args.get("username").is_some() {
            cfg.username = read_str(args, "username");
        }
        if let Some(v) = args.get("trust_insecure").and_then(Value::as_bool) {
            cfg.trust_insecure = v;
        }
        if args.get("description").is_some() {
            cfg.description = read_str(args, "description").unwrap_or_default();
        }
        // Retargeting a device must not carry its password along. `configure_device`
        // is reachable from MCP, where `confirm: true` is supplied by the caller
        // itself: pointing an existing device at 127.0.0.1:2 and then connecting
        // would mail the password (still held in memory, `hasPassword: true`) to
        // whoever listens there. Any change to where or as whom we authenticate
        // therefore drops the secret and requires a human to type it again.
        let retargeted = cfg.target() != before;
        let mut out = cfg.public(had_password);
        if retargeted && had_password {
            self.passwords.remove(&id);
            out["hasPassword"] = json!(false);
            out["passwordCleared"] = json!(true);
            out["message"] = json!(
                "连接目标（主机/端口/用户名/证书信任）已变更，内存中的密码已清除：请在工作台「设备」面板重新输入密码后再连接。"
            );
        }
        self.save()?;
        Ok(out)
    }

    pub fn remove(&mut self, args: &Value) -> Result<Value, String> {
        let id = read_str(args, "id").ok_or_else(|| "缺少设备参数：id".to_string())?;
        self.devices
            .remove(&id)
            .ok_or_else(|| format!("设备 '{}' 不存在", id))?;
        self.passwords.remove(&id);
        self.save()?;
        Ok(json!({ "id": id, "removed": true }))
    }

    /// Store a password for this process only. Returns whether one is now held.
    ///
    /// The value is stored byte for byte: trimming it silently rewrote passwords
    /// that legitimately end (or start) with a space, and the operator had no way
    /// to see that the secret being sent was not the one they typed. An empty
    /// string is the "forget it" signal the workbench form sends when the field is
    /// left blank.
    pub fn set_password(&mut self, id: &str, password: Option<&str>) -> Result<bool, String> {
        if !self.devices.contains_key(id) {
            return Err(format!("设备 '{}' 不存在", id));
        }
        match password {
            Some(p) if !p.is_empty() => {
                self.passwords.insert(id.to_string(), p.to_string());
                Ok(true)
            }
            // No password (or an explicitly empty one) clears the in-memory secret
            // (no disk state to touch).
            _ => {
                self.passwords.remove(id);
                Ok(false)
            }
        }
    }

    /// True when the device authenticates as a user but this process holds no
    /// password for it — typically right after a retarget cleared it. Callers use
    /// this to say *why* a connect is about to fail instead of surfacing a bare
    /// `BadUserAccessDenied` from the server.
    pub fn awaits_password(&self, id: &str) -> bool {
        match self.get(id) {
            Some(d) => {
                d.username
                    .as_deref()
                    .map(|u| !u.is_empty())
                    .unwrap_or(false)
                    && !self.has_password(id)
            }
            None => false,
        }
    }

    pub fn list(&self) -> Value {
        let mut list: Vec<Value> = self
            .devices
            .values()
            .map(|d| d.public(self.has_password(&d.id)))
            .collect();
        list.sort_by(|a, b| {
            a["id"]
                .as_str()
                .unwrap_or("")
                .cmp(b["id"].as_str().unwrap_or(""))
        });
        // No `path` / `persisted` here on purpose: `list()` also feeds the MCP
        // `list_devices` tool, and an absolute path under the user's profile is
        // information about this machine, not about the PLC. Nothing in the UI
        // reads those keys either.
        json!({
            "devices": list,
            "count": list.len(),
        })
    }

    pub fn get(&self, id: &str) -> Option<&DeviceConfig> {
        self.devices.get(id)
    }

    /// Public view of one device (never contains the password).
    pub fn public_device(&self, id: &str) -> Option<Value> {
        self.get(id).map(|d| d.public(self.has_password(id)))
    }

    pub fn connection_params(&self, id: &str) -> Result<Value, String> {
        self.get(id)
            .map(|d| d.connection_params(self.passwords.get(id).map(String::as_str)))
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

    fn cfg() -> DeviceConfig {
        DeviceConfig {
            id: "plc1".into(),
            name: "PLC 1".into(),
            host: "10.0.0.1".into(),
            port: 4840,
            username: Some("opc".into()),
            trust_insecure: false,
            description: String::new(),
        }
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
    fn device_connection_params_namespace_and_memory_password() {
        let c = cfg();
        let p = c.connection_params(Some("pass"));
        assert_eq!(p["id"], json!("device:plc1"));
        assert_eq!(p["password"], json!("pass"));
        assert_eq!(p["secret"], json!("pass"));

        // Without an in-memory password nothing secret is emitted.
        let p = c.connection_params(None);
        assert!(p.get("password").is_none());
        assert!(p.get("secret").is_none());
    }

    #[test]
    fn public_view_never_contains_the_password() {
        let public = cfg().public(true);
        assert!(public.get("password").is_none());
        assert!(public.get("secret").is_none());
        assert_eq!(public["hasPassword"], json!(true));
    }

    #[test]
    fn persisted_record_has_no_secret_field() {
        // Regression guard: passwords used to be XOR-obfuscated into this file,
        // which is reversible with the compiled-in mask and thus clear text.
        let text = serde_json::to_string(&RegistryFile {
            version: 1,
            devices: vec![cfg()],
        })
        .unwrap();
        for needle in ["password", "secret", "password_enc", "obfuscated"] {
            assert!(
                !text.to_lowercase().contains(needle),
                "persisted device record must not contain '{}': {}",
                needle,
                text
            );
        }
    }

    #[test]
    fn credential_arguments_are_rejected() {
        assert!(reject_credentials(&json!({ "password": "x" })).is_err());
        assert!(reject_credentials(&json!({ "secret": "x" })).is_err());
        assert!(reject_credentials(&json!({ "trust_insecure": true })).is_err());
        assert!(reject_credentials(&json!({ "id": "plc1", "host": "10.0.0.1" })).is_ok());
    }

    #[test]
    fn memory_password_is_session_scoped() {
        let mut reg = DeviceRegistry {
            devices: HashMap::new(),
            passwords: HashMap::new(),
            path: None,
        };
        reg.add(&json!({ "id": "plc1", "host": "10.0.0.1" })).unwrap();
        assert_eq!(reg.list()["devices"][0]["hasPassword"], json!(false));
        assert!(reg.set_password("plc1", Some("s3cret")).unwrap());
        assert_eq!(reg.list()["devices"][0]["hasPassword"], json!(true));
        assert_eq!(reg.connection_params("plc1").unwrap()["password"], json!("s3cret"));
        // Removing the device also drops its credential.
        reg.remove(&json!({ "id": "plc1" })).unwrap();
        assert!(!reg.passwords.contains_key("plc1"));
    }

    fn reg_with_password() -> DeviceRegistry {
        let mut reg = DeviceRegistry {
            devices: HashMap::new(),
            passwords: HashMap::new(),
            path: None,
        };
        reg.add(&json!({ "id": "plc1", "host": "10.0.0.1", "username": "opc" }))
            .unwrap();
        reg.set_password("plc1", Some("s3cret")).unwrap();
        reg
    }

    /// Regression guard: MCP `configure_device` can retarget a device, and the
    /// password used to travel with it to the new host. Any change to where (or as
    /// whom) we authenticate must drop the in-memory secret.
    #[test]
    fn retargeting_a_device_drops_the_memory_password() {
        // Clearing the username switches the device to anonymous auth, so it no
        // longer waits for a password; every other change still authenticates as a
        // user and therefore has to ask for one again.
        for (change, awaits) in [
            (json!({ "host": "127.0.0.1", "port": 2 }), true),
            (json!({ "port": 4841 }), true),
            (json!({ "username": "attacker" }), true),
            (json!({ "username": "" }), false),
            (json!({ "trust_insecure": true }), true),
        ] {
            let mut reg = reg_with_password();
            let mut args = json!({ "id": "plc1" });
            for (k, v) in change.as_object().unwrap() {
                args[k] = v.clone();
            }
            let out = reg.configure(&args).unwrap();
            assert_eq!(out["hasPassword"], json!(false), "change {change} kept the password");
            assert_eq!(out["passwordCleared"], json!(true), "change {change} was not reported");
            // The parameter builder must not emit a credential any more.
            let params = reg.connection_params("plc1").unwrap();
            assert!(params.get("password").is_none(), "change {change} still injects a password");
            assert!(params.get("secret").is_none(), "change {change} still injects a secret");
            assert_eq!(
                reg.awaits_password("plc1"),
                awaits,
                "change {change} password hint mismatch"
            );
        }
    }

    /// Editing only the label must not throw away a working credential.
    #[test]
    fn renaming_a_device_keeps_the_memory_password() {
        let mut reg = reg_with_password();
        let out = reg
            .configure(&json!({ "id": "plc1", "name": "Line 2 press", "description": "x" }))
            .unwrap();
        assert_eq!(out["hasPassword"], json!(true));
        assert_eq!(reg.connection_params("plc1").unwrap()["password"], json!("s3cret"));
        assert!(!reg.awaits_password("plc1"));
    }

    /// Passwords are stored exactly as typed: trimming silently rewrote secrets
    /// that contain leading/trailing spaces.
    #[test]
    fn password_is_not_trimmed() {
        let mut reg = DeviceRegistry {
            devices: HashMap::new(),
            passwords: HashMap::new(),
            path: None,
        };
        reg.add(&json!({ "id": "plc1", "host": "10.0.0.1", "username": "opc" }))
            .unwrap();
        assert!(reg.set_password("plc1", Some("  pass word  ")).unwrap());
        assert_eq!(
            reg.connection_params("plc1").unwrap()["password"],
            json!("  pass word  ")
        );
        // Empty still means "no password".
        assert!(!reg.set_password("plc1", Some("")).unwrap());
        assert!(!reg.has_password("plc1"));
    }

    /// `list()` feeds the MCP tool, so it must not describe this machine.
    #[test]
    fn list_does_not_expose_local_paths() {
        let reg = reg_with_password();
        let out = reg.list();
        assert!(out.get("path").is_none(), "list() leaked the registry path: {out}");
        assert!(out.get("persisted").is_none(), "list() leaked persistence state: {out}");
    }
}
