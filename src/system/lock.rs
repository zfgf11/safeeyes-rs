use tracing::error;

/// Locks the user's screen on a background thread without blocking the UI main loop.
pub fn lock_screen_async() {
    std::thread::Builder::new()
        .name("safeeyes-lock".to_string())
        .spawn(|| {
            if let Err(err) = lock_screen_blocking() {
                error!("failed to lock screen: {err}");
            }
        })
        .ok();
}

pub fn lock_screen_blocking() -> Result<(), String> {
    imp::lock_screen_blocking()
}

#[cfg(target_os = "linux")]
mod imp {
    use tracing::{debug, warn};
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::OwnedObjectPath;

    pub fn lock_screen_blocking() -> Result<(), String> {
        if try_freedesktop_screensaver().is_ok() {
            debug!("locked screen via org.freedesktop.ScreenSaver");
            return Ok(());
        }

        if try_login1_lock().is_ok() {
            debug!("locked screen via org.freedesktop.login1");
            return Ok(());
        }

        Err("neither org.freedesktop.ScreenSaver nor org.freedesktop.login1 succeeded".to_string())
    }

    fn try_freedesktop_screensaver() -> zbus::Result<()> {
        let conn = Connection::session()?;
        for path in ["/org/freedesktop/ScreenSaver", "/ScreenSaver"] {
            let proxy = Proxy::new(
                &conn,
                "org.freedesktop.ScreenSaver",
                path,
                "org.freedesktop.ScreenSaver",
            )?;
            match proxy.call_method("Lock", &()) {
                Ok(_) => return Ok(()),
                Err(err) => {
                    warn!("ScreenSaver.Lock at {path} failed: {err}");
                }
            }
        }
        Err(zbus::Error::Failure(
            "ScreenSaver.Lock failed on known paths".to_string(),
        ))
    }

    fn try_login1_lock() -> zbus::Result<()> {
        let conn = Connection::system()?;
        let manager = Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )?;

        if let Ok(session_id) = std::env::var("XDG_SESSION_ID")
            && !session_id.is_empty()
            && manager
                .call_method("LockSession", &(session_id.as_str(),))
                .is_ok()
        {
            return Ok(());
        }

        let pid = std::process::id();
        let session_path: OwnedObjectPath = manager.call("GetSessionByPID", &(pid,))?;
        let session_proxy = Proxy::new(
            &conn,
            "org.freedesktop.login1",
            session_path.as_str(),
            "org.freedesktop.login1.Session",
        )?;
        let session_id: String = session_proxy.get_property("Id")?;
        manager.call_method("LockSession", &(session_id.as_str(),))?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::process::Command;

    use tracing::{debug, warn};

    pub fn lock_screen_blocking() -> Result<(), String> {
        if try_sac_lock_screen_immediate() {
            debug!("locked screen via login.framework SACLockScreenImmediate");
            return Ok(());
        }

        warn!("SACLockScreenImmediate unavailable, falling back to pmset displaysleepnow");
        let status = Command::new("/usr/bin/pmset")
            .arg("displaysleepnow")
            .status()
            .map_err(|e| format!("failed to run pmset displaysleepnow: {e}"))?;

        if status.success() {
            Ok(())
        } else {
            Err(format!("pmset displaysleepnow exited with status {status}"))
        }
    }

    fn try_sac_lock_screen_immediate() -> bool {
        const LOGIN_FW_PATH: &std::ffi::CStr =
            c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
        const SYMBOL_NAME: &std::ffi::CStr = c"SACLockScreenImmediate";

        unsafe {
            let handle = libc::dlopen(LOGIN_FW_PATH.as_ptr(), libc::RTLD_LAZY);
            if handle.is_null() {
                return false;
            }
            let sym = libc::dlsym(handle, SYMBOL_NAME.as_ptr());
            if sym.is_null() {
                libc::dlclose(handle);
                return false;
            }
            let lock_fn: unsafe extern "C" fn() -> i32 = std::mem::transmute(sym);
            let _ = lock_fn();
            // Keep framework handle open or close cleanly after call completes.
            libc::dlclose(handle);
            true
        }
    }
}
