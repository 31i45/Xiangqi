//! 对局计时与每步用时分配。
//!
//! 时钟只负责「剩余时间、轮到谁、是否超时」；对局裁决仍由会话层完成。
//! 所有方法都接受显式 `now`，便于用固定时间测试超时边界。

use std::time::Instant;

use xq_core::Color;

/// 时间制：初始时间与每步加秒（毫秒）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeControl {
    /// 每方初始时间（毫秒）。
    pub initial_ms: u64,
    /// 每走一步增加的毫秒数。
    pub increment_ms: u64,
}

impl TimeControl {
    /// 创建时间制；初始时间至少 1 毫秒，避免零时间直接判负。
    #[must_use]
    pub const fn new(initial_ms: u64, increment_ms: u64) -> Self {
        Self {
            initial_ms: if initial_ms < 1 { 1 } else { initial_ms },
            increment_ms,
        }
    }

    /// 快棋：10 分钟 + 5 秒。
    #[must_use]
    pub const fn rapid() -> Self {
        Self::new(10 * 60_000, 5_000)
    }

    /// 慢棋：30 分钟 + 10 秒。
    #[must_use]
    pub const fn classical() -> Self {
        Self::new(30 * 60_000, 10_000)
    }
}

impl Default for TimeControl {
    fn default() -> Self {
        Self::rapid()
    }
}

/// 计时快照，供界面渲染。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSnapshot {
    /// 红方剩余毫秒。
    pub red_ms: u64,
    /// 黑方剩余毫秒。
    pub black_ms: u64,
    /// 每步加秒毫秒。
    pub increment_ms: u64,
    /// 每方初始毫秒。
    pub initial_ms: u64,
    /// 正在计时的一方；暂停时为 `None`。
    pub active: Option<Color>,
}

impl ClockSnapshot {
    /// 某一方的剩余毫秒。
    #[must_use]
    pub const fn remaining(self, side: Color) -> u64 {
        match side {
            Color::Red => self.red_ms,
            Color::Black => self.black_ms,
        }
    }
}

/// 一局对局的计时器。
#[derive(Clone, Debug)]
pub(crate) struct GameClock {
    control: TimeControl,
    red_ms: u64,
    black_ms: u64,
    active: Option<Color>,
    /// 当前计时段的开始时刻；`active` 为 `None` 时无意义。
    since: Option<Instant>,
}

impl GameClock {
    /// 从 `side` 开始计时。
    pub(crate) fn new(control: TimeControl, side: Color, now: Instant) -> Self {
        Self {
            control,
            red_ms: control.initial_ms,
            black_ms: control.initial_ms,
            active: Some(side),
            since: Some(now),
        }
    }

    /// 时间制。
    pub(crate) fn control(&self) -> TimeControl {
        self.control
    }

    /// 暂停计时。
    pub(crate) fn pause(&mut self, now: Instant) {
        self.apply_elapsed(now);
        self.active = None;
        self.since = None;
    }

    /// 冻结计时：保持 `active` 不变，但不累计本次调用之前的流逝时间。
    ///
    /// 用于引擎故障导致的临时停摆；恢复后从当前时刻继续，避免把停摆时长
    /// 一次性扣到某一方。用户主动暂停时 `active` 为 `None`，本方法不生效。
    pub(crate) fn hold(&mut self, now: Instant) {
        if self.active.is_some() {
            self.since = Some(now);
        }
    }

    /// 把当前计时段已用时间从 `active` 方扣除；返回是否有人超时。
    pub(crate) fn apply_elapsed(&mut self, now: Instant) -> Option<Color> {
        let (Some(active), Some(since)) = (self.active, self.since) else {
            return None;
        };
        let elapsed = now.saturating_duration_since(since).as_millis() as u64;
        self.since = Some(now);
        let remaining = self.remaining_mut(active);
        *remaining = remaining.saturating_sub(elapsed);
        if *remaining == 0 {
            self.active = None;
            self.since = None;
            return Some(active);
        }
        None
    }

    /// 一方走完一步：扣除用时、加上加秒，并把计时切到对方。
    ///
    /// 若该方在走子前已耗尽时间，返回超时方并停止计时。
    pub(crate) fn on_move(&mut self, mover: Color, now: Instant) -> Option<Color> {
        if let Some(timed_out) = self.apply_elapsed(now) {
            return Some(timed_out);
        }
        let increment = self.control.increment_ms;
        let remaining = self.remaining_mut(mover);
        *remaining = remaining.saturating_add(increment);
        self.active = Some(mover.opposite());
        self.since = Some(now);
        None
    }

    /// 按已有剩余时间恢复计时，并从 `side` 继续。
    ///
    /// 剩余时间按原样写入；某方为 0 时会在下一次计时检查中判定超时。
    pub(crate) fn restore(
        control: TimeControl,
        red_ms: u64,
        black_ms: u64,
        side: Color,
        now: Instant,
    ) -> Self {
        Self {
            control,
            red_ms,
            black_ms,
            active: Some(side),
            since: Some(now),
        }
    }

    /// 从 `side` 恢复计时。
    pub(crate) fn resume(&mut self, side: Color, now: Instant) {
        self.active = Some(side);
        self.since = Some(now);
    }

    /// 重新开始计时。
    pub(crate) fn restart(&mut self, side: Color, now: Instant) {
        self.red_ms = self.control.initial_ms;
        self.black_ms = self.control.initial_ms;
        self.active = Some(side);
        self.since = Some(now);
    }

    /// 生成当前剩余时间快照（含正在流逝的时间，不修改内部状态）。
    pub(crate) fn snapshot(&self, now: Instant) -> ClockSnapshot {
        let mut red = self.red_ms;
        let mut black = self.black_ms;
        if let (Some(active), Some(since)) = (self.active, self.since) {
            let elapsed = now.saturating_duration_since(since).as_millis() as u64;
            match active {
                Color::Red => red = red.saturating_sub(elapsed),
                Color::Black => black = black.saturating_sub(elapsed),
            }
        }
        ClockSnapshot {
            red_ms: red,
            black_ms: black,
            increment_ms: self.control.increment_ms,
            initial_ms: self.control.initial_ms,
            active: self.active,
        }
    }

    /// 某一方的剩余毫秒（不含正在流逝的时间）。
    pub(crate) fn remaining(&self, side: Color) -> u64 {
        match side {
            Color::Red => self.red_ms,
            Color::Black => self.black_ms,
        }
    }

    fn remaining_mut(&mut self, side: Color) -> &mut u64 {
        match side {
            Color::Red => &mut self.red_ms,
            Color::Black => &mut self.black_ms,
        }
    }
}

/// 为 AI 分配本步思考时间。
///
/// 目标：在剩余时间内稳定完成对局，不把时间花光，也不因预算过小显得呆滞。
/// - 预留约 30 步的余量，并加上大部分加秒；
/// - 不超过档位默认上限 `base_ms`，也不少于 50ms；
/// - 始终给时钟留下至少 50ms 安全边际。
#[must_use]
pub(crate) fn ai_budget_ms(remaining_ms: u64, increment_ms: u64, base_ms: u64) -> u64 {
    let safe = remaining_ms.saturating_sub(50).max(50);
    let share = remaining_ms / 30 + increment_ms.saturating_mul(4) / 5;
    share.clamp(50, base_ms.max(50)).min(safe)
}

/// 把毫秒格式化为 `分:秒` 或 `秒.十分位`。
#[must_use]
pub fn format_clock(ms: u64) -> String {
    let total_seconds = ms / 1_000;
    if total_seconds >= 60 {
        format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
    } else {
        format!("{}.{}", total_seconds, (ms % 1_000) / 100)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn move_deducts_elapsed_and_adds_increment() {
        let start = Instant::now();
        let mut clock = GameClock::new(TimeControl::new(60_000, 2_000), Color::Red, start);

        assert_eq!(
            clock.on_move(Color::Red, start + Duration::from_millis(1_500)),
            None
        );
        assert_eq!(
            clock.remaining(Color::Red),
            60_500,
            "应扣 1500ms 再加 2000ms"
        );
        assert_eq!(clock.remaining(Color::Black), 60_000);
        assert_eq!(
            clock.snapshot(start + Duration::from_millis(1_500)).active,
            Some(Color::Black)
        );
    }

    #[test]
    fn timeout_reports_side_and_stops_clock() {
        let start = Instant::now();
        let mut clock = GameClock::new(TimeControl::new(1_000, 0), Color::Red, start);
        assert_eq!(
            clock.apply_elapsed(start + Duration::from_millis(1_200)),
            Some(Color::Red)
        );
        assert_eq!(clock.remaining(Color::Red), 0);
        assert_eq!(
            clock.snapshot(start + Duration::from_millis(2_000)).active,
            None
        );
    }

    #[test]
    fn snapshot_counts_live_elapsed_without_mutating() {
        let start = Instant::now();
        let clock = GameClock::new(TimeControl::new(10_000, 0), Color::Black, start);
        let snap = clock.snapshot(start + Duration::from_millis(2_500));
        assert_eq!(snap.black_ms, 7_500);
        assert_eq!(
            clock.remaining(Color::Black),
            10_000,
            "快照不得修改剩余时间"
        );
    }

    #[test]
    fn pause_freezes_time() {
        let start = Instant::now();
        let mut clock = GameClock::new(TimeControl::new(5_000, 0), Color::Red, start);
        clock.pause(start + Duration::from_millis(1_000));
        assert_eq!(clock.remaining(Color::Red), 4_000);
        assert_eq!(
            clock.snapshot(start + Duration::from_millis(9_000)).red_ms,
            4_000
        );
        assert_eq!(
            clock.apply_elapsed(start + Duration::from_millis(9_500)),
            None
        );
        assert_eq!(clock.remaining(Color::Red), 4_000);
    }

    #[test]
    fn restore_keeps_remaining_time_and_continues_from_active_side() {
        let start = Instant::now();
        let clock = GameClock::restore(
            TimeControl::new(60_000, 2_000),
            12_000,
            34_000,
            Color::Black,
            start,
        );

        let snapshot = clock.snapshot(start);
        assert_eq!(snapshot.red_ms, 12_000);
        assert_eq!(snapshot.black_ms, 34_000);
        assert_eq!(snapshot.initial_ms, 60_000);
        assert_eq!(snapshot.increment_ms, 2_000);
        assert_eq!(snapshot.active, Some(Color::Black));
        assert_eq!(
            clock
                .snapshot(start + Duration::from_millis(1_000))
                .black_ms,
            33_000,
            "恢复后应由当前走子方继续计时"
        );
        assert_eq!(clock.remaining(Color::Red), 12_000);
    }

    #[test]
    fn restart_resets_both_sides() {
        let start = Instant::now();
        let mut clock = GameClock::new(TimeControl::new(8_000, 1_000), Color::Red, start);
        let _ = clock.on_move(Color::Red, start + Duration::from_millis(500));
        clock.restart(Color::Red, start + Duration::from_millis(600));
        assert_eq!(clock.remaining(Color::Red), 8_000);
        assert_eq!(clock.remaining(Color::Black), 8_000);
    }

    #[test]
    fn ai_budget_is_bounded_and_never_uses_all_time() {
        assert_eq!(
            ai_budget_ms(100_000, 1_000, 2_000),
            2_000,
            "不得超过档位上限"
        );
        assert_eq!(ai_budget_ms(600_000, 5_000, 10_000), 10_000);
        assert!(ai_budget_ms(1_000, 0, 5_000) <= 950, "必须留出安全边际");
        assert!(ai_budget_ms(0, 0, 5_000) >= 50);
    }

    #[test]
    fn time_control_rejects_zero_initial_time() {
        assert_eq!(TimeControl::new(0, 0).initial_ms, 1);
    }

    #[test]
    fn clock_text_is_readable() {
        assert_eq!(format_clock(65_400), "1:05");
        assert_eq!(format_clock(9_900), "9.9");
    }
}
