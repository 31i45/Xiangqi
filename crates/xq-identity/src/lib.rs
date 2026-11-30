//! 设备身份：设备密钥为主、机器码为辅。
//!
//! 设备身份由本机生成的一对 ed25519 密钥构成；机器码仅用于展示和辅助识别，
//! 不参与任何密钥派生或标识计算。

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use directories::ProjectDirs;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 身份文件名。
const IDENTITY_FILE: &str = "identity.json";
/// 持久化格式版本。
const VERSION: u32 = 1;
/// 机器码获取失败时的占位值。
const UNKNOWN_MACHINE_CODE: &str = "unknown";
/// 设备标识长度（公钥 SHA-256 十六进制的前 16 个字符）。
const DEVICE_ID_LEN: usize = 16;

/// 磁盘上的身份文件结构。
#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    version: u32,
    secret_key_hex: String,
    public_key_hex: String,
    device_id: String,
    machine_code: String,
}

/// 本机设备身份。
///
/// 私钥只保存在内部，不提供公共访问器；`Debug` 实现也不会输出私钥。
pub struct Identity {
    signing_key: SigningKey,
    public_key_hex: String,
    device_id: String,
    machine_code: String,
    recovered: bool,
}

impl Identity {
    /// 从系统配置目录加载身份，不存在则创建。
    pub fn load_or_create() -> io::Result<Identity> {
        let dirs = ProjectDirs::from("dev", "xq", "xiangqi")
            .ok_or_else(|| io::Error::other("无法确定用户配置目录"))?;
        Identity::load_or_create_in(dirs.config_dir())
    }

    /// 从指定目录加载身份，不存在则创建；目录注入便于测试。
    ///
    /// 文件不存在时创建新身份（`recovered == false`）；文件存在但内容损坏、
    /// 字段缺失、密钥非法或标识与公钥不匹配时重新生成并覆盖（`recovered == true`），
    /// 不会返回错误或 panic。
    pub fn load_or_create_in(dir: &Path) -> io::Result<Identity> {
        let path = dir.join(IDENTITY_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => match Identity::from_json(&text) {
                Some(identity) => Ok(identity),
                None => Identity::regenerate(dir),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let identity = Identity::generate(false)?;
                identity.save_in(dir)?;
                Ok(identity)
            }
            Err(_) => Identity::regenerate(dir),
        }
    }

    /// 稳定的设备标识：公钥 SHA-256 的前 16 个十六进制字符。
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// 设备公钥的十六进制表示。
    pub fn public_key_hex(&self) -> &str {
        &self.public_key_hex
    }

    /// 机器码，仅供展示；获取失败时为 `"unknown"`。
    pub fn machine_code(&self) -> &str {
        &self.machine_code
    }

    /// 供界面展示的名称，如 `棋友-ab12cd`。
    pub fn display_name(&self) -> String {
        let prefix: String = self.device_id.chars().take(6).collect();
        format!("棋友-{prefix}")
    }

    /// 本次身份是否由损坏文件恢复重建而来；首次创建为 `false`。
    pub fn was_recovered(&self) -> bool {
        self.recovered
    }

    /// 用设备私钥对消息签名，返回 128 位十六进制签名。
    ///
    /// 仅暴露签名结果，不暴露私钥；调用方负责约定被签名的消息内容。
    pub fn sign_hex(&self, message: &[u8]) -> String {
        to_hex(&self.signing_key.sign(message).to_bytes())
    }

    /// 生成一份全新身份。
    fn generate(recovered: bool) -> io::Result<Identity> {
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret)
            .map_err(|err| io::Error::other(format!("生成设备密钥失败: {err}")))?;
        let signing_key = SigningKey::from_bytes(&secret);
        let public_bytes = signing_key.verifying_key().to_bytes();
        let public_key_hex = to_hex(&public_bytes);
        let device_id = compute_device_id(&public_bytes);
        let machine_code = current_machine_code();
        Ok(Identity {
            signing_key,
            public_key_hex,
            device_id,
            machine_code,
            recovered,
        })
    }

    /// 以 `recovered == true` 重新生成身份并覆盖落盘。
    fn regenerate(dir: &Path) -> io::Result<Identity> {
        let identity = Identity::generate(true)?;
        identity.save_in(dir)?;
        Ok(identity)
    }

    /// 校验并解析磁盘内容；任何不合法都返回 `None`。
    fn from_json(text: &str) -> Option<Identity> {
        let stored: StoredIdentity = serde_json::from_str(text).ok()?;
        if stored.version != VERSION {
            return None;
        }
        let secret_bytes = hex_decode(&stored.secret_key_hex)?;
        let secret: [u8; 32] = secret_bytes.as_slice().try_into().ok()?;
        let signing_key = SigningKey::from_bytes(&secret);
        let public_bytes = signing_key.verifying_key().to_bytes();
        let public_key_hex = to_hex(&public_bytes);
        if stored.public_key_hex != public_key_hex {
            return None;
        }
        let device_id = compute_device_id(&public_bytes);
        if stored.device_id != device_id {
            return None;
        }
        let machine_code = if stored.machine_code.is_empty() {
            current_machine_code()
        } else {
            stored.machine_code
        };
        Some(Identity {
            signing_key,
            public_key_hex,
            device_id,
            machine_code,
            recovered: false,
        })
    }

    /// 写入身份文件；目录不存在时自动创建。
    ///
    /// 使用原子写替换目标文件，写入失败不会破坏已有身份。
    fn save_in(&self, dir: &Path) -> io::Result<()> {
        let stored = StoredIdentity {
            version: VERSION,
            secret_key_hex: to_hex(&self.signing_key.to_bytes()),
            public_key_hex: self.public_key_hex.clone(),
            device_id: self.device_id.clone(),
            machine_code: self.machine_code.clone(),
        };
        let json = serde_json::to_string_pretty(&stored)
            .map_err(|err| io::Error::other(format!("序列化设备身份失败: {err}")))?;
        xq_store::atomic_write(&dir.join(IDENTITY_FILE), json.as_bytes()).map_err(io::Error::other)
    }
}

/// 只展示非敏感字段，绝不输出私钥。
impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("device_id", &self.device_id)
            .field("public_key_hex", &self.public_key_hex)
            .field("machine_code", &self.machine_code)
            .field("recovered", &self.recovered)
            .finish_non_exhaustive()
    }
}

/// 读取机器码；失败时回退为 `"unknown"`。
fn current_machine_code() -> String {
    machine_uid::get().unwrap_or_else(|_| UNKNOWN_MACHINE_CODE.to_string())
}

/// 由公钥计算设备标识。
fn compute_device_id(public_key: &[u8; 32]) -> String {
    let digest = Sha256::digest(public_key);
    to_hex(&digest).chars().take(DEVICE_ID_LEN).collect()
}

/// 用十六进制公钥校验消息签名；任何解析或校验失败都返回 `false`。
#[must_use]
pub fn verify_hex(public_key_hex: &str, message: &[u8], signature_hex: &str) -> bool {
    let Some(public_bytes) = hex_decode(public_key_hex) else {
        return false;
    };
    let Ok(public_bytes) = <[u8; 32]>::try_from(public_bytes.as_slice()) else {
        return false;
    };
    let Ok(verifying) = VerifyingKey::from_bytes(&public_bytes) else {
        return false;
    };
    let Some(signature_bytes) = hex_decode(signature_hex) else {
        return false;
    };
    let Ok(signature_bytes) = <[u8; 64]>::try_from(signature_bytes.as_slice()) else {
        return false;
    };
    verifying
        .verify(message, &Signature::from_bytes(&signature_bytes))
        .is_ok()
}

/// 由十六进制公钥计算设备标识；公钥非法时返回 `None`。
#[must_use]
pub fn device_id_from_public_key(public_key_hex: &str) -> Option<String> {
    let bytes = hex_decode(public_key_hex)?;
    let bytes = <[u8; 32]>::try_from(bytes.as_slice()).ok()?;
    Some(compute_device_id(&bytes))
}

/// 生成 32 字节随机数并转为十六进制，用作认证挑战。
pub fn random_nonce() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|err| io::Error::other(format!("生成认证随机数失败: {err}")))?;
    Ok(to_hex(&bytes))
}

/// 字节数组转小写十六进制。
fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// 小写或大写十六进制转字节数组，非法输入返回 `None`。
fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let high = hex_value(pair[0])?;
        let low = hex_value(pair[1])?;
        out.push((high << 4) | low);
    }
    Some(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// 进程唯一的临时目录，析构时 best-effort 清理。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let unique = format!(
                "xq-identity-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            fs::create_dir_all(&path).expect("创建临时目录");
            TempDir(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn persists_identity_across_loads() {
        let dir = TempDir::new();
        let first = Identity::load_or_create_in(dir.path()).expect("首次创建身份");
        assert!(!first.was_recovered());

        let second = Identity::load_or_create_in(dir.path()).expect("再次加载身份");
        assert_eq!(first.device_id(), second.device_id());
        assert_eq!(first.public_key_hex(), second.public_key_hex());
        assert!(!second.was_recovered());
    }

    #[test]
    fn atomic_write_leaves_single_file_and_reloads_stably() {
        let dir = TempDir::new();
        let first = Identity::load_or_create_in(dir.path()).expect("首次创建身份");

        let mut names: Vec<String> = fs::read_dir(dir.path())
            .expect("读取身份目录")
            .map(|entry| {
                entry
                    .expect("读取目录项")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![IDENTITY_FILE.to_string()],
            "原子写不应残留临时文件"
        );

        // 重启后重新加载：内容完整、不被标记为恢复重建。
        let second = Identity::load_or_create_in(dir.path()).expect("重启后加载身份");
        assert!(!second.was_recovered());
        assert_eq!(first.device_id(), second.device_id());
        assert_eq!(first.public_key_hex(), second.public_key_hex());

        let text = fs::read_to_string(dir.path().join(IDENTITY_FILE)).expect("读取身份文件");
        let stored: StoredIdentity = serde_json::from_str(&text).expect("身份文件可解析");
        assert_eq!(stored.version, VERSION);
    }

    #[test]
    fn recovers_from_corrupted_file() {
        let dir = TempDir::new();
        fs::write(dir.path().join(IDENTITY_FILE), "{ 这不是合法 JSON ").expect("写入损坏文件");

        let recovered = Identity::load_or_create_in(dir.path()).expect("损坏后恢复");
        assert!(recovered.was_recovered());

        let reloaded = Identity::load_or_create_in(dir.path()).expect("恢复后可再次加载");
        assert!(!reloaded.was_recovered());
        assert_eq!(recovered.device_id(), reloaded.device_id());
        assert_eq!(recovered.public_key_hex(), reloaded.public_key_hex());
    }

    #[test]
    fn recovers_from_truncated_json() {
        let dir = TempDir::new();
        // 结构上像身份文件，但缺少密钥字段：必须按损坏处理并重建。
        fs::write(
            dir.path().join(IDENTITY_FILE),
            r#"{"version":1,"secret_key_hex":"00","public_key_hex":"00"}"#,
        )
        .expect("写入半截文件");

        let recovered = Identity::load_or_create_in(dir.path()).expect("半截文件应恢复");
        assert!(recovered.was_recovered());
        let reloaded = Identity::load_or_create_in(dir.path()).expect("恢复后可再次加载");
        assert!(!reloaded.was_recovered());
        assert_eq!(recovered.device_id(), reloaded.device_id());
    }

    #[test]
    fn unwritable_path_returns_error_without_panicking() {
        let dir = TempDir::new();
        // 让 identity.json 成为目录：读取与覆盖写入都会失败。
        fs::create_dir(dir.path().join(IDENTITY_FILE)).expect("创建同名目录");

        let result = Identity::load_or_create_in(dir.path());
        assert!(result.is_err(), "不可写路径应返回错误而不是 panic");
    }

    #[test]
    fn debug_output_hides_secret() {
        let dir = TempDir::new();
        let identity = Identity::load_or_create_in(dir.path()).expect("创建身份");

        let text = fs::read_to_string(dir.path().join(IDENTITY_FILE)).expect("读取身份文件");
        let stored: serde_json::Value = serde_json::from_str(&text).expect("解析身份文件");
        let secret = stored["secret_key_hex"]
            .as_str()
            .expect("包含 secret_key_hex")
            .to_ascii_lowercase();
        assert_eq!(secret.len(), 64);

        let debug = format!("{identity:?}");
        assert!(!debug.to_ascii_lowercase().contains(&secret));
        assert!(debug.contains(identity.device_id()));
    }

    #[test]
    fn accessors_are_well_formed() {
        let dir = TempDir::new();
        let identity = Identity::load_or_create_in(dir.path()).expect("创建身份");

        let device_id = identity.device_id();
        assert_eq!(device_id.len(), DEVICE_ID_LEN);
        assert!(
            device_id
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );

        let display_name = identity.display_name();
        assert!(!display_name.is_empty());
        assert!(display_name.starts_with("棋友-"));
        assert!(!identity.machine_code().is_empty());
    }

    #[test]
    fn signature_roundtrips_and_rejects_tampering() {
        let dir = TempDir::new();
        let identity = Identity::load_or_create_in(dir.path()).expect("创建身份");
        let message = b"xq-auth-v1|client|nonce";
        let signature = identity.sign_hex(message);

        assert!(verify_hex(identity.public_key_hex(), message, &signature));
        assert!(!verify_hex(
            identity.public_key_hex(),
            b"xq-auth-v1|client|other",
            &signature
        ));
        assert!(!verify_hex(identity.public_key_hex(), message, "00"));
        assert!(!verify_hex("not-a-key", message, &signature));
    }

    #[test]
    fn different_identities_do_not_verify_each_other() {
        let first_dir = TempDir::new();
        let second_dir = TempDir::new();
        let first = Identity::load_or_create_in(first_dir.path()).expect("创建身份一");
        let second = Identity::load_or_create_in(second_dir.path()).expect("创建身份二");
        let message = b"xq-auth-v1|host|nonce";

        let signature = first.sign_hex(message);
        assert!(verify_hex(first.public_key_hex(), message, &signature));
        assert!(!verify_hex(second.public_key_hex(), message, &signature));
    }

    #[test]
    fn device_id_matches_public_key() {
        let dir = TempDir::new();
        let identity = Identity::load_or_create_in(dir.path()).expect("创建身份");
        assert_eq!(
            device_id_from_public_key(identity.public_key_hex()).as_deref(),
            Some(identity.device_id())
        );
        assert!(device_id_from_public_key("bad").is_none());
    }

    #[test]
    fn random_nonce_is_hex_and_unique() {
        let first = random_nonce().expect("可生成随机数");
        let second = random_nonce().expect("可生成随机数");
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
