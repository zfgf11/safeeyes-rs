use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Sender;
use tracing::{error, info, warn};

use crate::core::config::{Config, DEFAULT_PROFILE_ID, FocusProfile, TimerMode};
use crate::core::scheduler::{BreakKind, BreakPlan};
use crate::core::state::{CoreEffect, CoreState, PauseReason};
use crate::system::apps::{AppInhibitEvent, AppMonitorHandle, spawn_app_monitor};
use crate::system::audio;
use crate::system::idle::{IdleEvent, IdleWatcherHandle, spawn_idle_monitor};
use crate::system::lock::lock_screen_async;
use crate::system::notify::send_pre_break_notification;
use crate::system::session::{SessionEvent, spawn_session_monitors};
use crate::tray::{SafeEyesTray, TrayCommand, TrayHandle, TraySnapshot};
use crate::ui::overlay::BreakOverlayManager;
use crate::ui::settings::SettingsWindowManager;
use crate::ui::{OverlayAction, SettingsAction};

#[cfg(target_os = "linux")]
pub use platform_linux::run;
#[cfg(target_os = "macos")]
pub use platform_macos::run;

#[cfg(target_os = "linux")]
use platform_linux::{
    PlatformTimer, open_path_in_desktop, quit_app, spawn_app_with_gen, spawn_idle_with_gen,
};
#[cfg(target_os = "macos")]
use platform_macos::{
    PlatformTimer, open_path_in_desktop, quit_app, spawn_app_with_gen, spawn_idle_with_gen,
};

struct AppRuntime {
    #[cfg(target_os = "linux")]
    app: gtk4::Application,
    #[cfg(target_os = "linux")]
    _hold: gtk4::gio::ApplicationHoldGuard,
    config_path: Option<PathBuf>,
    profiles: Vec<FocusProfile>,
    active_profile_id: String,
    core: CoreState,
    overlay: BreakOverlayManager,
    overlay_tx: Sender<OverlayAction>,
    settings: SettingsWindowManager,
    settings_tx: Sender<SettingsAction>,
    tray_handle: Option<TrayHandle>,
    idle_watcher: Option<IdleWatcherHandle>,
    idle_tx: Sender<(u64, IdleEvent)>,
    idle_generation: u64,
    app_monitor: Option<AppMonitorHandle>,
    app_tx: Sender<(u64, AppInhibitEvent)>,
    app_generation: u64,
    wait_timer: Option<PlatformTimer>,
    break_ticker: Option<PlatformTimer>,
    reenable_timer: Option<PlatformTimer>,
}

impl AppRuntime {
    fn snapshot(&self) -> TraySnapshot {
        let cfg = self.core.config();
        TraySnapshot {
            enabled: self.core.is_enabled(),
            in_break: self.core.is_in_break(),
            status_line: self.core.tray_status_line(),
            short_break_seconds: cfg.short_break_duration_seconds,
            long_break_seconds: cfg.long_break_duration_seconds,
            timer_mode: cfg.timer_mode,
            idle_reset_seconds: cfg.idle_reset_seconds,
            profiles: self.profiles.clone(),
            active_profile_id: self.active_profile_id.clone(),
        }
    }

    fn cancel_wait_and_break_timers(&mut self) {
        if let Some(timer) = self.wait_timer.take() {
            timer.cancel();
        }
        if let Some(timer) = self.break_ticker.take() {
            timer.cancel();
        }
    }

    fn cancel_all_timers(&mut self) {
        self.cancel_wait_and_break_timers();
        if let Some(timer) = self.reenable_timer.take() {
            timer.cancel();
        }
    }
}

fn load_initial_config() -> (Config, Option<PathBuf>, Vec<FocusProfile>, String) {
    match Config::load_active_profile() {
        Ok((profile, cfg, profiles)) => (cfg, Some(profile.path), profiles, profile.id),
        Err(err) => {
            warn!("failed to load active focus profile, using defaults: {err}");
            let (cfg, path) = Config::load_or_create_default()
                .map(|(c, p)| (c, Some(p)))
                .unwrap_or_else(|_| (Config::default(), None));
            (cfg, path, Vec::new(), DEFAULT_PROFILE_ID.to_string())
        }
    }
}

fn handle_tray_command(rt: &Rc<RefCell<AppRuntime>>, cmd: TrayCommand) {
    let now = Instant::now();
    match cmd {
        TrayCommand::ToggleEnabled => {
            let effects = {
                let mut r = rt.borrow_mut();
                if r.core.is_enabled() {
                    r.core.disable(None)
                } else {
                    if let Some(timer) = r.reenable_timer.take() {
                        timer.cancel();
                    }
                    r.core.enable(now)
                }
            };
            apply_effects(rt, effects);
        }
        TrayCommand::DisableForMinutes(mins) => {
            let effects = {
                let mut r = rt.borrow_mut();
                if let Some(timer) = r.reenable_timer.take() {
                    timer.cancel();
                }
                r.core.disable(Some(Duration::from_secs(mins * 60)))
            };
            apply_effects(rt, effects);
        }
        TrayCommand::DisableIndefinitely => {
            let effects = {
                let mut r = rt.borrow_mut();
                if let Some(timer) = r.reenable_timer.take() {
                    timer.cancel();
                }
                r.core.disable(None)
            };
            apply_effects(rt, effects);
        }
        TrayCommand::SetTimerMode(mode) => {
            let (effects, config_path) = {
                let mut r = rt.borrow_mut();
                let prev_mode = r.core.config().timer_mode;
                let effects = r.core.set_timer_mode(mode, now);
                if prev_mode != mode {
                    if let Some(watcher) = r.idle_watcher.take() {
                        watcher.stop();
                    }
                    r.idle_generation = r.idle_generation.saturating_add(1);
                    if mode == TimerMode::SmartPause {
                        let idle_secs = r.core.config().idle_pause_seconds;
                        let generation = r.idle_generation;
                        let tx = r.idle_tx.clone();
                        r.idle_watcher = spawn_idle_with_gen(idle_secs, generation, &tx);
                    }
                    info!("switched timer mode to {mode:?}");
                }
                (effects, r.config_path.clone())
            };
            if let Some(path) = config_path
                && let Err(err) = Config::persist_timer_mode(&path, mode)
            {
                warn!("failed to persist timer_mode to {}: {err}", path.display());
            }
            apply_effects(rt, effects);
        }
        TrayCommand::SwitchProfile(profile_id) => {
            switch_profile(rt, &profile_id, now);
        }
        TrayCommand::OpenProfilesFolder => {
            let _ = Config::list_profiles();
            if let Ok(dir) = Config::profiles_dir() {
                open_path_in_desktop(&dir);
            }
        }
        TrayCommand::TakeShortBreakNow => {
            let effects = rt.borrow_mut().core.take_break_now(BreakKind::Short);
            apply_effects(rt, effects);
        }
        TrayCommand::TakeLongBreakNow => {
            let effects = rt.borrow_mut().core.take_break_now(BreakKind::Long);
            apply_effects(rt, effects);
        }
        TrayCommand::OpenPreferences => {
            let r = rt.borrow();
            open_settings_window(&r);
        }
        TrayCommand::ReloadConfig => {
            reload_config(rt, now);
        }
        TrayCommand::OpenConfig => {
            let path_opt = rt.borrow().config_path.clone();
            if let Some(path) = path_opt {
                if !path.exists() {
                    let _ = Config::load_or_create_default();
                }
                open_path_in_desktop(&path);
            }
        }
        TrayCommand::Quit => {
            info!("quitting safeeyes-rs");
            {
                let mut r = rt.borrow_mut();
                r.cancel_all_timers();
                r.overlay.close();
                if let Some(watcher) = r.idle_watcher.take() {
                    watcher.stop();
                }
                if let Some(monitor) = r.app_monitor.take() {
                    monitor.stop();
                }
                if let Some(tray) = r.tray_handle.take() {
                    tray.shutdown();
                }
            }
            quit_app(rt);
        }
    }
}

fn open_settings_window(r: &AppRuntime) {
    #[cfg(target_os = "linux")]
    r.settings.open(
        &r.app,
        &r.profiles,
        &r.active_profile_id,
        r.core.config(),
        &r.settings_tx,
    );

    #[cfg(target_os = "macos")]
    r.settings.open(
        &r.profiles,
        &r.active_profile_id,
        r.core.config(),
        &r.settings_tx,
    );
}

fn show_overlay_windows(
    r: &mut AppRuntime,
    plan: &BreakPlan,
    remaining_seconds: u64,
    skips_used: u32,
    max_skips: u32,
    snooze_minutes: u64,
) {
    let action_tx = r.overlay_tx.clone();

    #[cfg(target_os = "linux")]
    {
        let app = r.app.clone();
        r.overlay.show(
            &app,
            plan,
            remaining_seconds,
            skips_used,
            max_skips,
            snooze_minutes,
            &action_tx,
        );
    }

    #[cfg(target_os = "macos")]
    {
        r.overlay.show(
            plan,
            remaining_seconds,
            skips_used,
            max_skips,
            snooze_minutes,
            &action_tx,
        );
    }
}

fn reload_config(rt: &Rc<RefCell<AppRuntime>>, now: Instant) {
    let (profile, new_cfg, profiles) = match Config::load_active_profile() {
        Ok(res) => res,
        Err(err) => {
            error!("failed to reload config: {err}");
            return;
        }
    };

    info!(
        "reloaded focus mode '{}' from {}",
        profile.name,
        profile.path.display()
    );
    {
        let mut r = rt.borrow_mut();
        r.profiles = profiles;
        r.active_profile_id = profile.id.clone();
    }
    apply_new_config(rt, new_cfg, Some(profile.path), now);
    let r = rt.borrow();
    r.settings
        .sync_profile(&r.profiles, &r.active_profile_id, r.core.config());
}

fn switch_profile(rt: &Rc<RefCell<AppRuntime>>, profile_id: &str, now: Instant) {
    let profiles = match Config::list_profiles() {
        Ok(list) => list,
        Err(err) => {
            error!("failed to list focus modes: {err}");
            return;
        }
    };
    let Some(target) = profiles.iter().find(|p| p.id == profile_id).cloned() else {
        warn!("focus mode '{profile_id}' not found");
        return;
    };
    let new_cfg = match Config::load_from_path(&target.path) {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(
                "failed to load focus mode '{}' from {}: {err}",
                target.name,
                target.path.display()
            );
            rt.borrow().settings.show_profile_error(&err.to_string());
            return;
        }
    };
    if let Err(err) = Config::save_active_profile_id(&target.id) {
        warn!("failed to persist active focus mode '{}': {err}", target.id);
    }

    info!("switched focus mode to '{}'", target.name);
    {
        let mut r = rt.borrow_mut();
        r.profiles = profiles;
        r.active_profile_id = target.id.clone();
    }
    apply_new_config(rt, new_cfg, Some(target.path), now);
    let r = rt.borrow();
    r.settings
        .sync_profile(&r.profiles, &r.active_profile_id, r.core.config());
}

fn handle_settings_action(rt: &Rc<RefCell<AppRuntime>>, action: SettingsAction) {
    let now = Instant::now();
    match action {
        SettingsAction::Save { profile_id, config } => {
            let target_path = {
                let r = rt.borrow();
                r.profiles
                    .iter()
                    .find(|p| p.id == profile_id)
                    .map(|p| p.path.clone())
                    .or_else(|| r.config_path.clone())
                    .or_else(|| Config::config_path().ok())
            };

            if let Some(ref path) = target_path {
                if let Err(err) = config.save_to_path(path) {
                    error!("failed to save preferences to {}: {err}", path.display());
                } else {
                    info!("saved preferences to {}", path.display());
                }
            }

            if rt.borrow().active_profile_id == profile_id {
                apply_new_config(rt, config, target_path, now);
            } else {
                switch_profile(rt, &profile_id, now);
            }
        }
        SettingsAction::SwitchProfile(profile_id) => {
            switch_profile(rt, &profile_id, now);
        }
        SettingsAction::CreateProfile { name, config } => {
            match Config::create_profile(&name, &config) {
                Ok(created) => {
                    let profiles = Config::list_profiles().unwrap_or_default();
                    info!(
                        "created focus mode '{}' at {}",
                        created.name,
                        created.path.display()
                    );
                    {
                        let mut r = rt.borrow_mut();
                        r.profiles = profiles;
                        r.active_profile_id = created.id.clone();
                    }
                    apply_new_config(rt, config, Some(created.path), now);
                    let r = rt.borrow();
                    r.settings.sync_profile(
                        &r.profiles,
                        &r.active_profile_id,
                        r.core.config(),
                    );
                }
                Err(err) => {
                    warn!("failed to create focus mode '{name}': {err}");
                    rt.borrow().settings.show_profile_error(&err.to_string());
                }
            }
        }
        SettingsAction::DeleteProfile(profile_id) => match Config::delete_profile(&profile_id) {
            Ok(()) => {
                info!("deleted focus mode '{profile_id}'");
                reload_config(rt, now);
            }
            Err(err) => {
                warn!("failed to delete focus mode '{profile_id}': {err}");
                rt.borrow().settings.show_profile_error(&err.to_string());
            }
        },
    }
}

fn apply_new_config(
    rt: &Rc<RefCell<AppRuntime>>,
    new_cfg: Config,
    new_path: Option<PathBuf>,
    now: Instant,
) {
    let effects = {
        let mut r = rt.borrow_mut();
        let old_idle_secs = r.core.config().idle_pause_seconds;
        let old_mode = r.core.config().timer_mode;
        let old_fullscreen = r.core.config().pause_on_fullscreen;
        let old_excluded = r.core.config().excluded_apps.clone();
        let new_idle_secs = new_cfg.idle_pause_seconds;
        let new_mode = new_cfg.timer_mode;
        let new_fullscreen = new_cfg.pause_on_fullscreen;
        let new_excluded = new_cfg.excluded_apps.clone();
        if let Some(path) = new_path {
            r.config_path = Some(path);
        }

        if old_idle_secs != new_idle_secs || old_mode != new_mode {
            if let Some(watcher) = r.idle_watcher.take() {
                watcher.stop();
            }
            r.idle_generation = r.idle_generation.saturating_add(1);
            if new_mode == TimerMode::SmartPause {
                let generation = r.idle_generation;
                let tx = r.idle_tx.clone();
                r.idle_watcher = spawn_idle_with_gen(new_idle_secs, generation, &tx);
            }
        }

        let mut extra_effects = Vec::new();
        if old_fullscreen != new_fullscreen || old_excluded != new_excluded {
            if let Some(monitor) = r.app_monitor.take() {
                monitor.stop();
            }
            r.app_generation = r.app_generation.saturating_add(1);
            let generation = r.app_generation;
            let tx = r.app_tx.clone();
            r.app_monitor = spawn_app_with_gen(new_fullscreen, new_excluded, generation, &tx);
            if r.app_monitor.is_none() {
                extra_effects = r.core.on_app_uninhibited(now);
            }
        }

        let mut effects = r.core.update_config(new_cfg, now);
        effects.extend(extra_effects);
        effects
    };

    apply_effects(rt, effects);
}

fn handle_session_event(rt: &Rc<RefCell<AppRuntime>>, ev: SessionEvent) {
    info!("session event: {ev:?}");
    let now = Instant::now();
    let effects = {
        let mut r = rt.borrow_mut();
        match ev {
            SessionEvent::ScreenLocked => r.core.on_screen_locked(now, PauseReason::ScreenLocked),
            SessionEvent::Sleeping => r.core.on_screen_locked(now, PauseReason::Suspended),
            SessionEvent::ScreenUnlocked | SessionEvent::WokeUp => r.core.on_screen_unlocked(now),
        }
    };
    apply_effects(rt, effects);
}

fn handle_idle_event(rt: &Rc<RefCell<AppRuntime>>, generation: u64, ev: IdleEvent) {
    let now = Instant::now();
    let effects = {
        let mut r = rt.borrow_mut();
        if generation != r.idle_generation {
            return;
        }
        info!("idle event: {ev:?}");
        match ev {
            IdleEvent::Idled => r.core.on_user_idled(now),
            IdleEvent::Resumed => r.core.on_user_resumed(now),
        }
    };
    apply_effects(rt, effects);
}

fn handle_app_inhibit_event(rt: &Rc<RefCell<AppRuntime>>, generation: u64, ev: AppInhibitEvent) {
    let now = Instant::now();
    let effects = {
        let mut r = rt.borrow_mut();
        if generation != r.app_generation {
            return;
        }
        info!("app inhibit event: {ev:?}");
        match ev {
            AppInhibitEvent::Inhibited => r.core.on_app_inhibited(now),
            AppInhibitEvent::Uninhibited => r.core.on_app_uninhibited(now),
        }
    };
    apply_effects(rt, effects);
}

fn handle_overlay_action(rt: &Rc<RefCell<AppRuntime>>, action: OverlayAction) {
    let now = Instant::now();
    match action {
        OverlayAction::SkipBreak => {
            let effects = rt.borrow_mut().core.skip_break(now);
            apply_effects(rt, effects);
        }
        OverlayAction::SnoozeBreak => {
            let effects = rt.borrow_mut().core.snooze_break(now);
            apply_effects(rt, effects);
        }
        OverlayAction::LockScreen => {
            lock_screen_async();
        }
    }
}

fn apply_effects(rt: &Rc<RefCell<AppRuntime>>, effects: Vec<CoreEffect>) {
    for effect in effects {
        match effect {
            CoreEffect::CancelTimers => {
                rt.borrow_mut().cancel_wait_and_break_timers();
            }
            CoreEffect::ScheduleNextWakeup { delay_seconds } => {
                let mut r = rt.borrow_mut();
                if let Some(timer) = r.wait_timer.take() {
                    timer.cancel();
                }
                let delay = u32::try_from(delay_seconds.max(1)).unwrap_or(u32::MAX);
                info!("scheduling next wakeup in {delay}s ({})", r.core.tray_status_line());
                let rt_weak = Rc::downgrade(rt);
                r.wait_timer = Some(PlatformTimer::schedule_once(delay, move || {
                    if let Some(rt_strong) = rt_weak.upgrade() {
                        let effects = {
                            let mut inner = rt_strong.borrow_mut();
                            inner.wait_timer = None;
                            inner.core.on_wait_timer(Instant::now())
                        };
                        apply_effects(&rt_strong, effects);
                    }
                }));
            }
            CoreEffect::ScheduleReenable { delay_seconds } => {
                let mut r = rt.borrow_mut();
                if let Some(timer) = r.reenable_timer.take() {
                    timer.cancel();
                }
                let delay = u32::try_from(delay_seconds.max(1)).unwrap_or(u32::MAX);
                let rt_weak = Rc::downgrade(rt);
                r.reenable_timer = Some(PlatformTimer::schedule_once(delay, move || {
                    if let Some(rt_strong) = rt_weak.upgrade() {
                        let effects = {
                            let mut inner = rt_strong.borrow_mut();
                            inner.reenable_timer = None;
                            inner.core.enable(Instant::now())
                        };
                        apply_effects(&rt_strong, effects);
                    }
                }));
            }
            CoreEffect::ShowPreBreakNotification {
                kind,
                warning_seconds,
            } => {
                send_pre_break_notification(kind, warning_seconds);
            }
            CoreEffect::OpenBreakOverlay {
                plan,
                remaining_seconds,
                skips_used,
                max_skips,
            } => {
                let mut r = rt.borrow_mut();
                let snooze_minutes = r.core.config().snooze_duration_minutes;
                show_overlay_windows(
                    &mut r,
                    &plan,
                    remaining_seconds,
                    skips_used,
                    max_skips,
                    snooze_minutes,
                );

                if let Some(timer) = r.break_ticker.take() {
                    timer.cancel();
                }
                let rt_weak = Rc::downgrade(rt);
                r.break_ticker = Some(PlatformTimer::schedule_repeating_1s(move || {
                    let Some(rt_strong) = rt_weak.upgrade() else {
                        return false;
                    };
                    let effects = rt_strong.borrow_mut().core.on_break_tick(Instant::now());
                    let still_in_break = rt_strong.borrow().core.is_in_break();
                    if !still_in_break {
                        rt_strong.borrow_mut().break_ticker = None;
                    }
                    apply_effects(&rt_strong, effects);
                    still_in_break
                }));
            }
            CoreEffect::UpdateBreakCountdown { remaining_seconds } => {
                rt.borrow().overlay.update_countdown(remaining_seconds);
            }
            CoreEffect::CloseBreakOverlay => {
                rt.borrow_mut().overlay.close();
            }
            CoreEffect::PlayBreakStartChime => {
                let r = rt.borrow();
                let cfg = r.core.config();
                audio::play_break_start(cfg.enable_sound, cfg.start_sound_path.as_deref());
            }
            CoreEffect::PlayBreakEndChime => {
                let r = rt.borrow();
                let cfg = r.core.config();
                audio::play_break_end(cfg.enable_sound, cfg.end_sound_path.as_deref());
            }
            CoreEffect::RefreshTray => {
                let (tray_opt, snapshot) = {
                    let r = rt.borrow();
                    (r.tray_handle.clone(), r.snapshot())
                };
                if let Some(tray) = tray_opt {
                    tray.update_snapshot(snapshot);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform_linux {
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::process::ExitCode;
    use std::rc::Rc;
    use std::time::Instant;

    use async_channel::Sender;
    use gtk4::Application;
    use gtk4::gio;
    use gtk4::glib;
    use gtk4::prelude::*;
    use tracing::{info, warn};

    use super::*;

    const APP_ID: &str = "io.github.zfgf11.safeeyes_rs";

    pub struct PlatformTimer(glib::SourceId);

    impl PlatformTimer {
        pub fn schedule_once(delay_seconds: u32, f: impl FnOnce() + 'static) -> Self {
            Self(glib::timeout_add_seconds_local_once(delay_seconds, f))
        }

        pub fn schedule_repeating_1s(mut f: impl FnMut() -> bool + 'static) -> Self {
            Self(glib::timeout_add_seconds_local(1, move || {
                if f() {
                    glib::ControlFlow::Continue
                } else {
                    glib::ControlFlow::Break
                }
            }))
        }

        pub fn cancel(self) {
            self.0.remove();
        }
    }

    pub fn run() -> ExitCode {
        let app = Application::builder().application_id(APP_ID).build();

        let initialized = Rc::new(Cell::new(false));
        let initialized_flag = Rc::clone(&initialized);

        app.connect_activate(move |gtk_app| {
            if initialized_flag.replace(true) {
                info!("application already running in system tray");
                return;
            }
            start_application(gtk_app);
        });

        let code = app.run();
        if code == glib::ExitCode::SUCCESS {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    fn start_application(app: &Application) {
        let hold = app.hold();
        let (config, config_path, profiles, active_profile_id) = load_initial_config();

        let (tray_tx, tray_rx) = async_channel::unbounded::<TrayCommand>();
        let (session_tx, session_rx) = async_channel::unbounded::<SessionEvent>();
        let (idle_tx, idle_rx) = async_channel::unbounded::<(u64, IdleEvent)>();
        let (app_inhibit_tx, app_inhibit_rx) = async_channel::unbounded::<(u64, AppInhibitEvent)>();
        let (overlay_tx, overlay_rx) = async_channel::unbounded::<OverlayAction>();
        let (settings_tx, settings_rx) = async_channel::unbounded::<SettingsAction>();

        let (core, initial_effects) = CoreState::new(config.clone(), Instant::now());
        let initial_snapshot = TraySnapshot {
            enabled: core.is_enabled(),
            in_break: core.is_in_break(),
            status_line: core.tray_status_line(),
            short_break_seconds: config.short_break_duration_seconds,
            long_break_seconds: config.long_break_duration_seconds,
            timer_mode: config.timer_mode,
            idle_reset_seconds: config.idle_reset_seconds,
            profiles: profiles.clone(),
            active_profile_id: active_profile_id.clone(),
        };

        let tray_handle = SafeEyesTray::spawn(tray_tx, initial_snapshot);
        spawn_session_monitors(session_tx);
        let idle_watcher = if config.timer_mode == TimerMode::SmartPause {
            spawn_idle_with_gen(config.idle_pause_seconds, 1, &idle_tx)
        } else {
            None
        };
        let app_monitor = spawn_app_with_gen(
            config.pause_on_fullscreen,
            config.excluded_apps.clone(),
            1,
            &app_inhibit_tx,
        );

        let runtime = Rc::new(RefCell::new(AppRuntime {
            app: app.clone(),
            _hold: hold,
            config_path,
            profiles,
            active_profile_id,
            core,
            overlay: BreakOverlayManager::new(),
            overlay_tx,
            settings: SettingsWindowManager::new(),
            settings_tx,
            tray_handle,
            idle_watcher,
            idle_tx,
            idle_generation: 1,
            app_monitor,
            app_tx: app_inhibit_tx,
            app_generation: 1,
            wait_timer: None,
            break_ticker: None,
            reenable_timer: None,
        }));

        apply_effects(&runtime, initial_effects);

        let main_ctx = glib::MainContext::default();

        {
            let rt = Rc::clone(&runtime);
            main_ctx.spawn_local(async move {
                while let Ok(cmd) = tray_rx.recv().await {
                    handle_tray_command(&rt, cmd);
                }
            });
        }
        {
            let rt = Rc::clone(&runtime);
            main_ctx.spawn_local(async move {
                while let Ok(ev) = session_rx.recv().await {
                    handle_session_event(&rt, ev);
                }
            });
        }
        {
            let rt = Rc::clone(&runtime);
            main_ctx.spawn_local(async move {
                while let Ok((generation, ev)) = idle_rx.recv().await {
                    handle_idle_event(&rt, generation, ev);
                }
            });
        }
        {
            let rt = Rc::clone(&runtime);
            main_ctx.spawn_local(async move {
                while let Ok((generation, ev)) = app_inhibit_rx.recv().await {
                    handle_app_inhibit_event(&rt, generation, ev);
                }
            });
        }
        {
            let rt = Rc::clone(&runtime);
            main_ctx.spawn_local(async move {
                while let Ok(action) = overlay_rx.recv().await {
                    handle_overlay_action(&rt, action);
                }
            });
        }
        {
            let rt = Rc::clone(&runtime);
            main_ctx.spawn_local(async move {
                while let Ok(action) = settings_rx.recv().await {
                    handle_settings_action(&rt, action);
                }
            });
        }

        info!("safeeyes-rs started and running in system tray");
    }

    pub fn spawn_idle_with_gen(
        idle_pause_seconds: u64,
        generation: u64,
        outer_tx: &Sender<(u64, IdleEvent)>,
    ) -> Option<IdleWatcherHandle> {
        if idle_pause_seconds == 0 {
            return None;
        }
        let (raw_tx, raw_rx) = async_channel::unbounded::<IdleEvent>();
        let handle = spawn_idle_monitor(idle_pause_seconds, raw_tx)?;

        let forwarded_tx = outer_tx.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Ok(ev) = raw_rx.recv().await {
                if forwarded_tx.send((generation, ev)).await.is_err() {
                    break;
                }
            }
        });
        Some(handle)
    }

    pub fn spawn_app_with_gen(
        pause_on_fullscreen: bool,
        excluded_apps: Vec<String>,
        generation: u64,
        outer_tx: &Sender<(u64, AppInhibitEvent)>,
    ) -> Option<AppMonitorHandle> {
        let (raw_tx, raw_rx) = async_channel::unbounded::<AppInhibitEvent>();
        let handle = spawn_app_monitor(pause_on_fullscreen, excluded_apps, raw_tx)?;

        let forwarded_tx = outer_tx.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Ok(ev) = raw_rx.recv().await {
                if forwarded_tx.send((generation, ev)).await.is_err() {
                    break;
                }
            }
        });
        Some(handle)
    }

    pub fn open_path_in_desktop(path: &Path) {
        let uri = format!("file://{}", path.display());
        if let Err(err) = gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE) {
            warn!("failed to open {}: {err}", path.display());
        }
    }

    pub fn quit_app(rt: &Rc<RefCell<AppRuntime>>) {
        let app = rt.borrow().app.clone();
        app.quit();
    }
}

#[cfg(target_os = "macos")]
mod platform_macos {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::Path;
    use std::process::ExitCode;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::time::Instant;

    use async_channel::{Receiver, Sender};
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly, sel};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSMenu, NSMenuItem, NSWorkspace,
    };
    use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSURL, ns_string};
    use tracing::{error, info, warn};

    use super::*;

    unsafe extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(
            queue: *const c_void,
            context: *mut c_void,
            work: unsafe extern "C" fn(*mut c_void),
        );
    }

    enum RuntimeEvent {
        Tray(TrayCommand),
        Session(SessionEvent),
        Idle(u64, IdleEvent),
        AppInhibit(u64, AppInhibitEvent),
        Overlay(OverlayAction),
        Settings(SettingsAction),
    }

    struct MainLoopBridge {
        runtime: Rc<RefCell<AppRuntime>>,
        rx: mpsc::Receiver<RuntimeEvent>,
    }

    thread_local! {
        static MAIN_BRIDGE: RefCell<Option<MainLoopBridge>> = const { RefCell::new(None) };
    }

    pub struct PlatformTimer(Retained<NSTimer>);

    impl PlatformTimer {
        pub fn schedule_once(delay_seconds: u32, f: impl FnOnce() + 'static) -> Self {
            let slot = Rc::new(RefCell::new(Some(f)));
            let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
                if let Some(cb) = slot.borrow_mut().take() {
                    cb();
                }
            });
            let timer = unsafe {
                NSTimer::timerWithTimeInterval_repeats_block(
                    f64::from(delay_seconds.max(1)),
                    false,
                    &block,
                )
            };
            unsafe {
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            }
            Self(timer)
        }

        pub fn schedule_repeating_1s(f: impl FnMut() -> bool + 'static) -> Self {
            let cb = RefCell::new(f);
            let block = RcBlock::new(move |timer: NonNull<NSTimer>| {
                let keep = (cb.borrow_mut())();
                if !keep {
                    unsafe { timer.as_ref().invalidate() };
                }
            });
            let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(1.0, true, &block) };
            unsafe {
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            }
            Self(timer)
        }

        pub fn cancel(self) {
            self.0.invalidate();
        }
    }

    pub fn run() -> ExitCode {
        let Some(mtm) = MainThreadMarker::new() else {
            error!("safeeyes-rs must start on the macOS main thread");
            return ExitCode::FAILURE;
        };

        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        install_edit_menu(mtm, &app);

        start_application();
        app.run();
        ExitCode::SUCCESS
    }

    fn install_edit_menu(mtm: MainThreadMarker, app: &NSApplication) {
        let main_menu = NSMenu::new(mtm);

        let app_menu_item = NSMenuItem::new(mtm);
        main_menu.addItem(&app_menu_item);

        let edit_menu_item = NSMenuItem::new(mtm);
        let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));

        for (title, action, key) in [
            ("Undo", sel!(undo:), "z"),
            ("Redo", sel!(redo:), "Z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
        ] {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    Some(action),
                    &NSString::from_str(key),
                )
            };
            edit_menu.addItem(&item);
        }

        edit_menu_item.setSubmenu(Some(&edit_menu));
        main_menu.addItem(&edit_menu_item);
        app.setMainMenu(Some(&main_menu));
    }

    fn start_application() {
        let (config, config_path, profiles, active_profile_id) = load_initial_config();

        let (tray_tx, tray_rx) = async_channel::unbounded::<TrayCommand>();
        let (session_tx, session_rx) = async_channel::unbounded::<SessionEvent>();
        let (idle_tx, idle_rx) = async_channel::unbounded::<(u64, IdleEvent)>();
        let (app_inhibit_tx, app_inhibit_rx) = async_channel::unbounded::<(u64, AppInhibitEvent)>();
        let (overlay_tx, overlay_rx) = async_channel::unbounded::<OverlayAction>();
        let (settings_tx, settings_rx) = async_channel::unbounded::<SettingsAction>();

        let (core, initial_effects) = CoreState::new(config.clone(), Instant::now());
        let initial_snapshot = TraySnapshot {
            enabled: core.is_enabled(),
            in_break: core.is_in_break(),
            status_line: core.tray_status_line(),
            short_break_seconds: config.short_break_duration_seconds,
            long_break_seconds: config.long_break_duration_seconds,
            timer_mode: config.timer_mode,
            idle_reset_seconds: config.idle_reset_seconds,
            profiles: profiles.clone(),
            active_profile_id: active_profile_id.clone(),
        };

        let tray_handle = SafeEyesTray::spawn(tray_tx, initial_snapshot);
        spawn_session_monitors(session_tx);
        let idle_watcher = if config.timer_mode == TimerMode::SmartPause {
            spawn_idle_with_gen(config.idle_pause_seconds, 1, &idle_tx)
        } else {
            None
        };
        let app_monitor = spawn_app_with_gen(
            config.pause_on_fullscreen,
            config.excluded_apps.clone(),
            1,
            &app_inhibit_tx,
        );

        let runtime = Rc::new(RefCell::new(AppRuntime {
            config_path,
            profiles,
            active_profile_id,
            core,
            overlay: BreakOverlayManager::new(),
            overlay_tx,
            settings: SettingsWindowManager::new(),
            settings_tx,
            tray_handle,
            idle_watcher,
            idle_tx,
            idle_generation: 1,
            app_monitor,
            app_tx: app_inhibit_tx,
            app_generation: 1,
            wait_timer: None,
            break_ticker: None,
            reenable_timer: None,
        }));

        let (event_tx, event_rx) = mpsc::channel::<RuntimeEvent>();
        MAIN_BRIDGE.with(|slot| {
            *slot.borrow_mut() = Some(MainLoopBridge {
                runtime: Rc::clone(&runtime),
                rx: event_rx,
            });
        });

        spawn_forwarder("safeeyes-fw-tray", tray_rx, event_tx.clone(), RuntimeEvent::Tray);
        spawn_forwarder(
            "safeeyes-fw-session",
            session_rx,
            event_tx.clone(),
            RuntimeEvent::Session,
        );
        spawn_forwarder("safeeyes-fw-idle", idle_rx, event_tx.clone(), |(g, ev)| {
            RuntimeEvent::Idle(g, ev)
        });
        spawn_forwarder(
            "safeeyes-fw-app",
            app_inhibit_rx,
            event_tx.clone(),
            |(g, ev)| RuntimeEvent::AppInhibit(g, ev),
        );
        spawn_forwarder(
            "safeeyes-fw-overlay",
            overlay_rx,
            event_tx.clone(),
            RuntimeEvent::Overlay,
        );
        spawn_forwarder(
            "safeeyes-fw-settings",
            settings_rx,
            event_tx,
            RuntimeEvent::Settings,
        );

        apply_effects(&runtime, initial_effects);
        info!("safeeyes-rs started and running in macOS menu bar");
    }

    fn spawn_forwarder<T: Send + 'static>(
        name: &str,
        rx: Receiver<T>,
        tx: mpsc::Sender<RuntimeEvent>,
        map: fn(T) -> RuntimeEvent,
    ) {
        if let Err(err) = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                while let Ok(item) = rx.recv_blocking() {
                    if tx.send(map(item)).is_err() {
                        break;
                    }
                    unsafe {
                        dispatch_async_f(
                            std::ptr::addr_of!(_dispatch_main_q),
                            std::ptr::null_mut(),
                            drain_runtime_events,
                        );
                    }
                }
            })
        {
            warn!("failed to spawn forwarder thread {name}: {err}");
        }
    }

    unsafe extern "C" fn drain_runtime_events(_ctx: *mut c_void) {
        let pending = MAIN_BRIDGE.with(|slot| {
            let borrow = slot.borrow();
            let bridge = borrow.as_ref()?;
            let mut items = Vec::new();
            while let Ok(ev) = bridge.rx.try_recv() {
                items.push(ev);
            }
            Some((Rc::clone(&bridge.runtime), items))
        });

        let Some((rt, events)) = pending else {
            return;
        };

        for ev in events {
            match ev {
                RuntimeEvent::Tray(cmd) => handle_tray_command(&rt, cmd),
                RuntimeEvent::Session(sev) => handle_session_event(&rt, sev),
                RuntimeEvent::Idle(gen_id, iev) => handle_idle_event(&rt, gen_id, iev),
                RuntimeEvent::AppInhibit(gen_id, aev) => handle_app_inhibit_event(&rt, gen_id, aev),
                RuntimeEvent::Overlay(act) => handle_overlay_action(&rt, act),
                RuntimeEvent::Settings(act) => handle_settings_action(&rt, act),
            }
        }
    }

    pub fn spawn_idle_with_gen(
        idle_pause_seconds: u64,
        generation: u64,
        outer_tx: &Sender<(u64, IdleEvent)>,
    ) -> Option<IdleWatcherHandle> {
        if idle_pause_seconds == 0 {
            return None;
        }
        let (raw_tx, raw_rx) = async_channel::unbounded::<IdleEvent>();
        let handle = spawn_idle_monitor(idle_pause_seconds, raw_tx)?;

        let forwarded_tx = outer_tx.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("safeeyes-idle-gen".to_string())
            .spawn(move || {
                while let Ok(ev) = raw_rx.recv_blocking() {
                    if forwarded_tx.send_blocking((generation, ev)).is_err() {
                        break;
                    }
                }
            })
        {
            warn!("failed to spawn idle generation forwarder: {err}");
        }
        Some(handle)
    }

    pub fn spawn_app_with_gen(
        pause_on_fullscreen: bool,
        excluded_apps: Vec<String>,
        generation: u64,
        outer_tx: &Sender<(u64, AppInhibitEvent)>,
    ) -> Option<AppMonitorHandle> {
        let (raw_tx, raw_rx) = async_channel::unbounded::<AppInhibitEvent>();
        let handle = spawn_app_monitor(pause_on_fullscreen, excluded_apps, raw_tx)?;

        let forwarded_tx = outer_tx.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("safeeyes-app-gen".to_string())
            .spawn(move || {
                while let Ok(ev) = raw_rx.recv_blocking() {
                    if forwarded_tx.send_blocking((generation, ev)).is_err() {
                        break;
                    }
                }
            })
        {
            warn!("failed to spawn app monitor forwarder: {err}");
        }
        Some(handle)
    }

    pub fn open_path_in_desktop(path: &Path) {
        let ns_path = NSString::from_str(&path.to_string_lossy());
        let url = NSURL::fileURLWithPath(&ns_path);
        if !NSWorkspace::sharedWorkspace().openURL(&url) {
            warn!("failed to open {} via NSWorkspace", path.display());
        }
    }

    pub fn quit_app(_rt: &Rc<RefCell<AppRuntime>>) {
        MAIN_BRIDGE.with(|slot| {
            *slot.borrow_mut() = None;
        });
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).terminate(None);
        }
    }
}
