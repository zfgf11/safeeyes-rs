use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use async_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBezelStyle, NSBorderType, NSBox, NSBoxType, NSButton,
    NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSFontWeightSemibold,
    NSLayoutAttribute, NSPopUpButton, NSScrollView, NSStackView, NSTextAlignment, NSTextField,
    NSTextView, NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSEdgeInsets, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    ns_string,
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
    enable_sound: Retained<NSButton>,
    short_exercises: Retained<NSTextView>,
    long_exercises: Retained<NSTextView>,
}

impl SettingsWidgets {
    fn apply_config(&self, cfg: &Config) {
        set_u64(&self.interval_mins, cfg.short_break_interval_minutes);
        set_u64(&self.short_secs, cfg.short_break_duration_seconds);
        set_u64(&self.short_before_long, u64::from(cfg.short_breaks_before_long));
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
        cfg.short_breaks_before_long =
            read_u64(&self.short_before_long, u64::from(base.short_breaks_before_long), 0, 20)
                as u32;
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
        cfg.enable_sound = self.enable_sound.state() == NSControlStateValueOn;
        cfg.short_break_exercises = read_lines(&self.short_exercises);
        cfg.long_break_exercises = read_lines(&self.long_exercises);
        cfg.sanitize();
        cfg
    }
}

struct SettingsSession {
    window: Retained<NSWindow>,
    widgets: SettingsWidgets,
    profile_dropdown: Retained<NSPopUpButton>,
    delete_btn: Retained<NSButton>,
    new_profile_row: Retained<NSStackView>,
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

fn build_settings_window(
    mtm: MainThreadMarker,
    profiles: &[FocusProfile],
    active_id: &str,
    current: &Config,
    action_tx: &Sender<SettingsAction>,
    slot: &Rc<RefCell<Option<Rc<SettingsSession>>>>,
) -> Rc<SettingsSession> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(560.0, 680.0));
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
    window.setMinSize(NSSize::new(480.0, 480.0));

    let delegate = SettingsWindowDelegate::new(mtm, Rc::downgrade(slot));
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

    let content_view = window.contentView();

    let scroll_view = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), ZERO_RECT);
    scroll_view.setHasVerticalScroller(true);
    scroll_view.setDrawsBackground(false);
    scroll_view.setTranslatesAutoresizingMaskIntoConstraints(false);

    let doc_view = FlippedView::new(mtm);
    doc_view.setTranslatesAutoresizingMaskIntoConstraints(false);

    let stack = NSStackView::new(mtm);
    stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    stack.setAlignment(NSLayoutAttribute::Leading);
    stack.setSpacing(16.0);
    stack.setEdgeInsets(NSEdgeInsets {
        top: 18.0,
        left: 20.0,
        bottom: 18.0,
        right: 20.0,
    });
    stack.setTranslatesAutoresizingMaskIntoConstraints(false);

    // Focus Mode section
    let focus_inner = add_section(mtm, &stack, "Focus Mode");
    let profile_row = NSStackView::new(mtm);
    profile_row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    profile_row.setAlignment(NSLayoutAttribute::CenterY);
    profile_row.setSpacing(8.0);
    profile_row.setTranslatesAutoresizingMaskIntoConstraints(false);

    let profile_dropdown =
        NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), ZERO_RECT, false);
    profile_dropdown.setTranslatesAutoresizingMaskIntoConstraints(false);
    let new_btn = make_button(mtm, "New", "");
    let delete_btn = make_button(mtm, "Delete", "");
    profile_row.addArrangedSubview(&profile_dropdown);
    profile_row.addArrangedSubview(&new_btn);
    profile_row.addArrangedSubview(&delete_btn);
    focus_inner.addArrangedSubview(&profile_row);
    profile_row
        .widthAnchor()
        .constraintEqualToAnchor(&focus_inner.widthAnchor())
        .setActive(true);

    let new_profile_row = NSStackView::new(mtm);
    new_profile_row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    new_profile_row.setAlignment(NSLayoutAttribute::CenterY);
    new_profile_row.setSpacing(8.0);
    new_profile_row.setHidden(true);
    new_profile_row.setTranslatesAutoresizingMaskIntoConstraints(false);

    let new_name_entry = NSTextField::initWithFrame(NSTextField::alloc(mtm), ZERO_RECT);
    new_name_entry.setPlaceholderString(Some(ns_string!("Mode name (e.g. Deep Work)")));
    new_name_entry.setTranslatesAutoresizingMaskIntoConstraints(false);
    let create_confirm_btn = make_button(mtm, "Create", "");
    let create_cancel_btn = make_button(mtm, "Cancel", "");
    new_profile_row.addArrangedSubview(&new_name_entry);
    new_profile_row.addArrangedSubview(&create_confirm_btn);
    new_profile_row.addArrangedSubview(&create_cancel_btn);
    focus_inner.addArrangedSubview(&new_profile_row);
    new_profile_row
        .widthAnchor()
        .constraintEqualToAnchor(&focus_inner.widthAnchor())
        .setActive(true);

    let profile_feedback = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
    profile_feedback.setTextColor(Some(&NSColor::systemRedColor()));
    profile_feedback.setHidden(true);
    focus_inner.addArrangedSubview(&profile_feedback);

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
    timer_mode.addItemWithTitle(ns_string!("Smart Pause (idle-aware)"));
    timer_mode.addItemWithTitle(ns_string!("Strict (fixed interval)"));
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

    // Audio section
    let audio_inner = add_section(mtm, &stack, "Audio");
    let enable_sound =
        unsafe { NSButton::checkboxWithTitle_target_action(ns_string!("Play break chimes"), None, None, mtm) };
    audio_inner.addArrangedSubview(&enable_sound);

    // Exercises section
    let ex_inner = add_section(mtm, &stack, "Exercises (one per line)");
    let short_exercises = add_text_editor(mtm, &ex_inner, "Short break prompts", 96.0);
    let long_exercises = add_text_editor(mtm, &ex_inner, "Long break prompts", 76.0);

    doc_view.addSubview(&stack);
    stack
        .topAnchor()
        .constraintEqualToAnchor(&doc_view.topAnchor())
        .setActive(true);
    stack
        .bottomAnchor()
        .constraintEqualToAnchor(&doc_view.bottomAnchor())
        .setActive(true);
    stack
        .leadingAnchor()
        .constraintEqualToAnchor(&doc_view.leadingAnchor())
        .setActive(true);
    stack
        .trailingAnchor()
        .constraintEqualToAnchor(&doc_view.trailingAnchor())
        .setActive(true);

    scroll_view.setDocumentView(Some(&doc_view));
    doc_view
        .widthAnchor()
        .constraintEqualToAnchor(&scroll_view.contentView().widthAnchor())
        .setActive(true);

    // Footer bar
    let footer = NSStackView::new(mtm);
    footer.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    footer.setAlignment(NSLayoutAttribute::CenterY);
    footer.setSpacing(10.0);
    footer.setEdgeInsets(NSEdgeInsets {
        top: 10.0,
        left: 20.0,
        bottom: 14.0,
        right: 20.0,
    });
    footer.setTranslatesAutoresizingMaskIntoConstraints(false);

    let reset_btn = make_button(mtm, "Reset Defaults", "");
    let spacer = NSView::initWithFrame(NSView::alloc(mtm), ZERO_RECT);
    spacer.setTranslatesAutoresizingMaskIntoConstraints(false);
    let cancel_btn = make_button(mtm, "Cancel", "\x1b");
    let save_btn = make_button(mtm, "Save", "\r");
    save_btn.setBezelColor(Some(&NSColor::controlAccentColor()));

    footer.addArrangedSubview(&reset_btn);
    footer.addArrangedSubview(&spacer);
    footer.addArrangedSubview(&cancel_btn);
    footer.addArrangedSubview(&save_btn);

    if let Some(cv) = content_view {
        cv.addSubview(&scroll_view);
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
        enable_sound,
        short_exercises,
        long_exercises,
    };

    let session = Rc::new(SettingsSession {
        window,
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

fn handle_control_event(
    s: &SettingsSession,
    tx: &Sender<SettingsAction>,
    event: ControlEvent,
) {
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

    let box_view = NSBox::initWithFrame(NSBox::alloc(mtm), ZERO_RECT);
    box_view.setBoxType(NSBoxType::Primary);
    box_view.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    box_view.setContentViewMargins(NSSize::new(12.0, 10.0));
    box_view.setTranslatesAutoresizingMaskIntoConstraints(false);

    let inner = NSStackView::new(mtm);
    inner.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    inner.setAlignment(NSLayoutAttribute::Leading);
    inner.setSpacing(10.0);
    inner.setTranslatesAutoresizingMaskIntoConstraints(false);

    box_view.setContentView(Some(&inner));
    parent.addArrangedSubview(&box_view);
    box_view
        .widthAnchor()
        .constraintEqualToAnchor_constant(&parent.widthAnchor(), -40.0)
        .setActive(true);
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
    let row = NSStackView::new(mtm);
    row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    row.setAlignment(NSLayoutAttribute::CenterY);
    row.setSpacing(12.0);
    row.setTranslatesAutoresizingMaskIntoConstraints(false);

    let labels = NSStackView::new(mtm);
    labels.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    labels.setAlignment(NSLayoutAttribute::Leading);
    labels.setSpacing(2.0);
    labels.setTranslatesAutoresizingMaskIntoConstraints(false);

    let title_lbl = NSTextField::labelWithString(&NSString::from_str(title), mtm);
    let sub_lbl = NSTextField::wrappingLabelWithString(&NSString::from_str(subtitle), mtm);
    sub_lbl.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    sub_lbl.setTextColor(Some(&NSColor::secondaryLabelColor()));

    labels.addArrangedSubview(&title_lbl);
    labels.addArrangedSubview(&sub_lbl);

    row.addArrangedSubview(&labels);
    row.addArrangedSubview(control);
    parent.addArrangedSubview(&row);
    row.widthAnchor()
        .constraintEqualToAnchor(&parent.widthAnchor())
        .setActive(true);
}

fn add_text_editor(
    mtm: MainThreadMarker,
    parent: &NSStackView,
    title: &str,
    height: f64,
) -> Retained<NSTextView> {
    let lbl = NSTextField::labelWithString(&NSString::from_str(title), mtm);
    parent.addArrangedSubview(&lbl);

    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), ZERO_RECT);
    scroll.setHasVerticalScroller(true);
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setTranslatesAutoresizingMaskIntoConstraints(false);
    scroll
        .heightAnchor()
        .constraintEqualToConstant(height)
        .setActive(true);

    let tv = NSTextView::initWithFrame(
        NSTextView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(460.0, height)),
    );
    tv.setRichText(false);
    tv.setAllowsUndo(true);
    tv.setAutomaticQuoteSubstitutionEnabled(false);
    tv.setAutomaticDashSubstitutionEnabled(false);
    tv.setMinSize(NSSize::new(0.0, height));
    tv.setMaxSize(NSSize::new(f64::MAX, f64::MAX));
    tv.setVerticallyResizable(true);
    tv.setHorizontallyResizable(false);

    scroll.setDocumentView(Some(&tv));
    parent.addArrangedSubview(&scroll);
    scroll
        .widthAnchor()
        .constraintEqualToAnchor(&parent.widthAnchor())
        .setActive(true);

    tv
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
