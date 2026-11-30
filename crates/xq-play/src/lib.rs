//! 对局编排层：统一 Command / Event / Snapshot 与四种对局驱动。

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod ai;
mod auth;
mod book;
mod clock;
mod hint;
mod online;
mod play;

pub use ai::{AiError, AiEvent, AiGame, AiWorker};
pub use auth::{PeerIdentity, authenticate_client, authenticate_host};
pub use clock::{ClockSnapshot, TimeControl, format_clock};
pub use online::{OnlineConfig, OnlineEvent, OnlineGame, OnlineRole, PeerStatus, RequestKind};
pub use play::{
    Command, EvalSnapshot, MatchConfig, Mode, Play, PlayError, PlayEvent, PuzzleItem,
    PuzzleSnapshot, ReviewMark, ReviewReport, ReviewSeverity, Snapshot, describe_hint,
    review_report_teaching_from_text,
};
pub use xq_ai::{
    Difficulty, Engine, EngineError, EngineProbe, EngineProfile, LadderConfig, PikafishConfig,
    Score, SearchLimits, StrengthLevel, create_ladder_engine_with, probe_engine,
};
pub use xq_net::Message;
pub use xq_session::PuzzleProgress;
