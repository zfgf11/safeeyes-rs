#[cfg(target_os = "linux")]
mod imp {
    use std::path::Path;

    use gtk4::gio;
    use tracing::debug;

    const DEFAULT_START_SOUND: &str = "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga";
    const DEFAULT_END_SOUND: &str = "/usr/share/sounds/freedesktop/stereo/complete.oga";
    const FLATPAK_START_SOUND: &str = "/app/share/safeeyes-rs/sounds/break-start.wav";
    const FLATPAK_END_SOUND: &str = "/app/share/safeeyes-rs/sounds/break-end.wav";

    pub fn play_break_start(enabled: bool, custom_path: Option<&str>) {
        if !enabled {
            return;
        }
        play_sound(
            custom_path,
            &[DEFAULT_START_SOUND, FLATPAK_START_SOUND],
            "message-new-instant",
        );
    }

    pub fn play_break_end(enabled: bool, custom_path: Option<&str>) {
        if !enabled {
            return;
        }
        play_sound(
            custom_path,
            &[DEFAULT_END_SOUND, FLATPAK_END_SOUND],
            "complete",
        );
    }

    fn play_sound(custom_path: Option<&str>, fallback_files: &[&str], canberra_id: &str) {
        if let Some(path) = custom_path
            && !path.is_empty()
            && Path::new(path).exists()
            && spawn_audio_file(path)
        {
            return;
        }

        for file in fallback_files {
            if Path::new(file).exists() && spawn_audio_file(file) {
                return;
            }
        }

        // Fallback to freedesktop sound theme event ID via canberra-gtk-play.
        if spawn_process(&["canberra-gtk-play", "-i", canberra_id]) {
            return;
        }

        debug!("no audio player available to play chime");
    }

    fn spawn_audio_file(path: &str) -> bool {
        spawn_process(&["pw-play", path]) || spawn_process(&["paplay", path])
    }

    fn spawn_process(argv: &[&str]) -> bool {
        let os_args: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
        match gio::Subprocess::newv(
            &os_args,
            gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE,
        ) {
            Ok(proc) => {
                // Reap asynchronously on GLib main context without blocking.
                proc.wait_async(gio::Cancellable::NONE, |_| {});
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use objc2::AnyThread;
    use objc2::rc::Retained;
    use objc2_app_kit::NSSound;
    use objc2_foundation::{NSData, NSString};
    use tracing::debug;

    const START_WAV: &[u8] = include_bytes!("../../assets/sounds/break-start.wav");
    const END_WAV: &[u8] = include_bytes!("../../assets/sounds/break-end.wav");

    thread_local! {
        // Keep the active NSSound retained until the next chime so ARC does not
        // drop it before asynchronous playback finishes.
        static ACTIVE_SOUND: RefCell<Option<Retained<NSSound>>> = const { RefCell::new(None) };
    }

    pub fn play_break_start(enabled: bool, custom_path: Option<&str>) {
        if !enabled {
            return;
        }
        play_sound(custom_path, START_WAV);
    }

    pub fn play_break_end(enabled: bool, custom_path: Option<&str>) {
        if !enabled {
            return;
        }
        play_sound(custom_path, END_WAV);
    }

    fn play_sound(custom_path: Option<&str>, embedded_wav: &[u8]) {
        if let Some(path) = custom_path
            && !path.is_empty()
            && Path::new(path).exists()
        {
            let ns_path = NSString::from_str(path);
            if let Some(sound) =
                NSSound::initWithContentsOfFile_byReference(NSSound::alloc(), &ns_path, true)
                && sound.play()
            {
                ACTIVE_SOUND.with(|slot| *slot.borrow_mut() = Some(sound));
                return;
            }
            if spawn_afplay(path) {
                return;
            }
        }

        let data = NSData::with_bytes(embedded_wav);
        if let Some(sound) = NSSound::initWithData(NSSound::alloc(), &data)
            && sound.play()
        {
            ACTIVE_SOUND.with(|slot| *slot.borrow_mut() = Some(sound));
            return;
        }

        debug!("failed to play macOS chime via NSSound");
    }

    fn spawn_afplay(path: &str) -> bool {
        let path_owned = path.to_string();
        std::thread::Builder::new()
            .name("safeeyes-afplay".to_string())
            .spawn(move || {
                let _ = Command::new("/usr/bin/afplay")
                    .arg(&path_owned)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            })
            .is_ok()
    }
}

/// Plays the break-start chime asynchronously if sound is enabled.
pub fn play_break_start(enabled: bool, custom_path: Option<&str>) {
    imp::play_break_start(enabled, custom_path);
}

/// Plays the break-end chime asynchronously if sound is enabled.
pub fn play_break_end(enabled: bool, custom_path: Option<&str>) {
    imp::play_break_end(enabled, custom_path);
}
