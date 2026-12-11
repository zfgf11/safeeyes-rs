use std::cell::Cell;

use async_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSApplication, NSApplicationActivationOptions,
    NSBackingStoreType, NSBezelStyle, NSButton, NSColor, NSEvent, NSFont, NSFontWeightBold,
    NSFontWeightMedium, NSFontWeightSemibold, NSLayoutAttribute, NSRunningApplication, NSScreen,
    NSScreenSaverWindowLevel, NSStackView, NSTextAlignment, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowCollectionBehavior,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    NSAttributedString, NSCopying, NSEdgeInsets, NSMutableDictionary, NSObject, NSObjectProtocol,
    NSPoint, NSRect, NSSize, NSString, ns_string,
};
use tracing::{debug, info, warn};

use crate::core::scheduler::BreakPlan;
pub use crate::ui::OverlayAction;

// Standard macOS Escape key virtual keyCode.
const KEYCODE_ESCAPE: u16 = 53;
const ZERO_RECT: NSRect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));

struct OverlayWindowIvars {
    can_skip: Cell<bool>,
    tx: Sender<OverlayAction>,
}

define_class!(
    #[unsafe(super = NSWindow)]
    #[thread_kind = MainThreadOnly]
    #[ivars = OverlayWindowIvars]
    struct SafeEyesOverlayWindow;

    unsafe impl NSObjectProtocol for SafeEyesOverlayWindow {}

    impl SafeEyesOverlayWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if event.keyCode() == KEYCODE_ESCAPE && self.ivars().can_skip.get() {
                let _ = self.ivars().tx.try_send(OverlayAction::SkipBreak);
            }
            // Swallow all key events silently without forwarding to super so macOS never beeps.
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            if self.ivars().can_skip.get() {
                let _ = self.ivars().tx.try_send(OverlayAction::SkipBreak);
            }
        }
    }
);

impl SafeEyesOverlayWindow {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        can_skip: bool,
        tx: Sender<OverlayAction>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(OverlayWindowIvars {
            can_skip: Cell::new(can_skip),
            tx,
        });
        let win: Retained<Self> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        // Critical: prevent double-free when close() + Retained drop both run.
        unsafe { win.setReleasedWhenClosed(false) };
        win
    }
}

struct OverlayButtonIvars {
    tx: Sender<OverlayAction>,
    action: OverlayAction,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = OverlayButtonIvars]
    struct OverlayButtonTarget;

    unsafe impl NSObjectProtocol for OverlayButtonTarget {}

    impl OverlayButtonTarget {
        #[unsafe(method(onClick:))]
        fn on_click(&self, _sender: Option<&AnyObject>) {
            let _ = self.ivars().tx.try_send(self.ivars().action);
        }
    }
);

impl OverlayButtonTarget {
    fn new(mtm: MainThreadMarker, tx: Sender<OverlayAction>, action: OverlayAction) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(OverlayButtonIvars { tx, action });
        unsafe { msg_send![super(this), init] }
    }
}

struct MonitorOverlay {
    window: Retained<SafeEyesOverlayWindow>,
    countdown_label: Retained<NSTextField>,
    _targets: Vec<Retained<OverlayButtonTarget>>,
}

/// Manages one native AppKit fullscreen break overlay window per connected `NSScreen`.
pub struct BreakOverlayManager {
    overlays: Vec<MonitorOverlay>,
    previous_app: Option<Retained<NSRunningApplication>>,
}

impl BreakOverlayManager {
    pub fn new() -> Self {
        Self {
            overlays: Vec::new(),
            previous_app: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        plan: &BreakPlan,
        remaining_seconds: u64,
        skips_used: u32,
        max_skips: u32,
        snooze_minutes: u64,
        action_tx: &Sender<OverlayAction>,
    ) {
        let Some(mtm) = MainThreadMarker::new() else {
            warn!("BreakOverlayManager::show must run on main thread");
            return;
        };

        self.close();

        // Remember the user's frontmost application so focus is restored when the break ends.
        let my_pid = std::process::id() as i32;
        if let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication()
            && front.processIdentifier() != my_pid
        {
            self.previous_app = Some(front);
        }

        let screens = NSScreen::screens(mtm);
        info!(
            screens = screens.count(),
            "opening native macOS break overlay ({}, {}s)",
            plan.kind.label(),
            remaining_seconds
        );

        let app = NSApplication::sharedApplication(mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        if screens.count() == 0 {
            let fallback_frame = NSRect::new(
                objc2_foundation::NSPoint::new(0.0, 0.0),
                objc2_foundation::NSSize::new(1280.0, 800.0),
            );
            let overlay = build_overlay_window(
                mtm,
                fallback_frame,
                plan,
                remaining_seconds,
                skips_used,
                max_skips,
                snooze_minutes,
                action_tx,
            );
            overlay.window.makeKeyAndOrderFront(None);
            self.overlays.push(overlay);
            return;
        }

        for idx in 0..screens.count() {
            let screen = screens.objectAtIndex(idx);
            let overlay = build_overlay_window(
                mtm,
                screen.frame(),
                plan,
                remaining_seconds,
                skips_used,
                max_skips,
                snooze_minutes,
                action_tx,
            );
            if idx == 0 {
                overlay.window.makeKeyAndOrderFront(None);
            } else {
                overlay.window.orderFrontRegardless();
            }
            self.overlays.push(overlay);
        }
    }

    pub fn update_countdown(&self, remaining_seconds: u64) {
        let text = NSString::from_str(&remaining_seconds.to_string());
        for overlay in &self.overlays {
            overlay.countdown_label.setStringValue(&text);
        }
    }

    pub fn close(&mut self) {
        if self.overlays.is_empty() {
            return;
        }
        debug!("closing {} macOS break overlay window(s)", self.overlays.len());
        for overlay in self.overlays.drain(..) {
            overlay.window.orderOut(None);
            overlay.window.close();
        }

        if let Some(prev) = self.previous_app.take()
            && !prev.isTerminated()
        {
            let should_restore = MainThreadMarker::new()
                .map(|mtm| NSApplication::sharedApplication(mtm).keyWindow().is_none())
                .unwrap_or(false);
            if should_restore {
                #[allow(deprecated)]
                prev.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
            }
        }
    }
}

impl Default for BreakOverlayManager {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_overlay_window(
    mtm: MainThreadMarker,
    frame: NSRect,
    plan: &BreakPlan,
    remaining_seconds: u64,
    skips_used: u32,
    max_skips: u32,
    snooze_minutes: u64,
    action_tx: &Sender<OverlayAction>,
) -> MonitorOverlay {
    let can_skip = skips_used < max_skips;
    let window = SafeEyesOverlayWindow::new(mtm, frame, can_skip, action_tx.clone());

    window.setOpaque(false);
    window.setHasShadow(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setLevel(NSScreenSaverWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    window.setFrame_display(frame, true);

    if let Some(appearance) =
        NSAppearance::appearanceNamed(ns_string!("NSAppearanceNameVibrantDark"))
    {
        window.setAppearance(Some(&appearance));
    }

    let Some(content_view) = window.contentView() else {
        let countdown_label = NSTextField::labelWithString(&NSString::from_str(&remaining_seconds.to_string()), mtm);
        return MonitorOverlay {
            window,
            countdown_label,
            _targets: Vec::new(),
        };
    };

    let bounds = content_view.bounds();

    // Frosted blur background layer
    let effect_view = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), bounds);
    effect_view.setMaterial(NSVisualEffectMaterial::HUDWindow);
    effect_view.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    effect_view.setState(NSVisualEffectState::Active);
    effect_view.setTranslatesAutoresizingMaskIntoConstraints(false);
    content_view.addSubview(&effect_view);
    pin_edges(&effect_view, &content_view);

    // Calm dark translucent tint layer matching SafeEyes dark theme
    let tint_view = NSView::initWithFrame(NSView::alloc(mtm), bounds);
    tint_view.setWantsLayer(true);
    tint_view.setTranslatesAutoresizingMaskIntoConstraints(false);
    if let Some(layer) = tint_view.layer() {
        let bg = rgba(11.0 / 255.0, 14.0 / 255.0, 21.0 / 255.0, 0.84);
        layer.setBackgroundColor(Some(&bg.CGColor()));
    }
    content_view.addSubview(&tint_view);
    pin_edges(&tint_view, &content_view);

    let mut targets: Vec<Retained<OverlayButtonTarget>> = Vec::new();

    // Top-right "Lock screen now" pill button
    let lock_btn = make_pill_button(
        mtm,
        "Lock screen now",
        13.0,
        unsafe { NSFontWeightMedium },
        36.0,
        18.0,
        true,
        rgba(1.0, 1.0, 1.0, 0.09),
        rgba(1.0, 1.0, 1.0, 0.16),
        rgba(244.0 / 255.0, 247.0 / 255.0, 251.0 / 255.0, 0.92),
        action_tx,
        OverlayAction::LockScreen,
        &mut targets,
    );
    content_view.addSubview(&lock_btn);
    lock_btn
        .topAnchor()
        .constraintEqualToAnchor_constant(&content_view.topAnchor(), 28.0)
        .setActive(true);
    lock_btn
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&content_view.trailingAnchor(), -32.0)
        .setActive(true);

    // Center hero stack: kind badge + exercise prompt + integer countdown
    let hero = NSStackView::new(mtm);
    hero.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    hero.setAlignment(NSLayoutAttribute::CenterX);
    hero.setSpacing(10.0);
    hero.setTranslatesAutoresizingMaskIntoConstraints(false);

    let badge_container = NSView::initWithFrame(NSView::alloc(mtm), ZERO_RECT);
    badge_container.setWantsLayer(true);
    badge_container.setTranslatesAutoresizingMaskIntoConstraints(false);
    if let Some(layer) = badge_container.layer() {
        layer.setCornerRadius(13.0);
        layer.setBorderWidth(1.0);
        layer.setBackgroundColor(Some(
            &rgba(110.0 / 255.0, 168.0 / 255.0, 254.0 / 255.0, 0.14).CGColor(),
        ));
        layer.setBorderColor(Some(
            &rgba(110.0 / 255.0, 168.0 / 255.0, 254.0 / 255.0, 0.26).CGColor(),
        ));
    }

    let badge_label = NSTextField::labelWithString(
        &NSString::from_str(&plan.kind.label().to_uppercase()),
        mtm,
    );
    badge_label.setTranslatesAutoresizingMaskIntoConstraints(false);
    badge_label.setAlignment(NSTextAlignment::Center);
    badge_label.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe {
        NSFontWeightSemibold
    })));
    badge_label.setTextColor(Some(&rgba(
        158.0 / 255.0,
        197.0 / 255.0,
        254.0 / 255.0,
        1.0,
    )));
    badge_container.addSubview(&badge_label);
    badge_label
        .topAnchor()
        .constraintEqualToAnchor_constant(&badge_container.topAnchor(), 5.0)
        .setActive(true);
    badge_label
        .bottomAnchor()
        .constraintEqualToAnchor_constant(&badge_container.bottomAnchor(), -5.0)
        .setActive(true);
    badge_label
        .leadingAnchor()
        .constraintEqualToAnchor_constant(&badge_container.leadingAnchor(), 14.0)
        .setActive(true);
    badge_label
        .trailingAnchor()
        .constraintEqualToAnchor_constant(&badge_container.trailingAnchor(), -14.0)
        .setActive(true);

    let prompt_label = NSTextField::wrappingLabelWithString(&NSString::from_str(&plan.prompt), mtm);
    prompt_label.setTranslatesAutoresizingMaskIntoConstraints(false);
    prompt_label.setAlignment(NSTextAlignment::Center);
    prompt_label.setFont(Some(&NSFont::systemFontOfSize_weight(30.0, unsafe {
        NSFontWeightSemibold
    })));
    prompt_label.setTextColor(Some(&rgba(
        244.0 / 255.0,
        247.0 / 255.0,
        251.0 / 255.0,
        0.96,
    )));
    prompt_label.setPreferredMaxLayoutWidth((frame.size.width - 96.0).clamp(320.0, 780.0));

    // Display strictly total integer seconds with monospaced digits (tabular-nums).
    let countdown_label =
        NSTextField::labelWithString(&NSString::from_str(&remaining_seconds.to_string()), mtm);
    countdown_label.setTranslatesAutoresizingMaskIntoConstraints(false);
    countdown_label.setAlignment(NSTextAlignment::Center);
    countdown_label.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
        112.0,
        unsafe { NSFontWeightBold },
    )));
    countdown_label.setTextColor(Some(&NSColor::whiteColor()));

    hero.addArrangedSubview(&badge_container);
    hero.addArrangedSubview(&prompt_label);
    hero.addArrangedSubview(&countdown_label);
    hero.setCustomSpacing_afterView(14.0, &badge_container);
    hero.setCustomSpacing_afterView(8.0, &prompt_label);

    content_view.addSubview(&hero);
    hero.centerXAnchor()
        .constraintEqualToAnchor(&content_view.centerXAnchor())
        .setActive(true);
    hero.centerYAnchor()
        .constraintEqualToAnchor(&content_view.centerYAnchor())
        .setActive(true);
    hero.leadingAnchor()
        .constraintGreaterThanOrEqualToAnchor_constant(&content_view.leadingAnchor(), 32.0)
        .setActive(true);
    hero.trailingAnchor()
        .constraintLessThanOrEqualToAnchor_constant(&content_view.trailingAnchor(), -32.0)
        .setActive(true);

    // Bottom action bar pill: Snooze + Skip + "Skipped X/Y breaks"
    let bottom_bar_container = NSView::initWithFrame(NSView::alloc(mtm), ZERO_RECT);
    bottom_bar_container.setWantsLayer(true);
    bottom_bar_container.setTranslatesAutoresizingMaskIntoConstraints(false);
    if let Some(layer) = bottom_bar_container.layer() {
        layer.setCornerRadius(26.0);
        layer.setBorderWidth(1.0);
        layer.setBackgroundColor(Some(&rgba(1.0, 1.0, 1.0, 0.06).CGColor()));
        layer.setBorderColor(Some(&rgba(1.0, 1.0, 1.0, 0.12).CGColor()));
    }

    let bottom_stack = NSStackView::new(mtm);
    bottom_stack.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    bottom_stack.setAlignment(NSLayoutAttribute::CenterY);
    bottom_stack.setSpacing(8.0);
    bottom_stack.setEdgeInsets(NSEdgeInsets {
        top: 8.0,
        left: 10.0,
        bottom: 8.0,
        right: 16.0,
    });
    bottom_stack.setTranslatesAutoresizingMaskIntoConstraints(false);

    let btn_bg = if can_skip {
        rgba(1.0, 1.0, 1.0, 0.12)
    } else {
        rgba(1.0, 1.0, 1.0, 0.04)
    };
    let btn_border = if can_skip {
        rgba(1.0, 1.0, 1.0, 0.16)
    } else {
        rgba(1.0, 1.0, 1.0, 0.07)
    };
    let btn_text = if can_skip {
        rgba(244.0 / 255.0, 247.0 / 255.0, 251.0 / 255.0, 1.0)
    } else {
        rgba(244.0 / 255.0, 247.0 / 255.0, 251.0 / 255.0, 0.32)
    };

    let snooze_btn = make_pill_button(
        mtm,
        &format!("Snooze {snooze_minutes}m"),
        14.0,
        unsafe { NSFontWeightSemibold },
        36.0,
        18.0,
        can_skip,
        btn_bg.clone(),
        btn_border.clone(),
        btn_text.clone(),
        action_tx,
        OverlayAction::SnoozeBreak,
        &mut targets,
    );

    let skip_btn = make_pill_button(
        mtm,
        "Skip",
        14.0,
        unsafe { NSFontWeightSemibold },
        36.0,
        20.0,
        can_skip,
        btn_bg,
        btn_border,
        btn_text,
        action_tx,
        OverlayAction::SkipBreak,
        &mut targets,
    );

    let skip_status = NSTextField::labelWithString(
        &NSString::from_str(&format!("Skipped {skips_used}/{max_skips} breaks")),
        mtm,
    );
    skip_status.setTranslatesAutoresizingMaskIntoConstraints(false);
    skip_status.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, unsafe {
        NSFontWeightMedium
    })));
    skip_status.setTextColor(Some(&rgba(
        244.0 / 255.0,
        247.0 / 255.0,
        251.0 / 255.0,
        0.68,
    )));

    bottom_stack.addArrangedSubview(&snooze_btn);
    bottom_stack.addArrangedSubview(&skip_btn);
    bottom_stack.addArrangedSubview(&skip_status);
    bottom_stack.setCustomSpacing_afterView(12.0, &skip_btn);

    bottom_bar_container.addSubview(&bottom_stack);
    pin_edges(&bottom_stack, &bottom_bar_container);

    content_view.addSubview(&bottom_bar_container);
    bottom_bar_container
        .centerXAnchor()
        .constraintEqualToAnchor(&content_view.centerXAnchor())
        .setActive(true);
    bottom_bar_container
        .bottomAnchor()
        .constraintEqualToAnchor_constant(&content_view.bottomAnchor(), -44.0)
        .setActive(true);

    MonitorOverlay {
        window,
        countdown_label,
        _targets: targets,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_pill_button(
    mtm: MainThreadMarker,
    title: &str,
    font_size: f64,
    weight: f64,
    height: f64,
    horiz_padding: f64,
    enabled: bool,
    bg_color: Retained<NSColor>,
    border_color: Retained<NSColor>,
    text_color: Retained<NSColor>,
    tx: &Sender<OverlayAction>,
    action: OverlayAction,
    targets: &mut Vec<Retained<OverlayButtonTarget>>,
) -> Retained<NSButton> {
    let target = OverlayButtonTarget::new(mtm, tx.clone(), action);
    let btn = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(&target),
            Some(sel!(onClick:)),
            mtm,
        )
    };
    targets.push(target);

    btn.setBordered(false);
    btn.setBezelStyle(NSBezelStyle::Push);
    btn.setEnabled(enabled);
    btn.setWantsLayer(true);
    btn.setTranslatesAutoresizingMaskIntoConstraints(false);

    if let Some(layer) = btn.layer() {
        layer.setCornerRadius(height / 2.0);
        layer.setBorderWidth(1.0);
        layer.setBackgroundColor(Some(&bg_color.CGColor()));
        layer.setBorderColor(Some(&border_color.CGColor()));
    }

    let font = NSFont::systemFontOfSize_weight(font_size, weight);
    let attrs = NSMutableDictionary::<NSString, AnyObject>::new();
    unsafe {
        let fg_key = objc2_app_kit::NSForegroundColorAttributeName;
        let font_key = objc2_app_kit::NSFontAttributeName;
        attrs.setObject_forKey(text_color.as_ref(), ProtocolObject::from_ref(fg_key));
        attrs.setObject_forKey(font.as_ref(), ProtocolObject::from_ref(font_key));
    }
    let dict_copy = attrs.copy();
    let attributed = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(title),
            Some(dict_copy.as_ref()),
        )
    };
    btn.setAttributedTitle(&attributed);

    let intrinsic_width = btn.intrinsicContentSize().width;
    btn.heightAnchor()
        .constraintEqualToConstant(height)
        .setActive(true);
    btn.widthAnchor()
        .constraintGreaterThanOrEqualToConstant(intrinsic_width + horiz_padding * 2.0)
        .setActive(true);

    btn
}

fn pin_edges(child: &NSView, parent: &NSView) {
    child
        .topAnchor()
        .constraintEqualToAnchor(&parent.topAnchor())
        .setActive(true);
    child
        .bottomAnchor()
        .constraintEqualToAnchor(&parent.bottomAnchor())
        .setActive(true);
    child
        .leadingAnchor()
        .constraintEqualToAnchor(&parent.leadingAnchor())
        .setActive(true);
    child
        .trailingAnchor()
        .constraintEqualToAnchor(&parent.trailingAnchor())
        .setActive(true);
}

fn rgba(r: f64, g: f64, b: f64, a: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a)
}
