use crate::core::config::{FocusProfile, TimerMode};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{SafeEyesTray, TrayHandle};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{SafeEyesTray, TrayHandle};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    ToggleEnabled,
    DisableForMinutes(u64),
    DisableIndefinitely,
    SetTimerMode(TimerMode),
    SwitchProfile(String),
    OpenProfilesFolder,
    TakeShortBreakNow,
    TakeLongBreakNow,
    OpenPreferences,
    ReloadConfig,
    OpenConfig,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraySnapshot {
    pub enabled: bool,
    pub in_break: bool,
    pub status_line: String,
    pub short_break_seconds: u64,
    pub long_break_seconds: u64,
    pub timer_mode: TimerMode,
    pub idle_reset_seconds: u64,
    pub profiles: Vec<FocusProfile>,
    pub active_profile_id: String,
}

pub(crate) fn format_idle_label(idle_reset_seconds: u64) -> String {
    if idle_reset_seconds == 0 {
        "Smart Pause (pause on idle)".to_string()
    } else if idle_reset_seconds >= 60 && idle_reset_seconds.is_multiple_of(60) {
        format!("Smart Pause (reset after {}m idle)", idle_reset_seconds / 60)
    } else {
        format!("Smart Pause (reset after {idle_reset_seconds}s idle)")
    }
}

#[cfg(test)]
mod tests {
    use super::format_idle_label;

    #[test]
    fn formats_smart_pause_labels() {
        assert_eq!(format_idle_label(0), "Smart Pause (pause on idle)");
        assert_eq!(format_idle_label(300), "Smart Pause (reset after 5m idle)");
        assert_eq!(format_idle_label(90), "Smart Pause (reset after 90s idle)");
    }
}
