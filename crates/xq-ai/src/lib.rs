//! 中国象棋 AI：引擎接口、棋力阶梯与专业引擎后端。
//!
//! # 后端与分发
//!
//! - 产品中的 L1–L8 全部连接同一个专业引擎 Pikafish（GPLv3），仅通过 Skill
//!   档位与搜索预算区分强弱；任何档位都不会随机走子或故意失误。
//! - 应用随包分发 `engine/pikafish/pikafish.exe` 与 `pikafish.nnue`。运行期按
//!   「配置路径 → `XQ_PIKAFISH_BIN` → 程序同目录 `engine/pikafish` → `PATH`」的
//!   顺序自动探测，并自动设置 NNUE 权重，无需用户手工配置。
//! - 内置自研引擎仅保留在测试与基准中，不参与产品对局。
//!
//! # 坐标约定
//!
//! 内部坐标与 xq-core 完全一致：索引为 `rank * 9 + file`，`rank == 0` 为红方
//! 底线，`file == 0` 为 a 列。与 UCI 风格的 `a0`–`i9` 着法文本直接互换，无需
//! 翻转棋盘。
//!
//! # 棋力档位
//!
//! 档位采用固定的 Skill 与搜索预算组合；档位名称对应的水平是工程估计，
//! 尚未完成对人类评级（如业余段位）的系统校准。

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
#[cfg(test)]
use std::time::Instant;

#[cfg(test)]
use xq_core::{Color, PieceKind, pseudo_legal_moves};
use xq_core::{Move, Position, Square, Status};

#[cfg(feature = "pikafish")]
mod pikafish;

#[cfg(feature = "pikafish")]
pub use pikafish::PikafishEngine;

/// 搜索限制。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SearchLimits {
    /// 最大搜索深度（层）。
    pub depth: u32,
    /// 最长搜索时间（毫秒）。
    pub time_ms: u64,
}

impl SearchLimits {
    /// 创建搜索限制。
    #[must_use]
    pub const fn new(depth: u32, time_ms: u64) -> Self {
        Self { depth, time_ms }
    }
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self::new(1, 100)
    }
}

/// 引擎报告的评估分，始终以**走子方**视角表示。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Score {
    /// 厘兵（centipawn）分数，正值表示走子方占优。
    Cp(i32),
    /// 走子方在 `n` 步内将死对方；负数表示走子方被将死。
    Mate(i32),
}

impl Score {
    /// 将死分换算为厘兵时使用的基准值。
    pub const MATE_BASE: i32 = 10_000;

    /// 统一的厘兵表示，便于界面按同一套阈值显示。
    ///
    /// 将死分会被折叠到 `≥ 9_000` 的区间，保证界面能稳定识别为「绝杀」。
    #[must_use]
    pub fn centipawns(self) -> i32 {
        match self {
            Self::Cp(cp) => cp,
            Self::Mate(n) => {
                let distance = if n < 0 { -n } else { n }.min(1_000);
                if n >= 0 {
                    Self::MATE_BASE - distance
                } else {
                    -Self::MATE_BASE + distance
                }
            }
        }
    }
}

/// 解析 UCI `info` 行中最近一次 `score cp N` / `score mate N`。
///
/// 只接受以 `info` 开头的行；`score` 前后的字段（depth、nodes、pv 等）不影响解析。
pub(crate) fn parse_info_score(line: &str) -> Option<Score> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "info" {
        return None;
    }
    while let Some(token) = parts.next() {
        if token == "string" {
            // `info string ...` 是自由文本，不包含评估分。
            return None;
        }
        if token != "score" {
            continue;
        }
        let kind = parts.next()?;
        let value = parts.next()?.parse::<i32>().ok()?;
        return match kind {
            "cp" => Some(Score::Cp(value)),
            "mate" => Some(Score::Mate(value)),
            _ => None,
        };
    }
    None
}

/// 八档棋力阶梯，L1 最弱、L8 最强。
///
/// 产品路径中所有档位统一连接专业引擎（Pikafish），通过 Skill 档位与搜索预算
/// 区分强弱；任何档位都不会随机走子或故意失误。内置自研引擎仅保留在测试与基准中。
///
/// 档位描述中的水平为工程估计，尚未完成对人类评级（如业余段位）的系统校准，
/// 具体证据见 `xq-arch` 的棋力评测基准。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StrengthLevel {
    /// 随手：Pikafish 最低 Skill 与极短预算。
    L1,
    /// 新手：Pikafish 低 Skill 与短预算。
    L2,
    /// 入门：Pikafish 低 Skill 与入门预算。
    L3,
    /// 初级：Pikafish 中低 Skill 与初级预算。
    L4,
    /// 中级：Pikafish 中等 Skill 与中层预算。
    L5,
    /// 高级：Pikafish 较高 Skill 与较深预算。
    L6,
    /// 大师：Pikafish 高 Skill 与高等预算。
    L7,
    /// 自定义：可配置深度、时间与线程上限，并非字面无限。
    L8,
}

impl StrengthLevel {
    /// 全部档位，按从弱到强排列。
    pub const ALL: [Self; 8] = [
        Self::L1,
        Self::L2,
        Self::L3,
        Self::L4,
        Self::L5,
        Self::L6,
        Self::L7,
        Self::L8,
    ];

    /// 档位序号，范围为 1..=8。
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::L1 => 1,
            Self::L2 => 2,
            Self::L3 => 3,
            Self::L4 => 4,
            Self::L5 => 5,
            Self::L6 => 6,
            Self::L7 => 7,
            Self::L8 => 8,
        }
    }

    /// 档位显示名。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::L1 => "随手",
            Self::L2 => "新手",
            Self::L3 => "入门",
            Self::L4 => "初级",
            Self::L5 => "中级",
            Self::L6 => "高级",
            Self::L7 => "大师",
            Self::L8 => "自定义",
        }
    }

    /// 档位的一句话说明。
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::L1 => "专业引擎最低预算，走子完整合规，适合初学者熟悉规则。",
            Self::L2 => "专业引擎短预算，能识别明显得失，适合入门对弈。",
            Self::L3 => "专业引擎入门预算，具备基本战术意识。",
            Self::L4 => "专业引擎初级预算，能完成简单交换与防守。",
            Self::L5 => "专业引擎中等预算，稳定且具备计划性，适合有经验的棋手。",
            Self::L6 => "专业引擎较深预算，计算扎实，需要认真应对。",
            Self::L7 => "专业引擎高等预算，接近高手水平。",
            Self::L8 => "专业引擎可配置的深度/时间/线程上限，并非字面无限。",
        }
    }

    /// 该档位默认的搜索限制。
    ///
    /// 所有档位都保留完整走子能力；弱档通过引擎 Skill 与较浅预算降强度，
    /// 而不是随机或故意失误。
    #[must_use]
    pub const fn limits(self) -> SearchLimits {
        match self {
            Self::L1 => SearchLimits::new(4, 200),
            Self::L2 => SearchLimits::new(4, 250),
            Self::L3 => SearchLimits::new(5, 300),
            Self::L4 => SearchLimits::new(5, 400),
            Self::L5 => SearchLimits::new(6, 600),
            Self::L6 => SearchLimits::new(8, 1_000),
            Self::L7 => SearchLimits::new(12, 2_000),
            Self::L8 => SearchLimits::new(16, 5_000),
        }
    }

    /// 映射到引擎 Skill 档位（0–20）；引擎不支持时忽略。
    #[must_use]
    pub const fn skill(self) -> u8 {
        match self {
            Self::L1 => 0,
            Self::L2 => 2,
            Self::L3 => 4,
            Self::L4 => 6,
            Self::L5 => 8,
            Self::L6 => 11,
            Self::L7 => 15,
            Self::L8 => 20,
        }
    }

    /// 是否为外部引擎档位（保留给界面展示；当前所有人机档位都使用专业引擎）。
    #[must_use]
    pub const fn is_external(self) -> bool {
        matches!(self, Self::L7 | Self::L8)
    }
}

impl FromStr for StrengthLevel {
    type Err = String;

    /// 解析档位名称：接受 `l1`–`l8`、`1`–`8`，并兼容旧名
    /// `beginner`→L3、`amateur`→L5、`expert`→L6；不区分大小写。
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim().to_ascii_lowercase().as_str() {
            "l1" | "1" => Ok(Self::L1),
            "l2" | "2" => Ok(Self::L2),
            "l3" | "3" | "beginner" => Ok(Self::L3),
            "l4" | "4" => Ok(Self::L4),
            "l5" | "5" | "amateur" => Ok(Self::L5),
            "l6" | "6" | "expert" => Ok(Self::L6),
            "l7" | "7" => Ok(Self::L7),
            "l8" | "8" => Ok(Self::L8),
            other => Err(format!(
                "未知棋力档位 `{other}`，应为 l1~l8、1~8，或旧名称 beginner/amateur/expert"
            )),
        }
    }
}

/// AI 难度档位。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Difficulty {
    /// 入门：浅层、短时限。
    Beginner,
    /// 业余：中等深度与时限。
    Amateur,
    /// 高手：较深搜索与更长时限。
    Expert,
}

impl Difficulty {
    /// 该档位对应的搜索限制。
    #[must_use]
    pub const fn limits(self) -> SearchLimits {
        match self {
            Self::Beginner => SearchLimits::new(2, 100),
            Self::Amateur => SearchLimits::new(4, 500),
            Self::Expert => SearchLimits::new(6, 2000),
        }
    }

    /// 映射到棋力阶梯：入门→L3、业余→L5、高手→L6。
    #[must_use]
    pub const fn strength(self) -> StrengthLevel {
        match self {
            Self::Beginner => StrengthLevel::L3,
            Self::Amateur => StrengthLevel::L5,
            Self::Expert => StrengthLevel::L6,
        }
    }

    /// 由棋力阶梯映射回最近的旧档位，保证旧接口可继续工作。
    #[must_use]
    pub const fn from_strength(level: StrengthLevel) -> Self {
        match level {
            StrengthLevel::L1 | StrengthLevel::L2 | StrengthLevel::L3 => Self::Beginner,
            StrengthLevel::L4 | StrengthLevel::L5 => Self::Amateur,
            StrengthLevel::L6 | StrengthLevel::L7 | StrengthLevel::L8 => Self::Expert,
        }
    }
}

impl FromStr for Difficulty {
    type Err = String;

    /// 解析难度名称，不区分大小写。
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim().to_ascii_lowercase().as_str() {
            "beginner" => Ok(Self::Beginner),
            "amateur" => Ok(Self::Amateur),
            "expert" => Ok(Self::Expert),
            other => Err(format!(
                "未知难度 `{other}`，应为 beginner、amateur 或 expert"
            )),
        }
    }
}

/// 引擎错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    /// 局面无法被后端接受（例如 FEN 非法）。
    IllegalPosition(String),
    /// 当前局面没有合法着法。
    NoLegalMove,
    /// 后端内部错误，或返回的着法无法映射。
    Backend(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IllegalPosition(reason) => write!(f, "非法局面：{reason}"),
            Self::NoLegalMove => write!(f, "当前局面没有合法着法"),
            Self::Backend(reason) => write!(f, "引擎后端错误：{reason}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// 棋类引擎接口。
pub trait Engine: Send {
    /// 引擎名称。
    fn name(&self) -> &'static str;

    /// 在给定局面下搜索最佳着法。
    fn best_move(&mut self, position: &Position, limits: SearchLimits)
    -> Result<Move, EngineError>;

    /// 最近一次搜索最后报告的评估分（走子方视角）。
    ///
    /// 默认返回 `None`，表示该引擎不提供评估分。
    fn last_score(&self) -> Option<Score> {
        None
    }

    /// 引擎当前是否仍能接受搜索请求。
    ///
    /// 默认返回 `true`；持有子进程的后端应覆盖为进程存活查询，
    /// 供界面在空闲时也能量到真实连接状态。
    fn is_alive(&mut self) -> bool {
        true
    }
}

/// Pikafish 可执行文件定位与资源限制配置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PikafishConfig {
    /// 可执行文件路径；`None` 时依次查找环境变量 `XQ_PIKAFISH_BIN`、
    /// 程序同目录的 `engine/pikafish/` 与 `PATH`。
    pub path: Option<PathBuf>,
    /// 搜索线程数。
    pub threads: u8,
    /// 换位表大小（MiB）。
    pub hash_mb: u32,
    /// 引擎 Skill 档位（0–20）；`None` 表示使用引擎默认值。
    pub skill: Option<u8>,
}

impl Default for PikafishConfig {
    fn default() -> Self {
        Self {
            path: None,
            threads: 1,
            hash_mb: 64,
            skill: None,
        }
    }
}

/// 创建 AI 引擎。
///
/// 返回引擎实例与可选的回退原因：`prefer_pikafish` 为真但未启用 `pikafish` feature、
/// 找不到可执行文件或握手失败时，回退到内置 `chessai` 引擎并给出可读原因。
#[must_use]
pub fn create_engine(prefer_pikafish: bool) -> (Box<dyn Engine>, Option<String>) {
    create_engine_with(PikafishConfig::default(), prefer_pikafish)
}

/// 带配置创建 AI 引擎，便于测试中注入可执行文件路径。
#[must_use]
pub fn create_engine_with(
    config: PikafishConfig,
    prefer_pikafish: bool,
) -> (Box<dyn Engine>, Option<String>) {
    if !prefer_pikafish {
        return (Box::new(ChessAiEngine::new()), None);
    }

    #[cfg(feature = "pikafish")]
    {
        match PikafishEngine::connect(config) {
            Ok(engine) => (Box::new(engine), None),
            Err(err) => {
                let reason = format!("专业引擎不可用：{err}");
                (
                    Box::new(UnavailableEngine::new(reason.clone())),
                    Some(reason),
                )
            }
        }
    }

    #[cfg(not(feature = "pikafish"))]
    {
        let _ = config;
        let reason = "未启用 pikafish feature，专业引擎不可用".to_string();
        (
            Box::new(UnavailableEngine::new(reason.clone())),
            Some(reason),
        )
    }
}

/// 专业引擎不可用时的占位引擎：任何搜索都返回可读错误，绝不冒充弱引擎。
struct UnavailableEngine {
    reason: String,
}

impl UnavailableEngine {
    fn new(reason: String) -> Self {
        Self { reason }
    }
}

impl Engine for UnavailableEngine {
    fn name(&self) -> &'static str {
        "unavailable"
    }

    fn best_move(
        &mut self,
        _position: &Position,
        _limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        Err(EngineError::Backend(self.reason.clone()))
    }
}

/// 引擎探测结果，供界面展示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineProbe {
    /// 引擎上报的名称与版本。
    pub name: String,
    /// 实际使用的可执行文件路径。
    pub path: PathBuf,
}

/// 探测并握手一次专业引擎；成功后立即释放进程。
pub fn probe_engine(config: &PikafishConfig) -> Result<EngineProbe, EngineError> {
    #[cfg(feature = "pikafish")]
    {
        pikafish::probe(config)
    }
    #[cfg(not(feature = "pikafish"))]
    {
        let _ = config;
        Err(EngineError::Backend(
            "未启用 pikafish feature，无法探测专业引擎".to_string(),
        ))
    }
}

/// 引擎画像：档位与随机种子。
///
/// 同一 `profile` 对同一局面必须返回同一着法；不同种子可用来制造不同的弱档走法。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EngineProfile {
    /// 棋力档位。
    pub level: StrengthLevel,
    /// 随机种子；仅弱档的随机与失误选择使用。
    pub seed: u64,
}

impl EngineProfile {
    /// 默认种子，取黄金比例常量的 64 位形式。
    pub const DEFAULT_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

    /// 由档位与种子构造。
    #[must_use]
    pub const fn new(level: StrengthLevel, seed: u64) -> Self {
        Self { level, seed }
    }

    /// 使用固定默认种子构造，保证同档位的默认行为可复现。
    #[must_use]
    pub const fn for_level(level: StrengthLevel) -> Self {
        Self::new(level, Self::DEFAULT_SEED)
    }
}

/// 棋力引擎构建配置。
///
/// `limits` 为可选的搜索上限覆盖；未设置时使用档位默认值。L8 的「无限」只是
/// 产品名，实际仍受这里的深度/时间和 [`PikafishConfig::threads`] 约束。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LadderConfig {
    /// 档位与随机种子。
    pub profile: EngineProfile,
    /// 外部强引擎（Pikafish）配置。
    pub pikafish: PikafishConfig,
    /// 搜索上限覆盖；`None` 表示使用档位默认值。
    pub limits: Option<SearchLimits>,
}

impl LadderConfig {
    /// 使用默认 Pikafish 配置、不覆盖搜索上限。
    #[must_use]
    pub fn new(profile: EngineProfile) -> Self {
        Self {
            profile,
            pikafish: PikafishConfig {
                skill: Some(profile.level.skill()),
                ..PikafishConfig::default()
            },
            limits: None,
        }
    }

    /// 覆盖搜索上限，便于 L8 等档位调整深度与时间。
    #[must_use]
    pub fn with_limits(mut self, limits: SearchLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// 实际生效的搜索限制：优先使用覆盖值，否则使用档位默认值。
    #[must_use]
    pub fn limits(&self) -> SearchLimits {
        self.limits.unwrap_or_else(|| self.profile.level.limits())
    }
}

/// 按配置创建棋力引擎。
///
/// 所有人机档位统一使用专业引擎：通过 Skill 档位与搜索预算区分强弱。
/// 引擎不可用时返回 [`UnavailableEngine`] 与可读原因，绝不回退到内置弱引擎。
#[must_use]
pub fn create_ladder_engine_with(config: LadderConfig) -> (Box<dyn Engine>, Option<String>) {
    let (engine, reason) = create_engine_with(config.pikafish, true);
    (wrap_tactical_guard(engine), reason)
}

/// 为可用引擎加上一步制胜兜底；不可用占位引擎保持原样。
fn wrap_tactical_guard(engine: Box<dyn Engine>) -> Box<dyn Engine> {
    if engine.name() == "unavailable" {
        return engine;
    }
    Box::new(TacticalEngine {
        inner: engine,
        last_score: None,
    })
}

/// 战术兜底引擎：所有档位都不得放过一步制胜（将死或困毙）。
///
/// 该保证与引擎的 Skill/随机性无关，只依赖规则判定；其余局面完全交给内层引擎。
struct TacticalEngine {
    inner: Box<dyn Engine>,
    /// 最近一次搜索的评估分；兜底直接制胜时由本层给出将死分。
    last_score: Option<Score>,
}

impl Engine for TacticalEngine {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn best_move(
        &mut self,
        position: &Position,
        limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        if let Some(mv) = mate_in_one(position) {
            self.last_score = Some(Score::Mate(1));
            return Ok(mv);
        }
        self.last_score = None;
        let result = self.inner.best_move(position, limits);
        self.last_score = if result.is_ok() {
            self.inner.last_score()
        } else {
            None
        };
        result
    }

    fn last_score(&self) -> Option<Score> {
        self.last_score
    }

    fn is_alive(&mut self) -> bool {
        // 存活状态必须透传给内层真实引擎，否则界面会长期误报「已连接」。
        self.inner.is_alive()
    }
}

/// 返回一步将死或困毙对手的着法。
fn mate_in_one(position: &Position) -> Option<Move> {
    let mover = position.side_to_move();
    position.legal_moves().into_iter().find(|&mv| {
        let mut next = *position;
        next.make_move(mv).is_ok()
            && matches!(
                next.status(),
                Status::Checkmate { winner } | Status::Stalemate { winner } if winner == mover
            )
    })
}

/// 按棋力阶梯创建引擎（不带额外配置）。
///
/// 所有人机档位统一使用专业引擎；内置弱引擎仅用于测试与基准。
#[must_use]
pub fn create_ladder_engine(profile: EngineProfile) -> (Box<dyn Engine>, Option<String>) {
    create_ladder_engine_with(LadderConfig::new(profile))
}

/// 自研弱引擎：L1 随机、L2 贪心吃子、L3/L4 浅层 negamax。
///
/// 内部不保存任何跨调用状态；随机性完全由 `(profile.seed, 当前局面)` 派生的
/// 固定种子 LCG 决定，因此同一局面重复调用结果一致。
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct LadderEngine {
    profile: EngineProfile,
}

#[cfg(test)]
impl LadderEngine {
    const fn new(profile: EngineProfile) -> Self {
        Self { profile }
    }

    /// 按吃子价值排序，再按失误率选择。
    fn greedy_capture(&self, position: &Position, legal: &[Move], rng: &mut Lcg) -> Move {
        let board = position.board();
        let mut candidates: Vec<(Move, i32)> = legal
            .iter()
            .map(|&mv| {
                (
                    mv,
                    board.get(mv.to).map_or(0, |piece| piece_worth(piece.kind)),
                )
            })
            .collect();
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let _ = rng;
        candidates[0].0
    }

    /// 浅层 negamax + alpha-beta，并遵守 `limits.time_ms`。
    fn shallow_search(
        &self,
        position: &Position,
        legal: &[Move],
        limits: SearchLimits,
        rng: &mut Lcg,
    ) -> Move {
        let depth = match self.profile.level {
            StrengthLevel::L4 => 2,
            _ => 1,
        };
        let mut ctx = SearchCtx {
            deadline: Instant::now() + Duration::from_millis(limits.time_ms.max(1)),
            aborted: false,
        };

        let mut scored: Vec<(Move, i32)> = Vec::with_capacity(legal.len());
        for &mv in legal {
            if ctx.time_up() {
                break;
            }
            let next = apply_move(position, mv);
            let score = -negamax(&next, depth - 1, -SCORE_INF, SCORE_INF, &mut ctx);
            if ctx.aborted {
                break;
            }
            scored.push((mv, score));
        }

        // 时间过于紧张时退回第一个合法着法，仍是确定的合法着法。
        if scored.is_empty() {
            return legal[0];
        }
        scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let _ = rng;
        scored[0].0
    }
}

#[cfg(test)]
impl Engine for LadderEngine {
    fn name(&self) -> &'static str {
        "ladder-local"
    }

    fn best_move(
        &mut self,
        position: &Position,
        limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        let legal = position.legal_moves();
        if legal.is_empty() {
            return Err(EngineError::NoLegalMove);
        }

        let mut rng = Lcg::new(position_seed(self.profile.seed, position));
        match self.profile.level {
            StrengthLevel::L1 => Ok(legal[rng.below(legal.len())]),
            StrengthLevel::L2 => Ok(self.greedy_capture(position, &legal, &mut rng)),
            StrengthLevel::L3 | StrengthLevel::L4 => {
                Ok(self.shallow_search(position, &legal, limits, &mut rng))
            }
            // 更高档位由工厂交给强引擎，这里仅作兜底。
            StrengthLevel::L5 | StrengthLevel::L6 | StrengthLevel::L7 | StrengthLevel::L8 => {
                Ok(legal[0])
            }
        }
    }
}

/// 可复现的线性同余生成器（仅测试用）。
#[cfg(test)]
struct Lcg {
    state: u64,
}

#[cfg(test)]
impl Lcg {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.state
    }

    /// 返回 `[0, n)` 内的值；`n` 必须大于 0。
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() >> 33) as usize % n
    }
}

/// 由种子与当前局面派生固定随机种子，保证同一局面重复调用结果一致。
#[cfg(test)]
fn position_seed(seed: u64, position: &Position) -> u64 {
    // FNV-1a 64 位哈希，仅用于稳定派生，不追求密码学强度。
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for &byte in position.to_fen().as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    splitmix64(seed ^ hash)
}

/// SplitMix64 混淆，打散相近种子的高位。
#[cfg(test)]
fn splitmix64(value: u64) -> u64 {
    let mut x = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// 棋子的基础价值，用于吃子排序与静态评估（仅测试用）。
#[cfg(test)]
const fn piece_worth(kind: PieceKind) -> i32 {
    match kind {
        PieceKind::King => 10_000,
        PieceKind::Chariot => 900,
        PieceKind::Cannon => 450,
        PieceKind::Horse => 400,
        PieceKind::Elephant => 200,
        PieceKind::Advisor => 200,
        PieceKind::Pawn => 100,
    }
}

/// 静态评估：子力价值 + 兵/卒过河加分 + 简单机动性，返回当前走子方视角的分数（仅测试用）。
#[cfg(test)]
fn evaluate(position: &Position) -> i32 {
    let side = position.side_to_move();
    let board = position.board();
    let mut score = 0;
    for index in 0..90 {
        let Some(square) = Square::from_index(index) else {
            continue;
        };
        let Some(piece) = board.get(square) else {
            continue;
        };
        let mut value = piece_worth(piece.kind);
        if piece.kind == PieceKind::Pawn && pawn_crossed_river(piece.color, square) {
            value += 100;
        }
        if piece.color == side {
            score += value;
        } else {
            score -= value;
        }
    }

    let my_mobility = pseudo_legal_moves(board, side).len() as i32;
    let opp_mobility = pseudo_legal_moves(board, side.opposite()).len() as i32;
    score + (my_mobility - opp_mobility) * 2
}

/// 兵/卒是否已过河（仅测试用）。
#[cfg(test)]
const fn pawn_crossed_river(color: Color, square: Square) -> bool {
    match color {
        Color::Red => square.rank >= 5,
        Color::Black => square.rank <= 4,
    }
}

/// 搜索用的分值上界（仅测试用）。
#[cfg(test)]
const SCORE_INF: i32 = i32::MAX / 4;
/// 将死分值（仅测试用）。
#[cfg(test)]
const SCORE_MATE: i32 = 1_000_000;

/// 搜索上下文：时间上限与中止标记（仅测试用）。
#[cfg(test)]
struct SearchCtx {
    deadline: Instant,
    aborted: bool,
}

#[cfg(test)]
impl SearchCtx {
    fn time_up(&mut self) -> bool {
        if self.aborted {
            return true;
        }
        if Instant::now() >= self.deadline {
            self.aborted = true;
        }
        self.aborted
    }
}

/// negamax + alpha-beta，`depth == 0` 时返回静态评估。
#[cfg(test)]
fn negamax(position: &Position, depth: u32, mut alpha: i32, beta: i32, ctx: &mut SearchCtx) -> i32 {
    if ctx.time_up() {
        return 0;
    }
    if depth == 0 {
        return evaluate(position);
    }
    let legal = position.legal_moves();
    if legal.is_empty() {
        // 中国象棋中困毙同样判负，因此无着法一律视为最差。
        return -SCORE_MATE;
    }

    let mut best = -SCORE_INF;
    for mv in legal {
        let next = apply_move(position, mv);
        let score = -negamax(&next, depth - 1, -beta, -alpha, ctx);
        if ctx.aborted {
            break;
        }
        if score > best {
            best = score;
        }
        if score > alpha {
            alpha = score;
        }
        if alpha >= beta {
            break;
        }
    }
    best
}

/// 在已知合法着法下直接落子，跳过重复的合法性校验以降低搜索开销。
#[cfg(test)]
fn apply_move(position: &Position, mv: Move) -> Position {
    let mut board = *position.board();
    let Some(piece) = board.get(mv.from) else {
        return *position;
    };
    board.set(mv.to, Some(piece));
    board.set(mv.from, None);
    Position::new(board, position.side_to_move().opposite())
}

/// 解析 UCI `bestmove` 行，例如 `bestmove a3a4 ponder c3c4`。
///
/// 忽略 `ponder` 等后续字段；`bestmove (none)` 或非法坐标返回 `None`。
#[must_use]
pub fn parse_bestmove(line: &str) -> Option<Move> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "bestmove" {
        return None;
    }
    parts.next()?.parse::<Move>().ok()
}

/// 基于 `chessai` 的默认引擎。
#[derive(Clone, Copy, Debug, Default)]
pub struct ChessAiEngine;

impl ChessAiEngine {
    /// 创建引擎实例。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Engine for ChessAiEngine {
    fn name(&self) -> &'static str {
        "chessai"
    }

    fn best_move(
        &mut self,
        position: &Position,
        limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        let legal = position.legal_moves();
        if legal.is_empty() {
            return Err(EngineError::NoLegalMove);
        }

        let fen = position.to_fen();
        // 每次搜索都使用全新实例与最小换位表，避免跨调用状态污染并控制构造开销。
        let mut backend = chessai::Engine::builder()
            .hash_size(1)
            .use_book(false)
            .threads(1)
            .build();
        backend.set_fen(&fen).map_err(|err| {
            EngineError::IllegalPosition(format!("chessai 拒绝 FEN `{fen}`：{err}"))
        })?;

        let depth = limits.depth.clamp(1, 64) as u8;
        let info = backend.search(
            chessai::Limits::new()
                .depth(depth)
                .time(Duration::from_millis(limits.time_ms)),
        );
        let Some(best) = info.best_move else {
            return Err(EngineError::NoLegalMove);
        };

        let mv = Move::new(convert_square(best.src())?, convert_square(best.dst())?);
        if !legal.contains(&mv) {
            return Err(EngineError::Backend(format!(
                "chessai 返回的着法 {mv}（原始 `{best}`）不在合法着法集合中"
            )));
        }
        Ok(mv)
    }
}

/// 将 chessai 坐标换算为 xq-core 坐标。
///
/// 两者索引约定相同（`rank * 9 + file`，rank 0 为红方底线），因此直接复用列与行。
fn convert_square(square: chessai::Square) -> Result<Square, EngineError> {
    Square::new(square.file(), square.rank())
        .map_err(|err| EngineError::Backend(format!("无法换算坐标 `{square}`：{err}")))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use xq_core::{Color, Status, parse_xiangqi_fen};

    use super::*;

    /// 简单线性同余生成器，保证测试可复现。
    fn lcg_next(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state >> 33
    }

    #[test]
    fn returned_moves_are_always_legal() {
        let mut position = Position::startpos();
        let mut rng = 0xDEAD_BEEF_CAFE_F00D_u64;
        let mut checked = 0usize;

        while checked < 40 {
            let legal = position.legal_moves();
            if legal.is_empty() {
                break;
            }
            let index = (lcg_next(&mut rng) as usize) % legal.len();
            position
                .make_move(legal[index])
                .expect("随机挑选的着法应当合法");

            let legal = position.legal_moves();
            if legal.is_empty() {
                break;
            }

            let mut engine = ChessAiEngine::new();
            let best = engine
                .best_move(&position, SearchLimits::new(1, 30))
                .expect("存在合法着法时不应报错");
            assert!(
                legal.contains(&best),
                "返回着法 {best} 不在当前局面的合法着法集合中"
            );
            checked += 1;
        }

        assert!(checked >= 30, "随机游走仅生成了 {checked} 个可测试局面");
    }

    #[test]
    fn finds_mate_in_one() {
        let position =
            parse_xiangqi_fen("4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1").expect("测试 FEN 合法");
        let mut engine = ChessAiEngine::new();
        let mv = engine
            .best_move(&position, Difficulty::Expert.limits())
            .expect("应当找到一步杀");

        let mut next = position;
        next.make_move(mv).expect("返回的着法应当合法");
        assert_eq!(next.status(), Status::Checkmate { winner: Color::Red });
    }

    #[test]
    fn difficulty_limits_grow_with_level() {
        let beginner = Difficulty::Beginner.limits();
        let amateur = Difficulty::Amateur.limits();
        let expert = Difficulty::Expert.limits();

        assert!(beginner.depth < amateur.depth && amateur.depth < expert.depth);
        assert!(beginner.time_ms < amateur.time_ms && amateur.time_ms < expert.time_ms);
        assert!(
            beginner.depth >= 1 && expert.time_ms > 0,
            "限制必须是可执行的正值"
        );
    }

    #[test]
    fn respects_time_limit() {
        let position = Position::startpos();
        let mut engine = ChessAiEngine::new();
        let start = Instant::now();
        engine
            .best_move(&position, SearchLimits::new(8, 50))
            .expect("开局存在合法着法");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "搜索耗时 {:?} 超过 500ms 上限",
            start.elapsed()
        );
    }

    #[test]
    fn is_deterministic() {
        let position = parse_xiangqi_fen(
            "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1",
        )
        .expect("开局 FEN 合法");
        let limits = SearchLimits::new(3, 2_000);

        let first = ChessAiEngine::new()
            .best_move(&position, limits)
            .expect("首次搜索应成功");
        let second = ChessAiEngine::new()
            .best_move(&position, limits)
            .expect("再次搜索应成功");

        assert_eq!(first, second);
    }

    #[test]
    fn no_legal_moves_returns_error() {
        let position =
            parse_xiangqi_fen("R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1").expect("测试 FEN 合法");
        assert!(position.legal_moves().is_empty(), "测试局面应无合法着法");
        let mut engine = ChessAiEngine::new();
        assert_eq!(
            engine.best_move(&position, SearchLimits::new(2, 100)),
            Err(EngineError::NoLegalMove)
        );
    }

    #[test]
    fn parse_info_score_reads_cp_and_mate() {
        assert_eq!(
            parse_info_score("info depth 10 score cp 42 nodes 1234"),
            Some(Score::Cp(42))
        );
        assert_eq!(
            parse_info_score("info depth 8 seldepth 12 multipv 1 score cp -120 nodes 900 pv h2e2"),
            Some(Score::Cp(-120))
        );
        assert_eq!(
            parse_info_score("info depth 12 score mate 3 nodes 777 pv b0b9"),
            Some(Score::Mate(3))
        );
        assert_eq!(
            parse_info_score("info score mate -2 depth 14"),
            Some(Score::Mate(-2))
        );
    }

    #[test]
    fn parse_info_score_ignores_non_info_and_missing_score() {
        assert_eq!(parse_info_score("bestmove a3a4 ponder c3c4"), None);
        assert_eq!(parse_info_score("info depth 10 nodes 42 pv a0a1"), None);
        assert_eq!(parse_info_score("info string score cp 42"), None);
        assert_eq!(parse_info_score(""), None);
    }

    #[test]
    fn score_centipawns_folds_mate_scores_beyond_threshold() {
        assert_eq!(Score::Cp(42).centipawns(), 42);
        assert!(Score::Mate(3).centipawns() >= 9_000);
        assert!(Score::Mate(-3).centipawns() <= -9_000);
        assert_eq!(Score::Mate(3).centipawns(), -Score::Mate(-3).centipawns());
    }

    #[test]
    fn parse_bestmove_handles_common_lines() {
        let expected = Move::new(
            Square::new(0, 3).expect("合法坐标"),
            Square::new(0, 4).expect("合法坐标"),
        );
        assert_eq!(parse_bestmove("bestmove a3a4"), Some(expected));
        assert_eq!(parse_bestmove("  bestmove   a3a4  "), Some(expected));
        assert_eq!(parse_bestmove("bestmove a3a4 ponder c3c4"), Some(expected));
    }

    #[test]
    fn parse_bestmove_rejects_invalid_lines() {
        assert_eq!(parse_bestmove("bestmove (none)"), None);
        assert_eq!(parse_bestmove("bestmove"), None);
        assert_eq!(parse_bestmove("info depth 10 score cp 0"), None);
        assert_eq!(parse_bestmove("bestmove z9z9"), None);
        assert_eq!(parse_bestmove("bestmove a3a4a5"), None);
        assert_eq!(parse_bestmove(""), None);
    }

    #[test]
    fn create_engine_without_preference_uses_chessai() {
        let (engine, reason) = create_engine(false);
        assert_eq!(engine.name(), "chessai");
        assert!(reason.is_none());
    }

    #[cfg(not(feature = "pikafish"))]
    #[test]
    fn prefer_pikafish_without_feature_reports_unavailable() {
        let (engine, reason) = create_engine(true);
        assert_eq!(engine.name(), "unavailable");
        let reason = reason.expect("缺少 feature 时应返回不可用原因");
        assert!(
            reason.contains("未启用"),
            "不可用原因应提到未启用 feature：{reason}"
        );
    }

    #[cfg(feature = "pikafish")]
    #[test]
    fn missing_binary_reports_unavailable() {
        let config = PikafishConfig {
            path: Some(PathBuf::from("xq-pikafish-binary-that-does-not-exist")),
            ..PikafishConfig::default()
        };
        let (engine, reason) = create_engine_with(config, true);
        assert_eq!(engine.name(), "unavailable");
        let reason = reason.expect("缺少二进制时应返回不可用原因");
        assert!(
            reason.contains("Pikafish"),
            "不可用原因应提到 Pikafish：{reason}"
        );
    }

    #[test]
    fn real_pikafish_returns_legal_move_when_configured() {
        let Some(path) = std::env::var_os("XQ_PIKAFISH_BIN") else {
            return;
        };
        #[cfg(not(feature = "pikafish"))]
        let _ = path;
        #[cfg(feature = "pikafish")]
        {
            let config = PikafishConfig {
                path: Some(PathBuf::from(path)),
                ..PikafishConfig::default()
            };
            let (mut engine, reason) = create_engine_with(config, true);
            assert!(reason.is_none(), "真实 Pikafish 应握手成功：{reason:?}");

            let position = Position::startpos();
            let mv = engine
                .best_move(&position, SearchLimits::new(4, 300))
                .expect("开局应返回着法");
            assert!(
                position.legal_moves().contains(&mv),
                "返回着法 {mv} 不在合法着法集合中"
            );
        }
    }

    #[test]
    fn weak_levels_always_return_legal_moves() {
        let mut position = Position::startpos();
        let mut rng = 0x0BAD_F00D_1234_5678_u64;
        let mut checked = 0usize;

        while checked < 32 {
            let legal = position.legal_moves();
            if legal.is_empty() {
                break;
            }
            // 先随机走一步，累积出多种局面再逐个档位验证。
            position
                .make_move(legal[(lcg_next(&mut rng) as usize) % legal.len()])
                .expect("随机挑选的着法应当合法");

            let legal = position.legal_moves();
            if legal.is_empty() {
                break;
            }

            for level in [
                StrengthLevel::L1,
                StrengthLevel::L2,
                StrengthLevel::L3,
                StrengthLevel::L4,
            ] {
                let mut engine = LadderEngine::new(EngineProfile::for_level(level));
                let best = engine
                    .best_move(&position, level.limits())
                    .expect("存在合法着法时弱引擎不应报错");
                assert!(
                    legal.contains(&best),
                    "{level:?} 返回的着法 {best} 不在合法着法集合中"
                );
            }
            checked += 1;
        }

        assert!(checked >= 30, "随机游走仅生成了 {checked} 个可测试局面");
    }

    #[test]
    fn weak_engine_is_deterministic_for_same_profile_and_position() {
        let position = Position::startpos();
        for level in [
            StrengthLevel::L1,
            StrengthLevel::L2,
            StrengthLevel::L3,
            StrengthLevel::L4,
        ] {
            let profile = EngineProfile::new(level, 0xABCD_1234_5678_9F01);
            // 给足时间，避免超时中止干扰可复现性。
            let limits = SearchLimits::new(level.limits().depth, 10_000);
            let first = LadderEngine::new(profile)
                .best_move(&position, limits)
                .expect("开局应返回着法");
            let second = LadderEngine::new(profile)
                .best_move(&position, limits)
                .expect("开局应返回着法");
            assert_eq!(first, second, "{level:?} 同一引擎重复调用结果应一致");
        }
    }

    #[test]
    fn l1_randomizes_across_seeds() {
        let position = Position::startpos();
        let mut seen = std::collections::HashSet::new();
        for seed in 0..64u64 {
            let mut engine = LadderEngine::new(EngineProfile::new(StrengthLevel::L1, seed));
            let mv = engine
                .best_move(&position, StrengthLevel::L1.limits())
                .expect("开局应返回着法");
            seen.insert(mv);
        }
        assert!(seen.len() > 1, "L1 在不同种子下应产生不止一种着法");
    }

    #[test]
    fn l2_sometimes_takes_free_piece() {
        // 红车可白吃 a5 的黑马，其余均为安静着法；不同种子应至少有一次选择吃子。
        let position =
            parse_xiangqi_fen("4k4/9/9/9/n8/9/9/9/9/R2K5 w - - 0 1").expect("测试 FEN 合法");
        let capture = "a0a5".parse::<Move>().expect("坐标格式合法");
        assert!(
            position.legal_moves().contains(&capture),
            "测试局面应包含白吃一子的着法"
        );

        let mut captured = false;
        for seed in 0..64u64 {
            let mut engine = LadderEngine::new(EngineProfile::new(StrengthLevel::L2, seed));
            let mv = engine
                .best_move(&position, StrengthLevel::L2.limits())
                .expect("存在合法着法");
            assert!(
                position.legal_moves().contains(&mv),
                "L2 返回的着法 {mv} 必须合法"
            );
            if mv == capture {
                captured = true;
                break;
            }
        }
        assert!(captured, "多试若干种子后 L2 应至少选择一次白吃一子");
    }

    #[test]
    fn search_levels_respect_loose_time_bound() {
        let position = Position::startpos();
        for level in [StrengthLevel::L3, StrengthLevel::L4] {
            let mut engine = LadderEngine::new(EngineProfile::for_level(level));
            let limits = level.limits();
            let start = Instant::now();
            let mv = engine.best_move(&position, limits).expect("开局应返回着法");
            let elapsed = start.elapsed();
            assert!(
                elapsed < Duration::from_millis(1_000),
                "{level:?} 搜索耗时 {elapsed:?} 超过 1s 宽松上限"
            );
            assert!(
                position.legal_moves().contains(&mv),
                "{level:?} 返回的着法 {mv} 必须合法"
            );
        }
    }

    #[test]
    fn difficulty_maps_to_and_from_strength() {
        assert_eq!(Difficulty::Beginner.strength(), StrengthLevel::L3);
        assert_eq!(Difficulty::Amateur.strength(), StrengthLevel::L5);
        assert_eq!(Difficulty::Expert.strength(), StrengthLevel::L6);

        assert_eq!(
            Difficulty::from_strength(StrengthLevel::L3),
            Difficulty::Beginner
        );
        assert_eq!(
            Difficulty::from_strength(StrengthLevel::L5),
            Difficulty::Amateur
        );
        assert_eq!(
            Difficulty::from_strength(StrengthLevel::L6),
            Difficulty::Expert
        );
    }

    #[test]
    fn strength_level_parses_old_and_new_names() {
        let cases = [
            ("l1", StrengthLevel::L1),
            ("L2", StrengthLevel::L2),
            ("3", StrengthLevel::L3),
            ("l4", StrengthLevel::L4),
            ("5", StrengthLevel::L5),
            ("L6", StrengthLevel::L6),
            ("7", StrengthLevel::L7),
            ("l8", StrengthLevel::L8),
            ("beginner", StrengthLevel::L3),
            ("amateur", StrengthLevel::L5),
            ("expert", StrengthLevel::L6),
            ("  L5  ", StrengthLevel::L5),
        ];
        for (text, expected) in cases {
            assert_eq!(
                text.parse::<StrengthLevel>(),
                Ok(expected),
                "解析 `{text}` 失败"
            );
        }

        let err = "l9".parse::<StrengthLevel>().expect_err("非法档位应报错");
        assert!(err.contains("l1"), "错误信息应说明合法取值：{err}");
    }

    #[test]
    fn ladder_factory_never_returns_internal_engine() {
        for level in StrengthLevel::ALL {
            let (engine, reason) = create_ladder_engine(EngineProfile::for_level(level));
            assert_ne!(
                engine.name(),
                "ladder-local",
                "{level:?} 不得使用自研弱引擎"
            );
            assert_ne!(engine.name(), "chessai", "{level:?} 不得回退 chessai");
            if let Some(reason) = reason {
                assert_eq!(
                    engine.name(),
                    "unavailable",
                    "{level:?} 不可用时应返回占位引擎"
                );
                assert!(
                    reason.contains("不可用") || reason.contains("Pikafish"),
                    "{level:?} 原因应可读：{reason}"
                );
            }
        }
    }

    #[test]
    fn ladder_config_limits_prefers_override() {
        let profile = EngineProfile::for_level(StrengthLevel::L8);
        let default_config = LadderConfig::new(profile);
        assert_eq!(default_config.limits(), StrengthLevel::L8.limits());

        let custom = SearchLimits::new(30, 12_000);
        let config = default_config.with_limits(custom);
        assert_eq!(config.limits(), custom);
        assert_ne!(config.limits(), StrengthLevel::L8.limits());

        // L8 的「无限」只是产品名，覆盖后仍以配置值为准。
        let config = LadderConfig::new(profile).with_limits(SearchLimits::new(40, 20_000));
        assert_eq!(config.limits().depth, 40);
        assert_eq!(config.limits().time_ms, 20_000);

        // 未覆盖时各档位回落到默认值。
        for level in StrengthLevel::ALL {
            assert_eq!(
                LadderConfig::new(EngineProfile::for_level(level)).limits(),
                level.limits()
            );
        }
    }

    #[cfg(not(feature = "pikafish"))]
    #[test]
    fn all_levels_unavailable_without_feature() {
        for level in StrengthLevel::ALL {
            let (engine, reason) =
                create_ladder_engine_with(LadderConfig::new(EngineProfile::for_level(level)));
            assert_eq!(engine.name(), "unavailable", "{level:?} 不应回退内置引擎");
            let reason = reason.expect("未启用 pikafish 时应返回不可用原因");
            assert!(
                reason.contains("未启用"),
                "{level:?} 的原因应说明未启用 feature：{reason}"
            );
        }
    }

    #[cfg(feature = "pikafish")]
    #[test]
    fn all_levels_unavailable_when_binary_missing() {
        for level in StrengthLevel::ALL {
            let config = LadderConfig {
                profile: EngineProfile::for_level(level),
                pikafish: PikafishConfig {
                    path: Some(PathBuf::from("xq-ladder-missing-pikafish-binary")),
                    ..PikafishConfig::default()
                },
                limits: None,
            };
            let (engine, reason) = create_ladder_engine_with(config);
            assert_eq!(engine.name(), "unavailable", "{level:?} 不应回退内置引擎");
            let reason = reason.expect("缺失二进制时应返回不可用原因");
            assert!(
                reason.contains("Pikafish"),
                "{level:?} 的原因应提到 Pikafish：{reason}"
            );
        }
    }

    #[test]
    fn skill_increases_with_level() {
        let skills: Vec<u8> = StrengthLevel::ALL
            .iter()
            .map(|level| level.skill())
            .collect();
        assert!(
            skills.windows(2).all(|pair| pair[0] < pair[1]),
            "{skills:?}"
        );
        assert_eq!(skills.first(), Some(&0));
        assert_eq!(skills.last(), Some(&20));
    }

    #[test]
    fn ladder_config_sets_skill_per_level() {
        for level in StrengthLevel::ALL {
            let config = LadderConfig::new(EngineProfile::for_level(level));
            assert_eq!(config.pikafish.skill, Some(level.skill()), "{level:?}");
        }
    }

    #[test]
    fn only_external_levels_are_marked_external() {
        for level in StrengthLevel::ALL {
            assert_eq!(
                level.is_external(),
                matches!(level, StrengthLevel::L7 | StrengthLevel::L8),
                "{level:?} 的外置标记不正确"
            );
        }
    }

    #[test]
    fn strength_metadata_is_consistent() {
        assert_eq!(StrengthLevel::ALL.len(), 8);
        for (offset, level) in StrengthLevel::ALL.into_iter().enumerate() {
            assert_eq!(level.index(), offset as u8 + 1);
            assert!(!level.label().is_empty());
            assert!(!level.description().is_empty());
            assert!(level.limits().depth >= 1);
            assert!(level.limits().time_ms > 0);
        }
        for level in StrengthLevel::ALL {
            assert!(
                !level.description().contains("随机") && !level.description().contains("失误"),
                "{level:?} 的产品描述不得暗示随机或故意失误"
            );
        }
    }

    /// 只返回首个合法着法的假引擎：用于证明兜底逻辑不依赖内层引擎强度。
    struct FirstLegalEngine;

    impl Engine for FirstLegalEngine {
        fn name(&self) -> &'static str {
            "first-legal"
        }

        fn best_move(
            &mut self,
            position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, EngineError> {
            position
                .legal_moves()
                .first()
                .copied()
                .ok_or(EngineError::NoLegalMove)
        }
    }

    #[test]
    fn tactical_guard_never_misses_mate_in_one() {
        let mut engine = wrap_tactical_guard(Box::new(FirstLegalEngine));
        let position =
            parse_xiangqi_fen("4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1").expect("测试 FEN 合法");
        let mv = engine
            .best_move(&position, SearchLimits::new(1, 10))
            .expect("兜底应返回着法");
        let mut next = position;
        next.make_move(mv).expect("兜底着法必须合法");
        assert!(
            matches!(
                next.status(),
                Status::Checkmate { winner: Color::Red } | Status::Stalemate { winner: Color::Red }
            ),
            "兜底必须直接一步制胜，实际走 {mv}"
        );
    }

    /// 声明自身已退出的假引擎，用于验证包装层透传存活状态。
    struct DeadEngine;

    impl Engine for DeadEngine {
        fn name(&self) -> &'static str {
            "dead"
        }

        fn best_move(
            &mut self,
            _position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, EngineError> {
            Err(EngineError::Backend("引擎进程已退出".to_string()))
        }

        fn is_alive(&mut self) -> bool {
            false
        }
    }

    #[test]
    fn tactical_guard_forwards_liveness() {
        let mut engine = wrap_tactical_guard(Box::new(DeadEngine));
        assert!(!engine.is_alive(), "战术兜底必须透传内层引擎的存活状态");
    }

    #[test]
    fn tactical_guard_keeps_unavailable_engine_unwrapped() {
        let (engine, reason) = create_ladder_engine_with(LadderConfig {
            profile: EngineProfile::for_level(StrengthLevel::L1),
            pikafish: PikafishConfig {
                path: Some(PathBuf::from("xq-missing-pikafish-binary")),
                ..PikafishConfig::default()
            },
            limits: None,
        });
        assert_eq!(engine.name(), "unavailable", "不可用引擎不得被兜底包装");
        assert!(reason.is_some(), "应透传不可用原因");
    }
}
