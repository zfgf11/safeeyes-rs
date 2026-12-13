use async_channel::Sender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppInhibitEvent {
    Inhibited,
    Uninhibited,
}

pub use imp::AppMonitorHandle;

/// Spawns a monitor for excluded running apps and/or fullscreen frontmost windows.
/// Returns `None` if both `pause_on_fullscreen` is false and `excluded_apps` is empty.
pub fn spawn_app_monitor(
    pause_on_fullscreen: bool,
    excluded_apps: Vec<String>,
    tx: Sender<AppInhibitEvent>,
) -> Option<AppMonitorHandle> {
    imp::spawn_app_monitor(pause_on_fullscreen, excluded_apps, tx)
}

#[cfg(target_os = "linux")]
mod imp {
    use async_channel::Sender;

    use super::AppInhibitEvent;

    #[derive(Debug)]
    pub struct AppMonitorHandle;

    impl AppMonitorHandle {
        pub fn stop(&self) {}
    }

    pub fn spawn_app_monitor(
        _pause_on_fullscreen: bool,
        _excluded_apps: Vec<String>,
        _tx: Sender<AppInhibitEvent>,
    ) -> Option<AppMonitorHandle> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::rc::Rc;

    use async_channel::Sender;
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSScreen, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
        NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidLaunchApplicationNotification,
        NSWorkspaceDidTerminateApplicationNotification,
    };
    use objc2_core_foundation::{
        CFArray, CFDictionary, CFNumber, CFRetained, CFString, CGRect,
    };
    use objc2_foundation::{
        NSNotification, NSObjectProtocol, NSOperationQueue, NSRunLoop, NSRunLoopCommonModes, NSTimer,
    };
    use tracing::debug;

    use super::AppInhibitEvent;

    const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
    const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *const CFArray;
        fn CGRectMakeWithDictionaryRepresentation(
            dict: *const CFDictionary,
            rect: *mut CGRect,
        ) -> bool;
    }

    struct MonitorState {
        pause_on_fullscreen: bool,
        excluded_patterns: Vec<String>,
        tx: Sender<AppInhibitEvent>,
        was_inhibited: Cell<bool>,
    }

    pub struct AppMonitorHandle {
        observers: RefCell<Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>>,
        timer: RefCell<Option<Retained<NSTimer>>>,
    }

    impl AppMonitorHandle {
        pub fn stop(&self) {
            if let Some(timer) = self.timer.borrow_mut().take() {
                timer.invalidate();
            }
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            for obs in self.observers.borrow_mut().drain(..) {
                let obj: &objc2::runtime::AnyObject = obs.as_ref();
                unsafe { center.removeObserver(obj) };
            }
        }
    }

    pub fn spawn_app_monitor(
        pause_on_fullscreen: bool,
        excluded_apps: Vec<String>,
        tx: Sender<AppInhibitEvent>,
    ) -> Option<AppMonitorHandle> {
        let excluded_patterns: Vec<String> = excluded_apps
            .into_iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        if !pause_on_fullscreen && excluded_patterns.is_empty() {
            return None;
        }

        let state = Rc::new(MonitorState {
            pause_on_fullscreen,
            excluded_patterns,
            tx,
            was_inhibited: Cell::new(false),
        });

        evaluate_state(&state);

        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let main_queue = NSOperationQueue::mainQueue();
        let mut observers = Vec::new();

        let notifications = [
            unsafe { NSWorkspaceDidActivateApplicationNotification },
            unsafe { NSWorkspaceDidLaunchApplicationNotification },
            unsafe { NSWorkspaceDidTerminateApplicationNotification },
            unsafe { NSWorkspaceActiveSpaceDidChangeNotification },
        ];

        for notif_name in notifications {
            let st = Rc::clone(&state);
            let block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
                evaluate_state(&st);
            });
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(notif_name),
                    None,
                    Some(&main_queue),
                    &block,
                )
            };
            observers.push(token);
        }

        let timer = if pause_on_fullscreen {
            let st = Rc::clone(&state);
            let block = RcBlock::new(move |_timer: NonNull<NSTimer>| {
                evaluate_state(&st);
            });
            let t = unsafe { NSTimer::timerWithTimeInterval_repeats_block(3.0, true, &block) };
            unsafe {
                NSRunLoop::mainRunLoop().addTimer_forMode(&t, NSRunLoopCommonModes);
            }
            Some(t)
        } else {
            None
        };

        Some(AppMonitorHandle {
            observers: RefCell::new(observers),
            timer: RefCell::new(timer),
        })
    }

    fn evaluate_state(state: &MonitorState) {
        let inhibited = is_excluded_app_running(&state.excluded_patterns)
            || (state.pause_on_fullscreen && is_frontmost_app_fullscreen());

        let prev = state.was_inhibited.replace(inhibited);
        if inhibited != prev {
            debug!("macOS app/fullscreen inhibit changed: {inhibited}");
            let ev = if inhibited {
                AppInhibitEvent::Inhibited
            } else {
                AppInhibitEvent::Uninhibited
            };
            let _ = state.tx.try_send(ev);
        }
    }

    fn is_excluded_app_running(patterns: &[String]) -> bool {
        if patterns.is_empty() {
            return false;
        }
        let my_pid = std::process::id() as i32;
        let running = NSWorkspace::sharedWorkspace().runningApplications();
        for idx in 0..running.count() {
            let app = running.objectAtIndex(idx);
            if app.processIdentifier() == my_pid {
                continue;
            }
            let name = app
                .localizedName()
                .map(|s| s.to_string().to_lowercase())
                .unwrap_or_default();
            let bundle = app
                .bundleIdentifier()
                .map(|s| s.to_string().to_lowercase())
                .unwrap_or_default();
            if patterns
                .iter()
                .any(|p| (!name.is_empty() && name.contains(p)) || (!bundle.is_empty() && bundle.contains(p)))
            {
                return true;
            }
        }
        false
    }

    fn is_frontmost_app_fullscreen() -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return false;
        };
        let front_pid = front.processIdentifier();
        if front_pid == std::process::id() as i32 {
            return false;
        }

        let screens = NSScreen::screens(mtm);
        let mut screen_sizes = Vec::with_capacity(screens.count());
        for i in 0..screens.count() {
            let frame = screens.objectAtIndex(i).frame();
            screen_sizes.push((frame.size.width, frame.size.height));
        }
        if screen_sizes.is_empty() {
            return false;
        }

        unsafe {
            let raw = CGWindowListCopyWindowInfo(
                K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
                0,
            );
            let Some(ptr) = NonNull::new(raw.cast_mut()) else {
                return false;
            };
            let array = CFRetained::from_raw(ptr);

            let key_pid = CFString::from_static_str("kCGWindowOwnerPID");
            let key_layer = CFString::from_static_str("kCGWindowLayer");
            let key_bounds = CFString::from_static_str("kCGWindowBounds");

            let count = array.count();
            for idx in 0..count {
                let item = array.value_at_index(idx);
                if item.is_null() {
                    continue;
                }
                let dict: &CFDictionary = &*item.cast::<CFDictionary>();

                let mut pid_val: *const c_void = std::ptr::null();
                if !dict.value_if_present(key_pid.as_ref() as *const CFString as *const c_void, &mut pid_val)
                    || pid_val.is_null()
                {
                    continue;
                }
                let pid = (*pid_val.cast::<CFNumber>()).as_i64().unwrap_or(-1) as i32;
                if pid != front_pid {
                    continue;
                }

                let mut layer_val: *const c_void = std::ptr::null();
                if !dict.value_if_present(
                    key_layer.as_ref() as *const CFString as *const c_void,
                    &mut layer_val,
                ) || layer_val.is_null()
                {
                    continue;
                }
                let layer = (*layer_val.cast::<CFNumber>()).as_i64().unwrap_or(-1);
                if layer != 0 {
                    continue;
                }

                let mut bounds_val: *const c_void = std::ptr::null();
                if !dict.value_if_present(
                    key_bounds.as_ref() as *const CFString as *const c_void,
                    &mut bounds_val,
                ) || bounds_val.is_null()
                {
                    continue;
                }
                let mut rect = CGRect::default();
                if CGRectMakeWithDictionaryRepresentation(
                    bounds_val.cast::<CFDictionary>(),
                    &mut rect,
                ) && screen_sizes
                    .iter()
                    .any(|&(sw, sh)| rect.size.width >= sw - 1.0 && rect.size.height >= sh - 1.0)
                {
                    return true;
                }
            }
        }
        false
    }
}
