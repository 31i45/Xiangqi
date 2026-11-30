//! 阵营与对局状态。
//!
//! 这两个类型刻意与规则引擎解耦，不引用 `xq-core` 中的类型。

use serde::{Deserialize, Serialize};

/// 阵营。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// 红方。
    Red,
    /// 黑方。
    Black,
}

/// 和棋原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawReason {
    /// 子力不足。
    InsufficientMaterial,
    /// 自然限着（60 回合无吃子）。
    SixtyMoveRule,
    /// 三次重复局面。
    ThreefoldRepetition,
    /// 双方均为禁止着法且轻重相当，不变作和。
    MutualProhibitedMoves,
    /// 双方协议和棋。
    Agreement,
}

/// 判负原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForfeitReason {
    /// 长将：单方连续将军循环。
    PerpetualCheck,
    /// 长杀：单方连续循环构成杀棋威胁。
    PerpetualMateThreat,
    /// 长捉：单方循环内每手均为捉。
    PerpetualChase,
    /// 一将一捉：单方循环内将军与捉子交替。
    PerpetualCheckAndChase,
    /// 一将一杀：单方循环内将军与杀棋威胁交替。
    PerpetualCheckAndMateThreat,
    /// 一杀一捉：单方循环内杀棋威胁与捉子交替。
    PerpetualMateThreatAndChase,
    /// 认输：一方主动认输。
    Resignation,
    /// 超时判负：一方用时耗尽。
    Timeout,
}

/// 对局状态，由房主在每次接受走子后随局面一起下发。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GameStatus {
    /// 对局进行中，双方均未被将军。
    Ongoing,
    /// 一方被将军，但仍有合法应着。
    Check,
    /// 将死，`winner` 为胜方。
    Checkmate {
        /// 胜方。
        winner: Side,
    },
    /// 困毙（无子可动），`winner` 为胜方。
    Stalemate {
        /// 胜方。
        winner: Side,
    },
    /// 和棋，`reason` 为可证明的判和原因。
    Draw {
        /// 判和原因。
        reason: DrawReason,
    },
    /// 判负，`winner` 为胜方，`reason` 为判负原因。
    Forfeit {
        /// 胜方。
        winner: Side,
        /// 判负原因。
        reason: ForfeitReason,
    },
}
