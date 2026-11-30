//! 网络层错误。

use std::fmt;
use std::io;

/// 网络层可能出现的全部错误。
#[derive(Debug)]
pub enum NetError {
    /// 底层 TCP 读写失败。
    Io(io::Error),
    /// JSON 编解码失败（含未知字段与未知消息类型）。
    Json(serde_json::Error),
    /// 协议逻辑错误，例如消息顺序不符合握手约定。
    Protocol(String),
    /// 双方协议版本不一致。
    VersionMismatch {
        /// 本端版本。
        local: u16,
        /// 对端版本。
        remote: u16,
    },
    /// 对端已关闭连接。
    Disconnected,
    /// 读超时：在静默上限内没有收到任何数据。
    Timeout,
    /// 单行消息超过允许的字节上限。
    MessageTooLarge {
        /// 允许的最大字节数。
        limit: usize,
    },
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "网络 IO 错误：{err}"),
            Self::Json(err) => write!(f, "消息编解码失败：{err}"),
            Self::Protocol(message) => write!(f, "协议错误：{message}"),
            Self::VersionMismatch { local, remote } => {
                write!(f, "协议版本不匹配：本端 {local}，对端 {remote}")
            }
            Self::Disconnected => write!(f, "对端已断开连接"),
            Self::Timeout => write!(f, "连接读取超时"),
            Self::MessageTooLarge { limit } => {
                write!(f, "单行消息超过 {limit} 字节上限")
            }
        }
    }
}

impl std::error::Error for NetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
            Self::Protocol(_)
            | Self::VersionMismatch { .. }
            | Self::Disconnected
            | Self::Timeout
            | Self::MessageTooLarge { .. } => None,
        }
    }
}

impl From<io::Error> for NetError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for NetError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}
