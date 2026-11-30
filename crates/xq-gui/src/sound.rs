//! 对局音效：用正弦波即时合成短音，无外部音频资源。
//!
//! 音频设备在独立线程中初始化与播放，避免无声卡或驱动缓慢时阻塞界面启动。
//! 设备不可用时静默降级：所有方法都不会 panic，也不会阻塞界面。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use rodio::source::SineWave;
use rodio::{OutputStream, OutputStreamHandle, Sink, Source};

/// 音频设备状态：未知（线程尚未打开设备）、可用、不可用。
const DEVICE_UNKNOWN: u8 = 0;
const DEVICE_AVAILABLE: u8 = 1;
const DEVICE_UNAVAILABLE: u8 = 2;

/// 音效种类；落子优先级由调用方决定：终局 > 将军 > 吃子 > 普通落子。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cue {
    /// 普通落子。
    Move,
    /// 吃子。
    Capture,
    /// 将军。
    Check,
    /// 终局。
    End,
    /// 低时提醒。
    LowTime,
}

impl Cue {
    /// 频率（赫兹）、时长（毫秒）与音量。
    const fn params(self) -> (f32, u64, f32) {
        match self {
            Self::Move => (440.0, 50, 0.18),
            Self::Capture => (220.0, 90, 0.22),
            Self::Check => (660.0, 120, 0.20),
            Self::End => (330.0, 180, 0.24),
            Self::LowTime => (880.0, 70, 0.16),
        }
    }
}

/// 音效播放器；音频流与设备始终留在播放线程内。
pub(crate) struct Sound {
    enabled: Arc<AtomicBool>,
    /// 音量百分比（0–100）。
    volume: Arc<AtomicU8>,
    tx: Option<SyncSender<Cue>>,
    /// 音频设备状态；用于「试听」时给出准确提示。
    device: Arc<AtomicU8>,
}

impl Sound {
    /// 不打开设备的静音实例，供测试与尚未启动的环境使用。
    pub(crate) fn silent() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(true)),
            volume: Arc::new(AtomicU8::new(100)),
            tx: None,
            device: Arc::new(AtomicU8::new(DEVICE_UNAVAILABLE)),
        }
    }

    /// 启动后台音频线程；设备打开失败或线程创建失败时静默降级。
    ///
    /// 该调用立即返回，不会因声卡初始化而拖慢窗口出现。
    pub(crate) fn try_new() -> Self {
        let enabled = Arc::new(AtomicBool::new(true));
        let volume = Arc::new(AtomicU8::new(100));
        let device = Arc::new(AtomicU8::new(DEVICE_UNKNOWN));
        let flag = Arc::clone(&enabled);
        let gain = Arc::clone(&volume);
        let status = Arc::clone(&device);
        // 容量很小：宁可丢弃过密的声音，也不要让音效延迟堆积。
        let (tx, rx) = sync_channel::<Cue>(8);
        let spawned = std::thread::Builder::new()
            .name("xq-audio".to_string())
            .spawn(move || audio_loop(&rx, &flag, &gain, &status));
        Self {
            enabled,
            volume,
            tx: spawned.ok().map(|_| tx),
            device,
        }
    }

    /// 音效是否开启。
    pub(crate) fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// 当前音量百分比。
    pub(crate) fn volume(&self) -> u8 {
        self.volume.load(Ordering::Relaxed)
    }

    /// 音频设备是否可用；`None` 表示音频线程尚未完成初始化。
    pub(crate) fn available(&self) -> Option<bool> {
        if self.tx.is_none() {
            return Some(false);
        }
        match self.device.load(Ordering::Relaxed) {
            DEVICE_AVAILABLE => Some(true),
            DEVICE_UNAVAILABLE => Some(false),
            _ => None,
        }
    }

    /// 设置开关；关闭后已排队的声音自然结束，不再触发新声音。
    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// 设置音量百分比，超出 0–100 的值会被钳制。
    pub(crate) fn set_volume(&mut self, volume: u8) {
        self.volume.store(volume.min(100), Ordering::Relaxed);
    }

    /// 播放一个短音；无设备、未开启或队列已满时直接返回。
    pub(crate) fn play(&self, cue: Cue) {
        if !self.enabled() {
            return;
        }
        if let Some(tx) = &self.tx {
            // 设备不可用或声音过密都会失败，静默丢弃即可。
            let _ = tx.try_send(cue);
        }
    }
}

/// 音频线程主体：先打开设备，再循环播放收到的提示音。
fn audio_loop(
    rx: &std::sync::mpsc::Receiver<Cue>,
    enabled: &AtomicBool,
    volume: &AtomicU8,
    device: &AtomicU8,
) {
    let Ok((_stream, handle)) = OutputStream::try_default() else {
        device.store(DEVICE_UNAVAILABLE, Ordering::Relaxed);
        return;
    };
    device.store(DEVICE_AVAILABLE, Ordering::Relaxed);
    while let Ok(cue) = rx.recv() {
        if !enabled.load(Ordering::Relaxed) {
            continue;
        }
        let gain = f32::from(volume.load(Ordering::Relaxed)) / 100.0;
        play_now(&handle, cue, gain);
    }
}

/// 在音频线程内合成并播放一个短音。
fn play_now(handle: &OutputStreamHandle, cue: Cue, gain: f32) {
    let Ok(sink) = Sink::try_new(handle) else {
        return;
    };
    let (frequency, millis, volume) = cue.params();
    let source = SineWave::new(frequency)
        .take_duration(Duration::from_millis(millis))
        .amplify(volume * gain)
        .fade_in(Duration::from_millis(5));
    sink.append(source);
    // 分离后由混音器继续播完，Sink 析构不会截断声音。
    sink.detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_sound_reports_unavailable_without_panicking() {
        let sound = Sound::silent();
        assert_eq!(sound.available(), Some(false));
        sound.play(Cue::Move);
        assert!(sound.enabled());
    }

    #[test]
    fn disabling_sound_is_idempotent_and_silent() {
        let mut sound = Sound::silent();
        sound.set_enabled(false);
        assert!(!sound.enabled());
        sound.play(Cue::End);
        sound.set_enabled(false);
    }

    #[test]
    fn volume_defaults_to_full_and_is_clamped() {
        let mut sound = Sound::silent();
        assert_eq!(sound.volume(), 100);
        sound.set_volume(40);
        assert_eq!(sound.volume(), 40);
        sound.set_volume(255);
        assert_eq!(sound.volume(), 100, "超出上限应钳制到 100");
        sound.set_volume(0);
        assert_eq!(sound.volume(), 0, "允许完全静音");
    }

    #[test]
    fn real_audio_thread_reports_device_status() {
        let sound = Sound::try_new();
        // WASAPI 初始化在并行测试负载下可能明显变慢；给足时间，避免误报。
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while sound.available().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            sound.available().is_some(),
            "音频线程应在启动后报告设备可用或不可用，而不是一直停留在未知"
        );
    }
}
