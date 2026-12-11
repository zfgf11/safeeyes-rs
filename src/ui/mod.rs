use crate::core::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayAction {
    SkipBreak,
    SnoozeBreak,
    LockScreen,
}

#[derive(Debug, Clone)]
pub enum SettingsAction {
    Save { profile_id: String, config: Config },
    SwitchProfile(String),
    CreateProfile { name: String, config: Config },
    DeleteProfile(String),
}

#[cfg(target_os = "linux")]
pub mod overlay;
#[cfg(target_os = "linux")]
pub mod settings;

#[cfg(target_os = "macos")]
#[path = "macos_overlay.rs"]
pub mod overlay;
#[cfg(target_os = "macos")]
#[path = "macos_settings.rs"]
pub mod settings;
