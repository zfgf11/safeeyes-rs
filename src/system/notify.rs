use crate::core::scheduler::BreakKind;

/// Sends a lightweight pre-break desktop notification in a background thread
/// so the UI main loop is never blocked.
pub fn send_pre_break_notification(kind: BreakKind, seconds_until_break: u64) {
    imp::send_pre_break_notification(kind, seconds_until_break);
}

#[cfg(target_os = "linux")]
mod imp {
    use notify_rust::{Notification, Timeout};
    use tracing::warn;

    use crate::core::scheduler::BreakKind;

    pub fn send_pre_break_notification(kind: BreakKind, seconds_until_break: u64) {
        let summary = match kind {
            BreakKind::Short => "Short break soon",
            BreakKind::Long => "Long break soon",
        };
        let body = format!("Preparing for a break in {seconds_until_break} seconds.");

        let _ = std::thread::Builder::new()
            .name("safeeyes-notify".to_string())
            .spawn(move || {
                let timeout_ms = i32::try_from(seconds_until_break.saturating_mul(1000))
                    .unwrap_or(10_000)
                    .clamp(2_000, 15_000);
                if let Err(err) = Notification::new()
                    .appname("SafeEyes")
                    .summary(summary)
                    .body(&body)
                    .icon("appointment-soon")
                    .timeout(Timeout::Milliseconds(timeout_ms as u32))
                    .show()
                {
                    warn!("failed to display pre-break notification: {err}");
                }
            });
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::process::{Command, Stdio};

    use tracing::warn;

    use crate::core::scheduler::BreakKind;

    pub fn send_pre_break_notification(kind: BreakKind, seconds_until_break: u64) {
        let subtitle = match kind {
            BreakKind::Short => "Short break soon",
            BreakKind::Long => "Long break soon",
        };
        let body = format!("Preparing for a break in {seconds_until_break} seconds.");
        let script = format!(
            "display notification \"{}\" with title \"SafeEyes\" subtitle \"{}\"",
            escape_applescript(&body),
            escape_applescript(subtitle),
        );

        let _ = std::thread::Builder::new()
            .name("safeeyes-notify".to_string())
            .spawn(move || {
                match Command::new("/usr/bin/osascript")
                    .arg("-e")
                    .arg(&script)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                {
                    Ok(status) if status.success() => {}
                    Ok(status) => {
                        warn!("osascript notification exited with status {status}");
                    }
                    Err(err) => {
                        warn!("failed to run osascript pre-break notification: {err}");
                    }
                }
            });
    }

    fn escape_applescript(input: &str) -> String {
        input.replace('\\', "\\\\").replace('"', "\\\"")
    }
}
