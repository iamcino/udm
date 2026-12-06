//! Shadow self-relocation for the browser bridge (installer/host
//! package unit 1; Mel research design as amended by the Jax rebuttal).
//!
//! The browser holds the host process it spawned - and with it the exe
//! file - for as long as its native-messaging port lives. If that exe
//! is the registered payload inside the install dir, every uninstall,
//! reinstall, and in-app update fights a locked file. So a browser
//! launch never serves from the install dir: the registered exe copies
//! itself into `<temp>\udm-host\udm-host-<hash12>.exe` (content
//! addressed by its own SHA-256), spawns that copy as the shadow with
//! the browser's stdio inherited, waits until the shadow proves it can
//! serve (the readiness line on the shadow's stderr), and exits. The
//! browser's lock lands on the temp copy; the payload stays unlocked,
//! and the next launch after an update shadows the new build under its
//! new hash while stale copies are swept opportunistically.
//!
//! Failure is loud, never silent (Jax P0/P1): if the shadow cannot be
//! spawned (job breakaway denied, AppLocker/WDAC policy, temp not
//! writable) or does not signal readiness in time, the caller surfaces
//! one HOST_START_FAILED frame on stdout and exits non-zero instead of
//! leaving the browser with a dead pipe.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Internal flag appended to the shadow child's arguments. Stripped by
/// `main` before classification; never part of the public CLI surface.
pub const SHADOW_FLAG: &str = "--shadow-child";

/// The line the shadow child writes to stderr once it is about to
/// serve the bridge. The parent reads the child's stderr only until
/// this line arrives; bridge mode never writes to stderr afterwards.
pub const READY_LINE: &str = "UDM-HOST-READY";

/// How long the parent waits for the shadow's readiness line. Process
/// start plus AV scanning is normally far under a second; five
/// seconds of silence means the child is wedged or policy-blocked.
pub const READY_TIMEOUT: Duration = Duration::from_secs(5);

/// First 12 hex chars of the SHA-256 of `bytes`: the content address
/// of a shadow copy.
pub fn hash12(bytes: &[u8]) -> String {
    sha256_hex(bytes)[..12].to_string()
}

/// Full lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest.iter() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// The shadow file name for a content hash.
pub fn shadow_file_name(hash12: &str) -> String {
    format!("udm-host-{hash12}.exe")
}

/// The shadow directory under a temp root.
pub fn shadow_dir(temp: &Path) -> PathBuf {
    temp.join("udm-host")
}

/// Extract the content hash from a shadow file name, when it has one.
pub fn hash_from_shadow_name(name: &str) -> Option<&str> {
    let hash = name.strip_prefix("udm-host-")?.strip_suffix(".exe")?;
    if hash.len() == 12
        && hash
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        Some(hash)
    } else {
        None
    }
}

/// True when `exe` is a shadow copy living in the shadow dir under
/// `temp`. A process already running from the shadow never re-shadows.
pub fn is_shadow_exe(exe: &Path, temp: &Path) -> bool {
    let Some(name) = exe.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    exe.parent() == Some(shadow_dir(temp).as_path()) && hash_from_shadow_name(name).is_some()
}

/// Child-side self-path sanity (Jax P2): when this process runs from a
/// shadow-named file, its bytes must still hash to the name's content
/// address. A mismatch means the file was replaced under the running
/// image; exiting lets the browser relaunch the registered exe and
/// re-shadow cleanly. An unreadable file stays sane: the image is in
/// memory and serving, and a filesystem hiccup must not kill it.
/// Non-shadow paths are always sane.
pub fn self_path_sane(exe: &Path) -> bool {
    let Some(name) = exe.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    let Some(want) = hash_from_shadow_name(name) else {
        return true;
    };
    match std::fs::read(exe) {
        Ok(bytes) => hash12(&bytes) == want,
        Err(_) => true,
    }
}

/// Remove stale shadow copies (any parseable `udm-host-<hash>.exe`
/// other than `keep`). Best-effort: a copy a live browser still runs
/// is locked on Windows and simply stays for the next sweep. Returns
/// how many files were removed.
pub fn sweep_stale(dir: &Path, keep: &str) -> usize {
    let mut removed = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name != keep && hash_from_shadow_name(name).is_some() {
            if std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Ensure the shadow copy of `bytes` exists in `dir`; returns its
/// path. The copy lands through a pid-unique temp name renamed into
/// place, so concurrent browser launches cannot tear each other's
/// copy; a racer that loses the rename still finds the winner's file.
pub fn ensure_shadow(bytes: &[u8], dir: &Path, hash12: &str) -> io::Result<PathBuf> {
    let target = dir.join(shadow_file_name(hash12));
    if target.exists() {
        return Ok(target);
    }
    let tmp = dir.join(format!("udm-host-{hash12}.tmp.{}.exe", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        if !target.exists() {
            return Err(e);
        }
    }
    Ok(target)
}

/// Parent-side handover (Windows): shadow this process's exe, spawn
/// the shadow with the browser's stdio, and wait for its readiness
/// line. `Ok(true)` = the shadow is serving and the caller exits.
/// `Ok(false)` = already running from the shadow; serve in place.
/// `Err(detail)` = start failure; the caller surfaces
/// HOST_START_FAILED with the detail.
#[cfg(windows)]
pub fn hand_over_to_shadow(args: &[String]) -> Result<bool, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot resolve the host's own path: {e}"))?;
    let temp = std::env::temp_dir();
    if is_shadow_exe(&exe, &temp) {
        return Ok(false);
    }
    let bytes =
        std::fs::read(&exe).map_err(|e| format!("cannot read the host exe for shadowing: {e}"))?;
    let hash = hash12(&bytes);
    let dir = shadow_dir(&temp);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create the shadow directory: {e}"))?;
    sweep_stale(&dir, &shadow_file_name(&hash));
    let shadow_exe = ensure_shadow(&bytes, &dir, &hash)
        .map_err(|e| format!("cannot stage the shadow host copy: {e}"))?;
    let mut child_args: Vec<String> = args.to_vec();
    child_args.push(SHADOW_FLAG.to_string());
    let mut child = spawn::spawn_shadow(&shadow_exe, &child_args)
        .map_err(|e| format!("cannot start the shadow host: {e}"))?;
    spawn::await_ready(&mut child)?;
    Ok(true)
}

/// Non-Windows builds (development only; UDM ships for Windows) serve
/// in place: there is no browser job or file-lock pressure to escape.
#[cfg(not(windows))]
pub fn hand_over_to_shadow(_args: &[String]) -> Result<bool, String> {
    Ok(false)
}

#[cfg(windows)]
mod spawn {
    use super::READY_TIMEOUT;
    use std::io::{BufRead, BufReader};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Jax P1: escape the browser's job object so its kill-on-close
    // cannot terminate the shadow mid-session. A job that forbids
    // breakaway fails the spawn outright; the caller surfaces that as
    // HOST_START_FAILED rather than silently serving inside the job.
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

    pub fn spawn_shadow(shadow_exe: &std::path::Path, args: &[String]) -> std::io::Result<Child> {
        Command::new(shadow_exe)
            .args(args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
    }

    /// Wait for the child's readiness line on its stderr. EOF before
    /// the line means the child died during startup; the timeout
    /// means it wedged. Either way the child is killed and the
    /// failure is reported, never waited out.
    pub fn await_ready(child: &mut Child) -> Result<(), String> {
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "shadow stderr was not piped".to_string())?;
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if tx.send(line.trim_end().to_string()).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let deadline = std::time::Instant::now() + READY_TIMEOUT;
        loop {
            let Some(remain) = deadline.checked_duration_since(std::time::Instant::now()) else {
                let _ = child.kill();
                return Err(format!(
                    "shadow host did not signal readiness within {}s",
                    READY_TIMEOUT.as_secs()
                ));
            };
            match rx.recv_timeout(remain.min(Duration::from_millis(250))) {
                Ok(line) if line == super::READY_LINE => return Ok(()),
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = child.kill();
                    return Err("shadow host exited before signalling readiness".to_string());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_match_known_vectors() {
        // SHA-256 of the empty input and of "abc" (FIPS 180-4 examples).
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(hash12(b"abc"), "ba7816bf8f01");
        assert_eq!(
            shadow_file_name("ba7816bf8f01"),
            "udm-host-ba7816bf8f01.exe"
        );
    }

    #[test]
    fn shadow_name_parsing_is_strict() {
        assert_eq!(
            hash_from_shadow_name("udm-host-ba7816bf8f01.exe"),
            Some("ba7816bf8f01")
        );
        assert_eq!(hash_from_shadow_name("udm-host-BA7816BF8F01.exe"), None);
        assert_eq!(hash_from_shadow_name("udm-host-ba7816bf8f0.exe"), None);
        assert_eq!(hash_from_shadow_name("udm-host.exe"), None);
        assert_eq!(hash_from_shadow_name("other-ba7816bf8f01.exe"), None);
    }

    #[test]
    fn shadow_exe_detection_needs_dir_and_name() {
        let temp = Path::new(r"C:\Temp");
        let exe = shadow_dir(temp).join("udm-host-ba7816bf8f01.exe");
        assert!(is_shadow_exe(&exe, temp));
        let elsewhere = Path::new(r"C:\udm").join("udm-host-ba7816bf8f01.exe");
        assert!(!is_shadow_exe(&elsewhere, temp));
        let plain = shadow_dir(temp).join("udm-host.exe");
        assert!(!is_shadow_exe(&plain, temp));
    }

    #[test]
    fn ensure_and_sweep_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let keep = ensure_shadow(b"abc", dir.path(), "ba7816bf8f01").unwrap();
        assert!(keep.exists());
        // Second call is a no-op hit, not a rewrite.
        let again = ensure_shadow(b"abc", dir.path(), "ba7816bf8f01").unwrap();
        assert_eq!(keep, again);
        let stale = dir.path().join("udm-host-001122334455.exe");
        std::fs::write(&stale, b"old").unwrap();
        let unrelated = dir.path().join("notes.txt");
        std::fs::write(&unrelated, b"keep me").unwrap();
        assert_eq!(sweep_stale(dir.path(), "udm-host-ba7816bf8f01.exe"), 1);
        assert!(keep.exists());
        assert!(!stale.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn self_path_sanity_checks_content_against_name() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("udm-host-ba7816bf8f01.exe");
        std::fs::write(&good, b"abc").unwrap();
        assert!(self_path_sane(&good));
        let bad = dir.path().join("udm-host-001122334455.exe");
        std::fs::write(&bad, b"abc").unwrap();
        assert!(!self_path_sane(&bad));
        let plain = dir.path().join("udm-host.exe");
        std::fs::write(&plain, b"abc").unwrap();
        assert!(self_path_sane(&plain));
    }
}
