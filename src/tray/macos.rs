use std::cell::RefCell;
use std::rc::Rc;

use async_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSImage, NSMenu, NSMenuItem, NSStatusBar,
    NSStatusItem,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, ns_string};
use tracing::{error, info, warn};

use crate::core::config::TimerMode;
use crate::tray::{TrayCommand, TraySnapshot, format_idle_label};

// NSVariableStatusItemLength is -1.0 in AppKit.
const VARIABLE_STATUS_ITEM_LENGTH: f64 = -1.0;

struct MenuCallbackIvars {
    tx: Sender<TrayCommand>,
    cmd: TrayCommand,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuCallbackIvars]
    struct MenuCallbackTarget;

    unsafe impl NSObjectProtocol for MenuCallbackTarget {}

    impl MenuCallbackTarget {
        #[unsafe(method(fire:))]
        fn fire(&self, _sender: Option<&AnyObject>) {
            if let Err(err) = self.ivars().tx.try_send(self.ivars().cmd.clone()) {
                warn!("failed to send macOS menu command: {err}");
            }
        }
    }
);

impl MenuCallbackTarget {
    fn new(mtm: MainThreadMarker, tx: Sender<TrayCommand>, cmd: TrayCommand) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuCallbackIvars { tx, cmd });
        unsafe { msg_send![super(this), init] }
    }
}

struct MacTrayInner {
    tx: Sender<TrayCommand>,
    status_item: Retained<NSStatusItem>,
    targets: Vec<Retained<MenuCallbackTarget>>,
}

#[derive(Clone)]
pub struct TrayHandle {
    inner: Rc<RefCell<MacTrayInner>>,
}

impl TrayHandle {
    pub fn update_snapshot(&self, snapshot: TraySnapshot) {
        let Some(mtm) = MainThreadMarker::new() else {
            warn!("TrayHandle::update_snapshot called off the main thread");
            return;
        };
        let mut inner = self.inner.borrow_mut();
        apply_snapshot_to_item(mtm, &mut inner, &snapshot);
    }

    pub fn shutdown(&self) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        let mut inner = self.inner.borrow_mut();
        let status_bar = NSStatusBar::systemStatusBar();
        status_bar.removeStatusItem(&inner.status_item);
        inner.targets.clear();
    }
}

pub struct SafeEyesTray;

impl SafeEyesTray {
    pub fn spawn(tx: Sender<TrayCommand>, initial: TraySnapshot) -> Option<TrayHandle> {
        let Some(mtm) = MainThreadMarker::new() else {
            error!("SafeEyesTray::spawn must run on the main thread");
            return None;
        };

        let status_bar = NSStatusBar::systemStatusBar();
        let status_item = status_bar.statusItemWithLength(VARIABLE_STATUS_ITEM_LENGTH);

        let mut inner = MacTrayInner {
            tx,
            status_item,
            targets: Vec::new(),
        };
        apply_snapshot_to_item(mtm, &mut inner, &initial);
        info!("macOS menu bar status item initialized");

        Some(TrayHandle {
            inner: Rc::new(RefCell::new(inner)),
        })
    }
}

fn apply_snapshot_to_item(
    mtm: MainThreadMarker,
    inner: &mut MacTrayInner,
    snapshot: &TraySnapshot,
) {
    if let Some(button) = inner.status_item.button(mtm) {
        let symbol_name = if snapshot.enabled {
            ns_string!("eye")
        } else {
            ns_string!("eye.slash")
        };
        if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            symbol_name,
            Some(ns_string!("SafeEyes")),
        ) {
            img.setTemplate(true);
            button.setImage(Some(&img));
            button.setTitle(ns_string!(""));
        } else {
            let fallback = if snapshot.enabled { "Eye" } else { "Eye (Off)" };
            button.setTitle(&NSString::from_str(fallback));
        }
        let tooltip = format!("SafeEyes — {}", snapshot.status_line);
        button.setToolTip(Some(&NSString::from_str(&tooltip)));
    }

    let mut targets: Vec<Retained<MenuCallbackTarget>> = Vec::new();
    let menu = build_menu(mtm, &inner.tx, snapshot, &mut targets);
    inner.status_item.setMenu(Some(&menu));
    inner.targets = targets;
}

fn build_menu(
    mtm: MainThreadMarker,
    tx: &Sender<TrayCommand>,
    snapshot: &TraySnapshot,
    targets: &mut Vec<Retained<MenuCallbackTarget>>,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("SafeEyes"));
    menu.setAutoenablesItems(false);

    // Next break / status info (disabled header item)
    let status_item = make_action_item(mtm, &snapshot.status_line, "", false, None, tx, targets);
    menu.addItem(&status_item);
    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Toggle enabled
    let toggle_label = if snapshot.enabled {
        "Enabled"
    } else {
        "Enable SafeEyes"
    };
    let toggle_item = make_action_item(
        mtm,
        toggle_label,
        "",
        true,
        Some(TrayCommand::ToggleEnabled),
        tx,
        targets,
    );
    toggle_item.setState(if snapshot.enabled {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    menu.addItem(&toggle_item);

    // Disable for... submenu
    let disable_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Disable for..."));
    disable_menu.setAutoenablesItems(false);
    for (label, mins) in [
        ("15 minutes", 15_u64),
        ("30 minutes", 30),
        ("1 hour", 60),
        ("2 hours", 120),
        ("4 hours", 240),
    ] {
        disable_menu.addItem(&make_action_item(
            mtm,
            label,
            "",
            true,
            Some(TrayCommand::DisableForMinutes(mins)),
            tx,
            targets,
        ));
    }
    disable_menu.addItem(&NSMenuItem::separatorItem(mtm));
    disable_menu.addItem(&make_action_item(
        mtm,
        "Until manually enabled",
        "",
        snapshot.enabled,
        Some(TrayCommand::DisableIndefinitely),
        tx,
        targets,
    ));
    menu.addItem(&make_submenu_item(mtm, "Disable for...", &disable_menu));

    // Take break now
    menu.addItem(&make_action_item(
        mtm,
        &format!("Take a {}s break now", snapshot.short_break_seconds),
        "",
        !snapshot.in_break,
        Some(TrayCommand::TakeShortBreakNow),
        tx,
        targets,
    ));
    menu.addItem(&make_action_item(
        mtm,
        &format!("Take a {}s break now", snapshot.long_break_seconds),
        "",
        !snapshot.in_break,
        Some(TrayCommand::TakeLongBreakNow),
        tx,
        targets,
    ));

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // Focus mode submenu
    let active_profile_name = snapshot
        .profiles
        .iter()
        .find(|p| p.id == snapshot.active_profile_id)
        .map(|p| p.name.as_str())
        .unwrap_or("Default");
    let focus_title = format!("Focus mode ({active_profile_name})");
    let focus_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(&focus_title));
    focus_menu.setAutoenablesItems(false);

    if !snapshot.profiles.is_empty() {
        for profile in &snapshot.profiles {
            let item = make_action_item(
                mtm,
                &profile.name,
                "",
                true,
                Some(TrayCommand::SwitchProfile(profile.id.clone())),
                tx,
                targets,
            );
            item.setState(if profile.id == snapshot.active_profile_id {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
            focus_menu.addItem(&item);
        }
        focus_menu.addItem(&NSMenuItem::separatorItem(mtm));
    }
    focus_menu.addItem(&make_action_item(
        mtm,
        "Open profiles folder",
        "",
        true,
        Some(TrayCommand::OpenProfilesFolder),
        tx,
        targets,
    ));
    menu.addItem(&make_submenu_item(mtm, &focus_title, &focus_menu));

    // Timer mode submenu
    let timer_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Timer mode"));
    timer_menu.setAutoenablesItems(false);
    let smart_item = make_action_item(
        mtm,
        &format_idle_label(snapshot.idle_reset_seconds),
        "",
        true,
        Some(TrayCommand::SetTimerMode(TimerMode::SmartPause)),
        tx,
        targets,
    );
    smart_item.setState(if snapshot.timer_mode == TimerMode::SmartPause {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    let strict_item = make_action_item(
        mtm,
        "Strict (fixed interval)",
        "",
        true,
        Some(TrayCommand::SetTimerMode(TimerMode::Strict)),
        tx,
        targets,
    );
    strict_item.setState(if snapshot.timer_mode == TimerMode::Strict {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
    timer_menu.addItem(&smart_item);
    timer_menu.addItem(&strict_item);
    menu.addItem(&make_submenu_item(mtm, "Timer mode", &timer_menu));

    // Settings submenu
    let settings_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Settings"));
    settings_menu.setAutoenablesItems(false);
    settings_menu.addItem(&make_action_item(
        mtm,
        "Preferences...",
        ",",
        true,
        Some(TrayCommand::OpenPreferences),
        tx,
        targets,
    ));
    settings_menu.addItem(&NSMenuItem::separatorItem(mtm));
    settings_menu.addItem(&make_action_item(
        mtm,
        "Open config file",
        "",
        true,
        Some(TrayCommand::OpenConfig),
        tx,
        targets,
    ));
    settings_menu.addItem(&make_action_item(
        mtm,
        "Reload config",
        "",
        true,
        Some(TrayCommand::ReloadConfig),
        tx,
        targets,
    ));
    menu.addItem(&make_submenu_item(mtm, "Settings", &settings_menu));

    menu.addItem(&make_action_item(
        mtm,
        "Quit",
        "q",
        true,
        Some(TrayCommand::Quit),
        tx,
        targets,
    ));

    menu
}

fn make_action_item(
    mtm: MainThreadMarker,
    title: &str,
    key_equivalent: &str,
    enabled: bool,
    command: Option<TrayCommand>,
    tx: &Sender<TrayCommand>,
    targets: &mut Vec<Retained<MenuCallbackTarget>>,
) -> Retained<NSMenuItem> {
    let action = command.as_ref().map(|_| sel!(fire:));
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key_equivalent),
        )
    };
    item.setEnabled(enabled);

    if let Some(cmd) = command {
        let target = MenuCallbackTarget::new(mtm, tx.clone(), cmd);
        unsafe { item.setTarget(Some(&target)) };
        targets.push(target);
    }

    item
}

fn make_submenu_item(
    mtm: MainThreadMarker,
    title: &str,
    submenu: &NSMenu,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            None,
            ns_string!(""),
        )
    };
    item.setSubmenu(Some(submenu));
    item
}
