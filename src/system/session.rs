use async_channel::Sender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent {
    ScreenLocked,
    ScreenUnlocked,
    Sleeping,
    WokeUp,
}

/// Starts event-driven listeners for screen lock/unlock and system sleep/wake.
pub fn spawn_session_monitors(tx: Sender<SessionEvent>) {
    imp::spawn_session_monitors(tx);
}

#[cfg(target_os = "linux")]
mod imp {
    use async_channel::Sender;
    use tracing::{debug, info, warn};
    use zbus::MatchRule;
    use zbus::blocking::{Connection, MessageIterator, Proxy};
    use zbus::zvariant::OwnedObjectPath;

    use super::SessionEvent;

    pub fn spawn_session_monitors(tx: Sender<SessionEvent>) {
        let tx_ss = tx.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("safeeyes-dbus-ss".to_string())
            .spawn(move || {
                if let Err(e) = watch_screensaver_signals(&tx_ss) {
                    warn!("ScreenSaver D-Bus monitor stopped: {e}");
                }
            })
        {
            warn!("could not spawn ScreenSaver monitor thread: {err}");
        }

        if let Err(err) = std::thread::Builder::new()
            .name("safeeyes-dbus-login1".to_string())
            .spawn(move || {
                if let Err(e) = watch_login1_signals(&tx) {
                    warn!("login1 D-Bus monitor stopped: {e}");
                }
            })
        {
            warn!("could not spawn login1 monitor thread: {err}");
        }
    }

    fn watch_screensaver_signals(tx: &Sender<SessionEvent>) -> zbus::Result<()> {
        let conn = Connection::session()?;
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.ScreenSaver")?
            .member("ActiveChanged")?
            .build();
        let iter = MessageIterator::for_match_rule(rule, &conn, None)?;
        info!("listening for org.freedesktop.ScreenSaver.ActiveChanged signals");

        for msg_res in iter {
            let msg = match msg_res {
                Ok(m) => m,
                Err(err) => {
                    warn!("D-Bus ScreenSaver signal error: {err}");
                    continue;
                }
            };
            if let Ok(active) = msg.body().deserialize::<bool>() {
                let ev = if active {
                    SessionEvent::ScreenLocked
                } else {
                    SessionEvent::ScreenUnlocked
                };
                debug!("ScreenSaver ActiveChanged={active}");
                if tx.send_blocking(ev).is_err() {
                    break;
                }
            }
        }
        Ok(())
    }

    fn watch_login1_signals(tx: &Sender<SessionEvent>) -> zbus::Result<()> {
        let conn = Connection::system()?;

        let sleep_rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.login1")?
            .interface("org.freedesktop.login1.Manager")?
            .member("PrepareForSleep")?
            .build();

        let session_path = resolve_current_session_path(&conn);

        let dbus_proxy = zbus::blocking::fdo::DBusProxy::new(&conn)?;
        dbus_proxy.add_match_rule(sleep_rule)?;

        if let Some(ref path) = session_path {
            let lock_rule = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender("org.freedesktop.login1")?
                .path(path.as_str())?
                .interface("org.freedesktop.login1.Session")?
                .member("Lock")?
                .build();
            let unlock_rule = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender("org.freedesktop.login1")?
                .path(path.as_str())?
                .interface("org.freedesktop.login1.Session")?
                .member("Unlock")?
                .build();
            let _ = dbus_proxy.add_match_rule(lock_rule);
            let _ = dbus_proxy.add_match_rule(unlock_rule);
            info!("listening for login1 Session Lock/Unlock on {}", path.as_str());
        }

        let iter = MessageIterator::from(&conn);
        for msg_res in iter {
            let msg = match msg_res {
                Ok(m) => m,
                Err(err) => {
                    warn!("login1 D-Bus signal error: {err}");
                    continue;
                }
            };
            let header = msg.header();
            let Some(iface) = header.interface() else {
                continue;
            };
            let Some(member) = header.member() else {
                continue;
            };

            if iface.as_str() == "org.freedesktop.login1.Manager"
                && member.as_str() == "PrepareForSleep"
                && let Ok(going_to_sleep) = msg.body().deserialize::<bool>()
            {
                let ev = if going_to_sleep {
                    SessionEvent::Sleeping
                } else {
                    SessionEvent::WokeUp
                };
                debug!("login1 PrepareForSleep={going_to_sleep}");
                if tx.send_blocking(ev).is_err() {
                    break;
                }
            } else if iface.as_str() == "org.freedesktop.login1.Session" {
                let ev = match member.as_str() {
                    "Lock" => Some(SessionEvent::ScreenLocked),
                    "Unlock" => Some(SessionEvent::ScreenUnlocked),
                    _ => None,
                };
                if let Some(ev) = ev {
                    debug!("login1 Session {member}");
                    if tx.send_blocking(ev).is_err() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn resolve_current_session_path(conn: &Connection) -> Option<OwnedObjectPath> {
        let manager = Proxy::new(
            conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .ok()?;

        if let Ok(session_id) = std::env::var("XDG_SESSION_ID")
            && !session_id.is_empty()
            && let Ok(path) = manager.call::<_, _, OwnedObjectPath>("GetSession", &(session_id.as_str(),))
        {
            return Some(path);
        }

        manager
            .call::<_, _, OwnedObjectPath>("GetSessionByPID", &(std::process::id(),))
            .ok()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use async_channel::Sender;
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
    };
    use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString};
    use objc2_foundation::{
        NSDistributedNotificationCenter, NSNotification, NSObjectProtocol, NSOperationQueue,
        ns_string,
    };
    use tracing::{debug, info};

    use super::SessionEvent;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *const CFDictionary;
    }

    thread_local! {
        // Keep notification observer tokens retained for the process lifetime.
        static SESSION_OBSERVERS: RefCell<Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>> =
            const { RefCell::new(Vec::new()) };
    }

    pub fn is_screen_currently_locked() -> bool {
        unsafe {
            let raw = CGSessionCopyCurrentDictionary();
            let Some(ptr) = NonNull::new(raw.cast_mut()) else {
                return false;
            };
            let dict = CFRetained::from_raw(ptr);
            let key = CFString::from_static_str("CGSSessionScreenIsLocked");
            let mut val: *const c_void = std::ptr::null();
            if dict.value_if_present(key.as_ref() as *const CFString as *const c_void, &mut val)
                && !val.is_null()
            {
                let bool_ref: &CFBoolean = &*val.cast::<CFBoolean>();
                return bool_ref.as_bool();
            }
            false
        }
    }

    pub fn spawn_session_monitors(tx: Sender<SessionEvent>) {
        let mut observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> = Vec::new();
        let main_queue = NSOperationQueue::mainQueue();

        let dist_center = NSDistributedNotificationCenter::defaultCenter();
        {
            let tx_lock = tx.clone();
            let block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
                debug!("macOS distributed notification: screen locked");
                let _ = tx_lock.try_send(SessionEvent::ScreenLocked);
            });
            let token = unsafe {
                dist_center.addObserverForName_object_queue_usingBlock(
                    Some(ns_string!("com.apple.screenIsLocked")),
                    None,
                    Some(&main_queue),
                    &block,
                )
            };
            observers.push(token);
        }
        {
            let tx_unlock = tx.clone();
            let block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
                debug!("macOS distributed notification: screen unlocked");
                let _ = tx_unlock.try_send(SessionEvent::ScreenUnlocked);
            });
            let token = unsafe {
                dist_center.addObserverForName_object_queue_usingBlock(
                    Some(ns_string!("com.apple.screenIsUnlocked")),
                    None,
                    Some(&main_queue),
                    &block,
                )
            };
            observers.push(token);
        }

        let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
        {
            let tx_sleep = tx.clone();
            let block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
                debug!("NSWorkspaceWillSleepNotification");
                let _ = tx_sleep.try_send(SessionEvent::Sleeping);
            });
            let token = unsafe {
                ws_center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceWillSleepNotification),
                    None,
                    Some(&main_queue),
                    &block,
                )
            };
            observers.push(token);
        }
        {
            let tx_wake = tx;
            let block = RcBlock::new(move |_notif: NonNull<NSNotification>| {
                if is_screen_currently_locked() {
                    debug!("NSWorkspaceDidWakeNotification while screen locked; keeping paused");
                } else {
                    debug!("NSWorkspaceDidWakeNotification");
                    let _ = tx_wake.try_send(SessionEvent::WokeUp);
                }
            });
            let token = unsafe {
                ws_center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceDidWakeNotification),
                    None,
                    Some(&main_queue),
                    &block,
                )
            };
            observers.push(token);
        }

        SESSION_OBSERVERS.with(|slot| {
            slot.borrow_mut().extend(observers);
        });
        info!("macOS screen lock/unlock and sleep/wake monitors registered");
    }
}
