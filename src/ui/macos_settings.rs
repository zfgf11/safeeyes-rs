use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use async_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSBezelStyle, NSBorderType,
    NSBox, NSBoxType, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSFontWeightSemibold, NSLayoutAttribute, NSLayoutConstraintOrientation, NSPopUpButton,
    NSScrollView, NSStackView, NSTextAlignment, NSTextField, NSTextView, NSTitlePosition,
    NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, ns_string,
};
use tracing::warn;

use crate::core::config::{Config, FocusProfile, TimerMode};
pub use crate::ui::SettingsAction;

const ZERO_RECT: NSRect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));

#[derive(Clone, Copy)]
enum ControlEvent {
    ProfileChanged,
    ToggleNewRow,
    CreateProfile,
    CancelCreate,
    DeleteProfile,
    ResetDefaults,
    Cancel,
    Save,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    struct FlippedView;

    unsafe impl NSObjectProtocol for FlippedView {}

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl FlippedView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), initWithFrame: ZERO_RECT] }
    }
}

struct DelegateIvars {
    slot: Weak<RefCell<Option<Rc<SettingsSession>>>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct SettingsWindowDelegate;

    unsafe impl NSObjectProtocol for SettingsWindowDelegate {}

    unsafe impl NSWindowDelegate for SettingsWindowDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            if let Some(slot) = self.ivars().slot.upgrade() {
                *slot.borrow_mut() = None;
            }
        }
    }
);

impl SettingsWindowDelegate {
    fn new(
        mtm: MainThreadMarker,
        slot: Weak<RefCell<Option<Rc<SettingsSession>>>>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { slot });
        unsafe { msg_send![super(this), init] }
    }
}

struct ControlTargetIvars {
    session: Weak<SettingsSession>,
    tx: Sender<SettingsAction>,
    event: ControlEvent,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = ControlTargetIvars]
    struct SettingsControlTarget;

    unsafe impl NSObjectProtocol for SettingsControlTarget {}

    impl SettingsControlTarget {
        #[unsafe(method(handleAction:))]
        fn handle_action(&self, _sender: Option<&AnyObject>) {
            let Some(session) = self.ivars().session.upgrade() else {
                return;
            };
            handle_control_event(&session, &self.ivars().tx, self.ivars().event);
        }
    }
);

impl SettingsControlTarget {
    fn new(
        mtm: MainThreadMarker,
        session: Weak<SettingsSession>,
        tx: Sender<SettingsAction>,
        event: ControlEvent,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ControlTargetIvars { session, tx, event });
        unsafe { msg_send![super(this), init] }
    }
}

struct SettingsWidgets {
    interval_mins: Retained<NSTextField>,
    short_secs: Retained<NSTextField>,
    short_before_long: Retained<NSTextField>,
    long_secs: Retained<NSTextField>,
    pre_break_secs: Retained<NSTextField>,
    max_skips: Retained<NSTextField>,
    snooze_mins: Retained<NSTextField>,
    timer_mode: Retained<NSPopUpButton>,
    idle_pause_secs: Retained<NSTextField>,
    idle_reset_secs: Retained<NSTextField>,
    pause_on_fullscreen: Retained<NSButton>,
    excluded_apps: Retained<NSTextField>,
    enable_sound: Retained<NSButton>,
    short_exercises: Retained<NSTextView>,
    long_exercises: Retained<NSTextView>,
}

impl SettingsWidgets {
    fn apply_config(&self, cfg: &Config) {
        set_u64(&self.interval_mins, cfg.short_break_interval_minutes);
        set_u64(&self.short_secs, cfg.short_break_duration_seconds);
        set_u64(
            &self.short_before_long,
            u64::from(cfg.short_breaks_before_long),
        );
        set_u64(&self.long_secs, cfg.long_break_duration_seconds);
        set_u64(&self.pre_break_secs, cfg.pre_break_warning_seconds);
        set_u64(&self.max_skips, u64::from(cfg.max_skips));
        set_u64(&self.snooze_mins, cfg.snooze_duration_minutes);
        self.timer_mode.selectItemAtIndex(match cfg.timer_mode {
            TimerMode::SmartPause => 0,
            TimerMode::Strict => 1,
        });
        set_u64(&self.idle_pause_secs, cfg.idle_pause_seconds);
        set_u64(&self.idle_reset_secs, cfg.idle_reset_seconds);
        self.pause_on_fullscreen.setState(if cfg.pause_on_fullscreen {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.excluded_apps
            .setStringValue(&NSString::from_str(&cfg.excluded_apps.join(", ")));
        self.enable_sound.setState(if cfg.enable_sound {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.short_exercises
            .setString(&NSString::from_str(&cfg.short_break_exercises.join("\n")));
        self.long_exercises
            .setString(&NSString::from_str(&cfg.long_break_exercises.join("\n")));
    }

    fn read_config(&self, base: &Config) -> Config {
        let mut cfg = base.clone();
        cfg.short_break_interval_minutes =
            read_u64(&self.interval_mins, base.short_break_interval_minutes, 1, 240);
        cfg.short_break_duration_seconds =
            read_u64(&self.short_secs, base.short_break_duration_seconds, 1, 600);
        cfg.short_breaks_before_long = read_u64(
            &self.short_before_long,
            u64::from(base.short_breaks_before_long),
            0,
            20,
        ) as u32;
        cfg.long_break_duration_seconds =
            read_u64(&self.long_secs, base.long_break_duration_seconds, 1, 1800);
        cfg.pre_break_warning_seconds =
            read_u64(&self.pre_break_secs, base.pre_break_warning_seconds, 0, 120);
        cfg.max_skips = read_u64(&self.max_skips, u64::from(base.max_skips), 0, 20) as u32;
        cfg.snooze_duration_minutes =
            read_u64(&self.snooze_mins, base.snooze_duration_minutes, 1, 60);
        cfg.timer_mode = if self.timer_mode.indexOfSelectedItem() == 1 {
            TimerMode::Strict
        } else {
            TimerMode::SmartPause
        };
        cfg.idle_pause_seconds =
            read_u64(&self.idle_pause_secs, base.idle_pause_seconds, 0, 3600);
        cfg.idle_reset_seconds =
            read_u64(&self.idle_reset_secs, base.idle_reset_seconds, 0, 3600);
        cfg.pause_on_fullscreen = self.pause_on_fullscreen.state() == NSControlStateValueOn;
        cfg.excluded_apps = self
            .excluded_apps
            .stringValue()
            .to_string()
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        cfg.enable_sound = self.enable_sound.state() == NSControlStateValueOn;
        cfg.short_break_exercises = read_lines(&self.short_exercises);
        cfg.long_break_exercises = read_lines(&self.long_exercises);
        cfg.sanitize();
        cfg
    }
}

struct SettingsSession {
    window: Retained<NSWindow>,
    doc_view: Retained<FlippedView>,
    widgets: SettingsWidgets,
    profile_dropdown: Retained<NSPopUpButton>,
    delete_btn: Retained<NSButton>,
    new_profile_row: Retained<NSView>,
    new_name_entry: Retained<NSTextField>,
    profile_feedback: Retained<NSTextField>,
    profiles: RefCell<Vec<FocusProfile>>,
    active_id: RefCell<String>,
    base_config: RefCell<Config>,
    suppress_dropdown: Cell<bool>,
    _delegate: Retained<SettingsWindowDelegate>,
    _targets: RefCell<Vec<Retained<SettingsControlTarget>>>,
}

/// Manages a lazily constructed native AppKit Preferences window (0 idle memory when closed).
pub struct SettingsWindowManager {
    session: Rc<RefCell<Option<Rc<SettingsSession>>>>,
}

impl SettingsWindowManager {
    pub fn new() -> Self {
        Self {
            session: Rc::new(RefCell::new(None)),
        }
    }

    pub fn open(
        &self,
        profiles: &[FocusProfile],
        active_id: &str,
        current: &Config,
        action_tx: &Sender<SettingsAction>,
    ) {
        let Some(mtm) = MainThreadMarker::new() else {
            warn!("SettingsWindowManager::open must run on main thread");
            return;
        };

        let app = NSApplication::sharedApplication(mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        if let Some(existing) = self.session.borrow().as_ref().cloned() {
            Self::apply_session_state(&existing, profiles, active_id, current);
            layout_and_scroll_top(&existing);
            existing.window.makeKeyAndOrderFront(None);
            return;
        }

        let session = build_settings_window(
            mtm,
            profiles,
            active_id,
            current,
            action_tx,
            &self.session,
        );
        *self.session.borrow_mut() = Some(Rc::clone(&session));
        layout_and_scroll_top(&session);
        session.window.center();
        session.window.makeKeyAndOrderFront(None);
    }

    pub fn sync_profile(&self, profiles: &[FocusProfile], active_id: &str, config: &Config) {
        if let Some(session) = self.session.borrow().as_ref().cloned() {
            Self::apply_session_state(&session, profiles, active_id, config);
        }
    }

    pub fn show_profile_error(&self, message: &str) {
        if let Some(session) = self.session.borrow().as_ref() {
            session
                .profile_feedback
                .setStringValue(&NSString::from_str(message));
            session.profile_feedback.setHidden(false);
        }
    }

    fn apply_session_state(
        session: &SettingsSession,
        profiles: &[FocusProfile],
        active_id: &str,
        config: &Config,
    ) {
        session.suppress_dropdown.set(true);
        *session.profiles.borrow_mut() = profiles.to_vec();
        *session.active_id.borrow_mut() = active_id.to_string();
        *session.base_config.borrow_mut() = config.clone();

        session.profile_dropdown.removeAllItems();
        for p in profiles {
            session
                .profile_dropdown
                .addItemWithTitle(&NSString::from_str(&p.name));
        }

        let selected_idx = profiles
            .iter()
            .position(|p| p.id == active_id)
            .unwrap_or(0);
        if !profiles.is_empty() {
            session
                .profile_dropdown
                .selectItemAtIndex(selected_idx as isize);
        }
        let is_default = profiles
            .get(selected_idx)
            .map(|p| p.is_default)
            .unwrap_or(true);
        session.delete_btn.setEnabled(!is_default);

        session.new_profile_row.setHidden(true);
        session.new_name_entry.setStringValue(ns_string!(""));
        session.profile_feedback.setHidden(true);

        session.widgets.apply_config(config);
        session.suppress_dropdown.set(false);
    }
}

impl Default for SettingsWindowManager {
    fn default() -> Self {
        Self::new()
    }
}

fn layout_and_scroll_top(session: &SettingsSession) {
    if let Some(cv) = session.window.contentView() {
        cv.layoutSubtreeIfNeeded();
    }
    session.doc_view.scrollPoint(NSPoint::new(0.0, 0.0));
}

fn build_settings_window(
    mtm: MainThreadMarker,
    profiles: &[FocusProfile],
    active_id: &str,
    current: &Config,
    action_tx: &Sender<SettingsAction>,
    slot: &Rc<RefCell<Option<Rc<SettingsSession>>>>,
) -> Rc<SettingsSession> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(560.0, 700.0));
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(ns_string!("SafeEyes Preferences"));
    window.setMinSize(NSSize::new(500.0, 480.0));

    let delegate = SettingsWindowDelegate::new(mtm, Rc::downgrade(slot));
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let content_view = window.contentView();

    let scroll_view = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect);
    scroll_view.setHasVerticalScroller(true);
    scroll_view.setDrawsBackground(false);
    scroll_view.setTranslatesAutoresizingMaskIntoConstraints(false);

    let doc_view = FlippedView::new(mtm);
    doc_view.setTranslatesAutoresizingMaskIntoConstraints(false);

    let stack = NSStackView::new(mtm);
    stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    stack.setAlignment(NSLayoutAttribute::Leading);
    stack.setSpacing(14.0);
    stack.setTranslatesAutoresizingMaskIntoConstraints(false);

    // Focus Mode section
    let focus_inner = add_section(mtm, &stack, "Focus Mode");
    let profile_row = NSView::initWithFrame(NSView::alloc(mtm), ZERO_RECT);
    profile_row.setTranslatesAutoresizingMaskIntoConstraints(false);

    let profile_dropdown =
        NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), ZERO_RECT, false);
    profile_dropdown.setTranslatesAutoresizingMaskIntoConstraints(false);
    profile_dropdown.setContentHuggingPriority_forOrientation(
        200.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    profile_dropdown.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    let new_btn = make_button(mtm, "New", "");
    new_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    new_btn.setContentHuggingPriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    new_btn.setContentCompressionResistancePriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    let delete_btn = make_button(mtm, "Delete", "");
    delete_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    delete_btn.setContentHuggingPriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    delete_btn.setContentCompressionResistancePriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    profile_row.addSubview(&profile_dropdown);
    profile_row.addSubview(&new_btn);
    profile_row.addSubview(&delete_btn);
    profile_row
        .heightAnchor()
        .constraintGreaterThanOrEqualToConstant(28.0)
        .setActive(true);
    profile_dropdown
        .leadingAnchor()
        .constraintEqualToAnchor(&profile_row.leadingAnchor())
        .setActive(true);
    profile_dropdown
        .centerYAnchor()
        .constraintEqualToAnchor(&profile_row.centerYAnchor())
        .setActive(true);
    profile_dropdown
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&new_btn.leadingAnchor(), -8.0)
        .setActive(true);
    new_btn
        .centerYAnchor()
        .constraintEqualToAnchor(&profile_row.centerYAnchor())
        .setActive(true);
    new_btn
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&delete_btn.leadingAnchor(), -8.0)
        .setActive(true);
    delete_btn
        .centerYAnchor()
        .constraintEqualToAnchor(&profile_row.centerYAnchor())
        .setActive(true);
    delete_btn
        .trailingAnchor()
        .constraintEqualToAnchor(&profile_row.trailingAnchor())
        .setActive(true);

    focus_inner.addArrangedSubview(&profile_row);
    pin_horizontal(&profile_row, &focus_inner);

    let new_profile_row = NSView::initWithFrame(NSView::alloc(mtm), ZERO_RECT);
    new_profile_row.setHidden(true);
    new_profile_row.setTranslatesAutoresizingMaskIntoConstraints(false);

    let new_name_entry = NSTextField::initWithFrame(NSTextField::alloc(mtm), ZERO_RECT);
    new_name_entry.setPlaceholderString(Some(ns_string!("Mode name (e.g. Deep Work)")));
    new_name_entry.setTranslatesAutoresizingMaskIntoConstraints(false);
    new_name_entry.setContentHuggingPriority_forOrientation(
        200.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    new_name_entry.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    let create_confirm_btn = make_button(mtm, "Create", "");
    create_confirm_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    create_confirm_btn.setContentHuggingPriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    create_confirm_btn.setContentCompressionResistancePriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    let create_cancel_btn = make_button(mtm, "Cancel", "");
    create_cancel_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    create_cancel_btn.setContentHuggingPriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    create_cancel_btn.setContentCompressionResistancePriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    new_profile_row.addSubview(&new_name_entry);
    new_profile_row.addSubview(&create_confirm_btn);
    new_profile_row.addSubview(&create_cancel_btn);
    new_profile_row
        .heightAnchor()
        .constraintEqualToConstant(28.0)
        .setActive(true);
    new_name_entry
        .leadingAnchor()
        .constraintEqualToAnchor(&new_profile_row.leadingAnchor())
        .setActive(true);
    new_name_entry
        .centerYAnchor()
        .constraintEqualToAnchor(&new_profile_row.centerYAnchor())
        .setActive(true);
    new_name_entry
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&create_confirm_btn.leadingAnchor(), -8.0)
        .setActive(true);
    create_confirm_btn
        .centerYAnchor()
        .constraintEqualToAnchor(&new_profile_row.centerYAnchor())
        .setActive(true);
    create_confirm_btn
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&create_cancel_btn.leadingAnchor(), -8.0)
        .setActive(true);
    create_cancel_btn
        .centerYAnchor()
        .constraintEqualToAnchor(&new_profile_row.centerYAnchor())
        .setActive(true);
    create_cancel_btn
        .trailingAnchor()
        .constraintEqualToAnchor(&new_profile_row.trailingAnchor())
        .setActive(true);

    focus_inner.addArrangedSubview(&new_profile_row);
    pin_horizontal(&new_profile_row, &focus_inner);

    let profile_feedback = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
    profile_feedback.setTextColor(Some(&NSColor::systemRedColor()));
    profile_feedback.setHidden(true);
    profile_feedback.setTranslatesAutoresizingMaskIntoConstraints(false);
    focus_inner.addArrangedSubview(&profile_feedback);
    pin_horizontal(&profile_feedback, &focus_inner);

    // Breaks & Timing section
    let breaks_inner = add_section(mtm, &stack, "Breaks & Timing");
    let interval_mins = add_number_row(
        mtm,
        &breaks_inner,
        "Break interval (minutes)",
        "Time between breaks",
    );
    let short_secs = add_number_row(
        mtm,
        &breaks_inner,
        "Short break duration (seconds)",
        "Length of each short break",
    );
    let short_before_long = add_number_row(
        mtm,
        &breaks_inner,
        "Short breaks before long break",
        "Set to 0 to disable long breaks",
    );
    let long_secs = add_number_row(
        mtm,
        &breaks_inner,
        "Long break duration (seconds)",
        "Length of each long break",
    );
    let pre_break_secs = add_number_row(
        mtm,
        &breaks_inner,
        "Pre-break warning (seconds)",
        "Desktop notification before break (0 = off)",
    );
    let max_skips = add_number_row(
        mtm,
        &breaks_inner,
        "Max skips / snoozes",
        "Allowed skips or snoozes before reset (0 = none)",
    );
    let snooze_mins = add_number_row(
        mtm,
        &breaks_inner,
        "Snooze duration (minutes)",
        "Postpone duration when clicking Snooze",
    );

    // Idle & Timer Mode section
    let idle_inner = add_section(mtm, &stack, "Idle & Timer Mode");
    let timer_mode =
        NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), ZERO_RECT, false);
    timer_mode.setTranslatesAutoresizingMaskIntoConstraints(false);
    timer_mode.addItemWithTitle(ns_string!("Smart Pause (idle-aware)"));
    timer_mode.addItemWithTitle(ns_string!("Strict (fixed interval)"));
    timer_mode
        .widthAnchor()
        .constraintGreaterThanOrEqualToConstant(210.0)
        .setActive(true);
    add_labeled_row(
        mtm,
        &idle_inner,
        "Timer mode",
        "Smart Pause pauses on inactivity and respects video inhibitors",
        &timer_mode,
    );
    let idle_pause_secs = add_number_row(
        mtm,
        &idle_inner,
        "Idle pause threshold (seconds)",
        "Inactivity before pausing in Smart Pause mode (0 = off)",
    );
    let idle_reset_secs = add_number_row(
        mtm,
        &idle_inner,
        "Idle reset threshold (seconds)",
        "Inactivity after which break interval resets on return",
    );
    let pause_on_fullscreen = unsafe {
        NSButton::checkboxWithTitle_target_action(
            ns_string!("Pause while frontmost app is fullscreen"),
            None,
            None,
            mtm,
        )
    };
    idle_inner.addArrangedSubview(&pause_on_fullscreen);
    let excluded_apps = NSTextField::initWithFrame(NSTextField::alloc(mtm), ZERO_RECT);
    excluded_apps.setEditable(true);
    excluded_apps.setBezeled(true);
    excluded_apps.setPlaceholderString(Some(ns_string!("e.g. chiaki-ng, Steam")));
    excluded_apps.setTranslatesAutoresizingMaskIntoConstraints(false);
    excluded_apps
        .widthAnchor()
        .constraintEqualToConstant(210.0)
        .setActive(true);
    add_labeled_row(
        mtm,
        &idle_inner,
        "Excluded apps",
        "Comma-separated app names/bundle IDs (e.g. chiaki-ng)",
        &excluded_apps,
    );

    // Audio section
    let audio_inner = add_section(mtm, &stack, "Audio");
    let enable_sound = unsafe {
        NSButton::checkboxWithTitle_target_action(
            ns_string!("Play break chimes"),
            None,
            None,
            mtm,
        )
    };
    audio_inner.addArrangedSubview(&enable_sound);

    // Exercises section
    let ex_inner = add_section(mtm, &stack, "Exercises (one per line)");
    let short_exercises = add_text_editor(mtm, &ex_inner, "Short break prompts", 96.0);
    let long_exercises = add_text_editor(mtm, &ex_inner, "Long break prompts", 76.0);

    doc_view.addSubview(&stack);
    stack
        .topAnchor()
        .constraintEqualToAnchor_constant(&doc_view.topAnchor(), 18.0)
        .setActive(true);
    stack
        .bottomAnchor()
        .constraintEqualToAnchor_constant(&doc_view.bottomAnchor(), -18.0)
        .setActive(true);
    stack
        .leadingAnchor()
        .constraintEqualToAnchor_constant(&doc_view.leadingAnchor(), 20.0)
        .setActive(true);
    stack
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&doc_view.trailingAnchor(), -20.0)
        .setActive(true);

    scroll_view.setDocumentView(Some(&doc_view));
    doc_view
        .widthAnchor()
        .constraintEqualToAnchor(&scroll_view.contentView().widthAnchor())
        .setActive(true);

    let separator = NSBox::initWithFrame(NSBox::alloc(mtm), ZERO_RECT);
    separator.setBoxType(NSBoxType::Separator);
    separator.setTranslatesAutoresizingMaskIntoConstraints(false);

    // Footer bar
    let footer = NSView::initWithFrame(NSView::alloc(mtm), ZERO_RECT);
    footer.setTranslatesAutoresizingMaskIntoConstraints(false);
    footer
        .heightAnchor()
        .constraintEqualToConstant(52.0)
        .setActive(true);

    let reset_btn = make_button(mtm, "Reset Defaults", "");
    reset_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    let cancel_btn = make_button(mtm, "Cancel", "\x1b");
    cancel_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    let save_btn = make_button(mtm, "Save", "\r");
    save_btn.setTranslatesAutoresizingMaskIntoConstraints(false);
    save_btn.setBezelColor(Some(&NSColor::controlAccentColor()));

    footer.addSubview(&reset_btn);
    footer.addSubview(&cancel_btn);
    footer.addSubview(&save_btn);
    reset_btn
        .leadingAnchor()
        .constraintEqualToAnchor_constant(&footer.leadingAnchor(), 20.0)
        .setActive(true);
    reset_btn
        .centerYAnchor()
        .constraintEqualToAnchor(&footer.centerYAnchor())
        .setActive(true);
    save_btn
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&footer.trailingAnchor(), -20.0)
        .setActive(true);
    save_btn
        .centerYAnchor()
        .constraintEqualToAnchor(&footer.centerYAnchor())
        .setActive(true);
    cancel_btn
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&save_btn.leadingAnchor(), -10.0)
        .setActive(true);
    cancel_btn
        .centerYAnchor()
        .constraintEqualToAnchor(&footer.centerYAnchor())
        .setActive(true);

    if let Some(cv) = content_view {
        cv.addSubview(&scroll_view);
        cv.addSubview(&separator);
        cv.addSubview(&footer);

        scroll_view
            .topAnchor()
            .constraintEqualToAnchor(&cv.topAnchor())
            .setActive(true);
        scroll_view
            .leadingAnchor()
            .constraintEqualToAnchor(&cv.leadingAnchor())
            .setActive(true);
        scroll_view
            .trailingAnchor()
            .constraintEqualToAnchor(&cv.trailingAnchor())
            .setActive(true);
        scroll_view
            .bottomAnchor()
            .constraintEqualToAnchor(&separator.topAnchor())
            .setActive(true);

        separator
            .leadingAnchor()
            .constraintEqualToAnchor(&cv.leadingAnchor())
            .setActive(true);
        separator
            .trailingAnchor()
            .constraintEqualToAnchor(&cv.trailingAnchor())
            .setActive(true);
        separator
            .bottomAnchor()
            .constraintEqualToAnchor(&footer.topAnchor())
            .setActive(true);

        footer
            .leadingAnchor()
            .constraintEqualToAnchor(&cv.leadingAnchor())
            .setActive(true);
        footer
            .trailingAnchor()
            .constraintEqualToAnchor(&cv.trailingAnchor())
            .setActive(true);
        footer
            .bottomAnchor()
            .constraintEqualToAnchor(&cv.bottomAnchor())
            .setActive(true);
    }

    let widgets = SettingsWidgets {
        interval_mins,
        short_secs,
        short_before_long,
        long_secs,
        pre_break_secs,
        max_skips,
        snooze_mins,
        timer_mode,
        idle_pause_secs,
        idle_reset_secs,
        pause_on_fullscreen,
        excluded_apps,
        enable_sound,
        short_exercises,
        long_exercises,
    };

    let session = Rc::new(SettingsSession {
        window,
        doc_view,
        widgets,
        profile_dropdown: profile_dropdown.clone(),
        delete_btn: delete_btn.clone(),
        new_profile_row,
        new_name_entry: new_name_entry.clone(),
        profile_feedback,
        profiles: RefCell::new(profiles.to_vec()),
        active_id: RefCell::new(active_id.to_string()),
        base_config: RefCell::new(current.clone()),
        suppress_dropdown: Cell::new(false),
        _delegate: delegate,
        _targets: RefCell::new(Vec::new()),
    });

    SettingsWindowManager::apply_session_state(&session, profiles, active_id, current);

    // Wire targets cleanly via weak reference to avoid Rc cycles.
    let mut targets = Vec::new();
    wire_control(
        mtm,
        &session,
        action_tx,
        &profile_dropdown,
        ControlEvent::ProfileChanged,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &new_btn,
        ControlEvent::ToggleNewRow,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &create_confirm_btn,
        ControlEvent::CreateProfile,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &new_name_entry,
        ControlEvent::CreateProfile,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &create_cancel_btn,
        ControlEvent::CancelCreate,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &delete_btn,
        ControlEvent::DeleteProfile,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &reset_btn,
        ControlEvent::ResetDefaults,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &cancel_btn,
        ControlEvent::Cancel,
        &mut targets,
    );
    wire_control(
        mtm,
        &session,
        action_tx,
        &save_btn,
        ControlEvent::Save,
        &mut targets,
    );
    *session._targets.borrow_mut() = targets;

    session
}

fn wire_control(
    mtm: MainThreadMarker,
    session: &Rc<SettingsSession>,
    tx: &Sender<SettingsAction>,
    control: &objc2_app_kit::NSControl,
    event: ControlEvent,
    targets: &mut Vec<Retained<SettingsControlTarget>>,
) {
    let target = SettingsControlTarget::new(mtm, Rc::downgrade(session), tx.clone(), event);
    unsafe {
        control.setTarget(Some(&target));
        control.setAction(Some(sel!(handleAction:)));
    }
    targets.push(target);
}

fn handle_control_event(s: &SettingsSession, tx: &Sender<SettingsAction>, event: ControlEvent) {
    match event {
        ControlEvent::ProfileChanged => {
            if s.suppress_dropdown.get() {
                return;
            }
            let idx = s.profile_dropdown.indexOfSelectedItem();
            if idx < 0 {
                return;
            }
            let next_id = s.profiles.borrow().get(idx as usize).map(|p| p.id.clone());
            if let Some(id) = next_id
                && id != *s.active_id.borrow()
            {
                let _ = tx.try_send(SettingsAction::SwitchProfile(id));
            }
        }
        ControlEvent::ToggleNewRow => {
            s.profile_feedback.setHidden(true);
            let show = s.new_profile_row.isHidden();
            s.new_profile_row.setHidden(!show);
            if show {
                s.new_name_entry.setStringValue(ns_string!(""));
                s.window.makeFirstResponder(Some(&s.new_name_entry));
            }
        }
        ControlEvent::CreateProfile => {
            let name = s.new_name_entry.stringValue().to_string().trim().to_string();
            let cfg = s.widgets.read_config(&s.base_config.borrow());
            let _ = tx.try_send(SettingsAction::CreateProfile { name, config: cfg });
        }
        ControlEvent::CancelCreate => {
            s.new_profile_row.setHidden(true);
            s.profile_feedback.setHidden(true);
        }
        ControlEvent::DeleteProfile => {
            let id = s.active_id.borrow().clone();
            let _ = tx.try_send(SettingsAction::DeleteProfile(id));
        }
        ControlEvent::ResetDefaults => {
            s.widgets.apply_config(&Config::default());
        }
        ControlEvent::Cancel => {
            s.window.close();
        }
        ControlEvent::Save => {
            let profile_id = s.active_id.borrow().clone();
            let updated = s.widgets.read_config(&s.base_config.borrow());
            let _ = tx.try_send(SettingsAction::Save {
                profile_id,
                config: updated,
            });
            s.window.close();
        }
    }
}

fn add_section(mtm: MainThreadMarker, parent: &NSStackView, title: &str) -> Retained<NSStackView> {
    let heading = NSTextField::labelWithString(&NSString::from_str(title), mtm);
    heading.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, unsafe {
        NSFontWeightSemibold
    })));
    parent.addArrangedSubview(&heading);

    let card = NSBox::initWithFrame(NSBox::alloc(mtm), ZERO_RECT);
    card.setBoxType(NSBoxType::Custom);
    card.setTitlePosition(NSTitlePosition::NoTitle);
    card.setCornerRadius(10.0);
    card.setBorderWidth(1.0);
    card.setBorderColor(&NSColor::separatorColor());
    card.setFillColor(&NSColor::controlBackgroundColor());
    card.setContentViewMargins(NSSize::new(0.0, 0.0));
    card.setTranslatesAutoresizingMaskIntoConstraints(false);

    let inner = NSStackView::new(mtm);
    inner.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    inner.setAlignment(NSLayoutAttribute::Leading);
    inner.setSpacing(12.0);
    inner.setDetachesHiddenViews(true);
    inner.setTranslatesAutoresizingMaskIntoConstraints(false);

    // Attach inner with explicit Auto Layout edge constraints so NSBox grows to fit its content.
    if let Some(cv) = card.contentView() {
        cv.addSubview(&inner);
        inner
            .topAnchor()
            .constraintEqualToAnchor_constant(&cv.topAnchor(), 14.0)
            .setActive(true);
        inner
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&cv.bottomAnchor(), -14.0)
            .setActive(true);
        inner
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&cv.leadingAnchor(), 16.0)
            .setActive(true);
        inner
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&cv.trailingAnchor(), -16.0)
            .setActive(true);
    } else {
        card.addSubview(&inner);
        inner
            .topAnchor()
            .constraintEqualToAnchor_constant(&card.topAnchor(), 14.0)
            .setActive(true);
        inner
            .bottomAnchor()
            .constraintEqualToAnchor_constant(&card.bottomAnchor(), -14.0)
            .setActive(true);
        inner
            .leadingAnchor()
            .constraintEqualToAnchor_constant(&card.leadingAnchor(), 16.0)
            .setActive(true);
        inner
            .trailingAnchor()
            .constraintEqualToAnchor_constant(&card.trailingAnchor(), -16.0)
            .setActive(true);
    }

    parent.addArrangedSubview(&card);
    pin_horizontal(&card, parent);
    parent.setCustomSpacing_afterView(6.0, &heading);

    inner
}

fn add_number_row(
    mtm: MainThreadMarker,
    parent: &NSStackView,
    title: &str,
    subtitle: &str,
) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), ZERO_RECT);
    field.setEditable(true);
    field.setBezeled(true);
    field.setAlignment(NSTextAlignment::Right);
    field.setTranslatesAutoresizingMaskIntoConstraints(false);
    field
        .widthAnchor()
        .constraintEqualToConstant(84.0)
        .setActive(true);
    add_labeled_row(mtm, parent, title, subtitle, &field);
    field
}

fn add_labeled_row(
    mtm: MainThreadMarker,
    parent: &NSStackView,
    title: &str,
    subtitle: &str,
    control: &NSView,
) {
    let row = NSView::initWithFrame(NSView::alloc(mtm), ZERO_RECT);
    row.setTranslatesAutoresizingMaskIntoConstraints(false);

    let title_lbl = NSTextField::labelWithString(&NSString::from_str(title), mtm);
    title_lbl.setFont(Some(&NSFont::systemFontOfSize(13.0)));
    title_lbl.setTextColor(Some(&NSColor::labelColor()));
    title_lbl.setTranslatesAutoresizingMaskIntoConstraints(false);

    let sub_lbl = NSTextField::wrappingLabelWithString(&NSString::from_str(subtitle), mtm);
    sub_lbl.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    sub_lbl.setTextColor(Some(&NSColor::secondaryLabelColor()));
    sub_lbl.setTranslatesAutoresizingMaskIntoConstraints(false);
    sub_lbl.setContentCompressionResistancePriority_forOrientation(
        250.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    control.setContentHuggingPriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );
    control.setContentCompressionResistancePriority_forOrientation(
        750.0,
        NSLayoutConstraintOrientation::Horizontal,
    );

    row.addSubview(&title_lbl);
    row.addSubview(&sub_lbl);
    row.addSubview(control);

    title_lbl
        .topAnchor()
        .constraintEqualToAnchor(&row.topAnchor())
        .setActive(true);
    title_lbl
        .leadingAnchor()
        .constraintEqualToAnchor(&row.leadingAnchor())
        .setActive(true);
    title_lbl
        .trailingAnchor()
        .constraintLessThanOrEqualToAnchor_constant(&control.leadingAnchor(), -16.0)
        .setActive(true);

    sub_lbl
        .topAnchor()
        .constraintEqualToAnchor_constant(&title_lbl.bottomAnchor(), 2.0)
        .setActive(true);
    sub_lbl
        .leadingAnchor()
        .constraintEqualToAnchor(&row.leadingAnchor())
        .setActive(true);
    sub_lbl
        .trailingAnchor()
        .constraintLessThanOrEqualToAnchor_constant(&control.leadingAnchor(), -16.0)
        .setActive(true);
    sub_lbl
        .bottomAnchor()
        .constraintLessThanOrEqualToAnchor(&row.bottomAnchor())
        .setActive(true);

    control
        .trailingAnchor()
        .constraintEqualToAnchor(&row.trailingAnchor())
        .setActive(true);
    control
        .centerYAnchor()
        .constraintEqualToAnchor(&row.centerYAnchor())
        .setActive(true);

    row.heightAnchor()
        .constraintGreaterThanOrEqualToConstant(36.0)
        .setActive(true);

    parent.addArrangedSubview(&row);
    pin_horizontal(&row, parent);
}

fn add_text_editor(
    mtm: MainThreadMarker,
    parent: &NSStackView,
    title: &str,
    height: f64,
) -> Retained<NSTextView> {
    let lbl = NSTextField::labelWithString(&NSString::from_str(title), mtm);
    parent.addArrangedSubview(&lbl);

    let init_rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(460.0, height));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), init_rect);
    scroll.setHasVerticalScroller(true);
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setTranslatesAutoresizingMaskIntoConstraints(false);
    scroll
        .heightAnchor()
        .constraintEqualToConstant(height)
        .setActive(true);

    let tv = NSTextView::initWithFrame(NSTextView::alloc(mtm), init_rect);
    tv.setRichText(false);
    tv.setAllowsUndo(true);
    tv.setFont(Some(&NSFont::systemFontOfSize(13.0)));
    tv.setTextColor(Some(&NSColor::textColor()));
    tv.setBackgroundColor(&NSColor::textBackgroundColor());
    tv.setDrawsBackground(true);
    tv.setTextContainerInset(NSSize::new(6.0, 6.0));
    tv.setAutomaticQuoteSubstitutionEnabled(false);
    tv.setAutomaticDashSubstitutionEnabled(false);
    tv.setMinSize(NSSize::new(0.0, height));
    tv.setMaxSize(NSSize::new(f64::MAX, f64::MAX));
    tv.setVerticallyResizable(true);
    tv.setHorizontallyResizable(false);
    tv.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    if let Some(tc) = unsafe { tv.textContainer() } {
        tc.setWidthTracksTextView(true);
        tc.setContainerSize(NSSize::new(460.0, f64::MAX));
    }

    scroll.setDocumentView(Some(&tv));
    parent.addArrangedSubview(&scroll);
    pin_horizontal(&scroll, parent);

    tv
}

fn pin_horizontal(child: &NSView, parent: &NSView) {
    child
        .leadingAnchor()
        .constraintEqualToAnchor(&parent.leadingAnchor())
        .setActive(true);
    child
        .trailingAnchor()
        .constraintEqualToAnchor(&parent.trailingAnchor())
        .setActive(true);
}

fn make_button(mtm: MainThreadMarker, title: &str, key_equiv: &str) -> Retained<NSButton> {
    let btn = unsafe {
        NSButton::buttonWithTitle_target_action(&NSString::from_str(title), None, None, mtm)
    };
    btn.setBezelStyle(NSBezelStyle::Push);
    if !key_equiv.is_empty() {
        btn.setKeyEquivalent(&NSString::from_str(key_equiv));
    }
    btn
}

fn set_u64(field: &NSTextField, value: u64) {
    field.setStringValue(&NSString::from_str(&value.to_string()));
}

fn read_u64(field: &NSTextField, fallback: u64, min: i64, max: i64) -> u64 {
    let raw = field.stringValue().to_string();
    let parsed = raw.trim().parse::<i64>().unwrap_or(fallback as i64);
    parsed.clamp(min, max) as u64
}

fn read_lines(view: &NSTextView) -> Vec<String> {
    view.string()
        .to_string()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}
