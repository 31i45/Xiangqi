//! 持久化基础：原子写、schema 版本与迁移。

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// 临时文件序号，保证同一进程内的临时文件名唯一。
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 存储层错误。
#[derive(Debug)]
pub enum StoreError {
    /// 文件读写失败。
    Io(io::Error),
    /// JSON 序列化或解析失败。
    Json(serde_json::Error),
    /// 文件记录的 schema 版本高于当前代码支持的版本。
    Schema {
        /// 文件中记录的版本。
        found: u32,
        /// 当前代码支持的版本。
        supported: u32,
    },
    /// 内容本身是合法 JSON，但不是预期的存储结构。
    Invalid(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "文件读写失败：{err}"),
            Self::Json(err) => write!(f, "JSON 解析失败：{err}"),
            Self::Schema { found, supported } => {
                write!(f, "文件版本 {found} 高于支持的版本 {supported}")
            }
            Self::Invalid(message) => write!(f, "存储内容无效：{message}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
            Self::Schema { .. } | Self::Invalid(_) => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

/// 原子写入：先写同目录临时文件并 `sync_all`，再 `rename` 覆盖目标。
///
/// 父目录不存在时自动创建；任一步骤失败都会清理临时文件，目标文件保持原样。
/// Windows 上的 `std::fs::rename` 支持覆盖已存在的文件。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let temp = temp_path(path);
    match write_and_replace(&temp, path, bytes) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = fs::remove_file(&temp);
            Err(err)
        }
    }
}

/// 写入临时文件并原子替换目标。
fn write_and_replace(temp: &Path, path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    {
        let mut file = fs::File::create(temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(temp, path)?;
    Ok(())
}

/// 与目标同目录的唯一临时文件路径：`.tmp-<pid>-<counter>`。
fn temp_path(path: &Path) -> PathBuf {
    let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!(".tmp-{}-{unique}", std::process::id());
    path.with_file_name(name)
}

/// 读取文本文件；文件不存在时返回 `None`，其余错误原样上抛。
pub fn read_optional(path: &Path) -> Result<Option<String>, StoreError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(StoreError::Io(err)),
    }
}

/// 版本信封：落盘内容形如 `{"version": u32, "data": ...}`。
#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    version: u32,
    data: T,
}

/// 以版本信封 + 原子写保存数据（美化 JSON，便于人读）。
pub fn save_versioned<T: Serialize>(
    path: &Path,
    version: u32,
    value: &T,
) -> Result<(), StoreError> {
    let envelope = Envelope {
        version,
        data: value,
    };
    let json = serde_json::to_string_pretty(&envelope)?;
    atomic_write(path, json.as_bytes())
}

/// 读取版本信封数据。
///
/// 规则：
/// - 文件不存在返回 `Ok(None)`；
/// - 没有 `version` 字段的旧文件（裸数据）视为版本 0，交给 `migrate`；
/// - 版本等于 `supported` 时直接反序列化为 `T`；
/// - 版本高于 `supported` 返回 [`StoreError::Schema`]；
/// - 版本低于 `supported` 时先用 `migrate` 迁移数据再反序列化。
pub fn load_versioned<T: DeserializeOwned>(
    path: &Path,
    supported: u32,
    migrate: impl FnOnce(u32, serde_json::Value) -> Result<serde_json::Value, StoreError>,
) -> Result<Option<T>, StoreError> {
    let Some(text) = read_optional(path)? else {
        return Ok(None);
    };
    let parsed: serde_json::Value = serde_json::from_str(&text)?;

    let Some(raw_version) = parsed.get("version") else {
        // 旧格式：文件直接是裸数据，视为版本 0。
        let migrated = migrate(0, parsed)?;
        return Ok(Some(serde_json::from_value(migrated)?));
    };

    let found = raw_version
        .as_u64()
        .ok_or_else(|| StoreError::Invalid("version 字段不是非负整数".to_string()))?;
    let found = u32::try_from(found)
        .map_err(|_| StoreError::Invalid(format!("version 字段超出范围：{found}")))?;

    if found > supported {
        return Err(StoreError::Schema { found, supported });
    }
    if found == supported {
        let envelope: Envelope<T> = serde_json::from_value(parsed)?;
        return Ok(Some(envelope.data));
    }

    let data = parsed
        .get("data")
        .cloned()
        .ok_or_else(|| StoreError::Invalid(format!("版本 {found} 的文件缺少 data 字段")))?;
    let migrated = migrate(found, data)?;
    Ok(Some(serde_json::from_value(migrated)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 进程唯一的临时目录，析构时 best-effort 清理。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let unique = format!(
                "xq-store-test-{}-{}",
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

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Sample {
        name: String,
        count: u32,
    }

    fn sample(name: &str, count: u32) -> Sample {
        Sample {
            name: name.to_string(),
            count,
        }
    }

    fn assert_no_temp_files(dir: &Path) {
        for entry in fs::read_dir(dir).expect("读取目录") {
            let name = entry.expect("读取目录项").file_name();
            let name = name.to_string_lossy();
            assert!(!name.starts_with(".tmp-"), "残留临时文件：{name}");
        }
    }

    #[test]
    fn atomic_write_creates_parent_directories_and_roundtrips() {
        let dir = TempDir::new();
        let path = dir.path().join("nested").join("deeper").join("data.json");

        atomic_write(&path, b"hello").expect("写入成功");
        assert_eq!(
            read_optional(&path).expect("读取成功").as_deref(),
            Some("hello")
        );
        assert_no_temp_files(&dir.path().join("nested").join("deeper"));
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = TempDir::new();
        let path = dir.path().join("data.txt");

        atomic_write(&path, b"first").expect("首次写入");
        atomic_write(&path, b"second").expect("覆盖写入");

        assert_eq!(
            read_optional(&path).expect("读取成功").as_deref(),
            Some("second")
        );
        assert_no_temp_files(dir.path());
    }

    #[test]
    fn read_optional_returns_none_for_missing_file() {
        let dir = TempDir::new();
        assert_eq!(
            read_optional(&dir.path().join("missing.json")).expect("缺失文件不是错误"),
            None
        );
    }

    #[test]
    fn read_optional_propagates_non_not_found_errors() {
        let dir = TempDir::new();
        let path = dir.path().join("directory");
        fs::create_dir(&path).expect("创建目录");

        assert!(matches!(read_optional(&path), Err(StoreError::Io(_))));
    }

    #[test]
    fn versioned_roundtrip_at_current_version() {
        let dir = TempDir::new();
        let path = dir.path().join("sample.json");

        save_versioned(&path, 2, &sample("当前", 3)).expect("保存成功");
        let text = fs::read_to_string(&path).expect("读取文件");
        let value: serde_json::Value = serde_json::from_str(&text).expect("合法 JSON");
        assert_eq!(value["version"], 2);
        assert_eq!(value["data"]["name"].as_str(), Some("当前"));

        let loaded = load_versioned::<Sample>(&path, 2, |_, _| panic!("当前版本不应迁移"))
            .expect("读取成功")
            .expect("文件存在");
        assert_eq!(loaded, sample("当前", 3));
    }

    #[test]
    fn corrupt_json_reports_json_error() {
        let dir = TempDir::new();
        let path = dir.path().join("broken.json");
        fs::write(&path, "{not json").expect("写入损坏文件");

        let err =
            load_versioned::<Sample>(&path, 1, |_, value| Ok(value)).expect_err("损坏文件必须报错");
        assert!(matches!(err, StoreError::Json(_)));
    }

    #[test]
    fn newer_version_reports_schema_error() {
        let dir = TempDir::new();
        let path = dir.path().join("sample.json");
        fs::write(&path, r#"{"version":9,"data":{"name":"未来","count":1}}"#)
            .expect("写入新版本文件");

        let err = load_versioned::<Sample>(&path, 2, |_, _| panic!("版本过新不应迁移"))
            .expect_err("版本过新必须报错");
        assert!(matches!(
            err,
            StoreError::Schema {
                found: 9,
                supported: 2
            }
        ));
    }

    #[test]
    fn older_version_runs_migration() {
        let dir = TempDir::new();
        let path = dir.path().join("sample.json");
        fs::write(&path, r#"{"version":1,"data":{"name":"旧","count":1}}"#)
            .expect("写入旧版本文件");

        let loaded = load_versioned::<Sample>(&path, 2, |version, mut value| {
            assert_eq!(version, 1);
            value["count"] = serde_json::json!(value["count"].as_u64().unwrap_or(0) + 1);
            Ok(value)
        })
        .expect("迁移成功")
        .expect("文件存在");
        assert_eq!(loaded, sample("旧", 2));
    }

    #[test]
    fn unversioned_file_is_treated_as_version_zero() {
        let dir = TempDir::new();
        let path = dir.path().join("sample.json");
        fs::write(&path, r#"{"name":"裸数据","count":5}"#).expect("写入裸数据");

        let loaded = load_versioned::<Sample>(&path, 1, |version, value| {
            assert_eq!(version, 0);
            Ok(value)
        })
        .expect("读取成功")
        .expect("文件存在");
        assert_eq!(loaded, sample("裸数据", 5));
    }

    #[test]
    fn missing_file_returns_none() {
        let dir = TempDir::new();
        let path = dir.path().join("missing.json");

        let loaded = load_versioned::<Sample>(&path, 1, |_, value| Ok(value)).expect("读取成功");
        assert!(loaded.is_none());
    }

    #[test]
    fn failed_write_keeps_existing_directory_and_cleans_temp_file() {
        let dir = TempDir::new();
        // 目标是目录：rename 必然失败，且已有内容不能被破坏。
        let target = dir.path().join("target.json");
        fs::create_dir(&target).expect("创建同名目录");
        let marker = target.join("keep.txt");
        fs::write(&marker, "keep").expect("写入标记文件");

        let err = atomic_write(&target, b"new").expect_err("目标是目录时必须失败");
        assert!(matches!(err, StoreError::Io(_)));
        assert!(target.is_dir(), "已有目录不应被破坏");
        assert_eq!(fs::read_to_string(&marker).expect("标记文件仍在"), "keep");
        assert_no_temp_files(dir.path());
    }

    #[test]
    fn failed_write_when_parent_is_file_keeps_file() {
        let dir = TempDir::new();
        let parent = dir.path().join("blocked");
        fs::write(&parent, "original").expect("写入文件");

        let err =
            atomic_write(&parent.join("child.json"), b"new").expect_err("父路径是文件时必须失败");
        assert!(matches!(err, StoreError::Io(_)));
        assert_eq!(fs::read_to_string(&parent).expect("原文件仍在"), "original");
    }
}
