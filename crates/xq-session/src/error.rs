//! 会话层错误类型。

use std::fmt;
use std::io;

use xq_core::FenError;
use xq_store::StoreError;

/// 棋谱、复盘与会话操作可能出现的错误。
///
/// 所有错误都携带可读信息，调用方无需依赖 panic 处理非法输入。
#[derive(Debug)]
pub enum SessionError {
    /// 文件读写失败。
    Io(io::Error),
    /// 初始局面 FEN 非法。
    Fen(FenError),
    /// 重放或落子时遇到非法着法。
    IllegalMove {
        /// 从 0 开始的着法序号。
        ply: usize,
        /// 着法文本。
        mv: String,
        /// 规则引擎给出的原因。
        reason: String,
    },
    /// 棋谱文本或 JSON 解析失败。
    Parse(String),
    /// 对局已经结束，不能再落子。
    GameOver,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "文件读写失败：{err}"),
            Self::Fen(err) => write!(f, "初始局面 FEN 非法：{err}"),
            Self::IllegalMove { ply, mv, reason } => {
                write!(f, "第 {ply} 手着法 `{mv}` 非法：{reason}")
            }
            Self::Parse(message) => write!(f, "棋谱格式错误：{message}"),
            Self::GameOver => write!(f, "对局已结束，不能继续落子"),
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Fen(err) => Some(err),
            Self::IllegalMove { .. } | Self::Parse(_) | Self::GameOver => None,
        }
    }
}

impl From<io::Error> for SessionError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<FenError> for SessionError {
    fn from(err: FenError) -> Self {
        Self::Fen(err)
    }
}

impl From<StoreError> for SessionError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::Io(err) => Self::Io(err),
            StoreError::Json(err) => Self::Parse(format!("解析 JSON 失败：{err}")),
            StoreError::Schema { found, supported } => {
                Self::Parse(format!("文件格式版本 {found} 高于支持的版本 {supported}"))
            }
            StoreError::Invalid(message) => Self::Parse(message),
        }
    }
}
