//! Privilege-free filesystem locations.
//!
//! udm never needs administrator rights. Everything it writes lives either
//!
//! * next to the executable (**portable mode**), or
//! * under `%LOCALAPPDATA%\UDM` on Windows 11 (a directory the logged-in
//!   user always owns), `$XDG_DATA_HOME/udm` on Linux,
//!   `~/Library/Application Support/udm` on macOS.
//!
//! There are no registry writes, no services, no scheduled tasks and no
//! machine-wide directories.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::error::{Error, Result};

/// Marker file: if it sits next to the executable, udm runs in portable mode.
pub const PORTABLE_MARKER: &str = "udm.portable";

/// File in the data root marking a quit-for-installer in progress
/// (installer/host package unit 2). The GUI writes it when the pipe's
/// `quit` op fires and clears it after the shutdown flush completes;
/// a marker still present at the next start means the shutdown was
/// interrupted (force-kill or crash) and the exit was dirty.
pub const QUIT_DIRTY_MARKER: &str = "udm.dirty";

/// Infix marking a file deferred for deletion by the installer's
/// rename-aside step (SafeDeleteOrDefer, installer/host package
/// unit 3): `<name>.udm-old.<unique>`. The app sweeps files carrying
/// this infix from the data root and the exe dir at startup.
pub const OLD_FILE_INFIX: &str = ".udm-old.";

/// File in the data root listing paths the installer could not remove
/// (per-user scope has no reboot-deletion primitive): a JSON array of
/// path strings, written by the installer (unit 3), consumed by the
/// app at startup (unit 2).
pub const PENDING_CLEANUP_NAME: &str = "pending-cleanup.json";

/// Where the quit-for-installer dirty marker lives.
pub fn dirty_marker_path(paths: &Paths) -> PathBuf {
    paths.root.join(QUIT_DIRTY_MARKER)
}

/// Record that a quit-for-installer has begun. Best-effort by design:
/// callers log and continue - the marker is a recovery signal, not a
/// lock, and a failed write must never block the shutdown itself.
pub fn mark_dirty(paths: &Paths) -> std::io::Result<()> {
    std::fs::write(dirty_marker_path(paths), "quit-for-installer in progress\n")
}

/// Clear the dirty marker. Returns whether one was present.
pub fn clear_dirty(paths: &Paths) -> bool {
    let path = dirty_marker_path(paths);
    if path.exists() {
        let _ = std::fs::remove_file(&path);
        true
    } else {
        false
    }
}

/// Whether a quit-for-installer was left incomplete.
pub fn dirty_pending(paths: &Paths) -> bool {
    dirty_marker_path(paths).exists()
}

/// Outcome of a deferred-file sweep: what was deleted and what had to
/// be kept (still locked, or not a plain file) for a later attempt.
#[derive(Debug, Default)]
pub struct SweepReport {
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
}

impl SweepReport {
    pub fn extend(&mut self, other: SweepReport) {
        self.removed.extend(other.removed);
        self.kept.extend(other.kept);
    }
}

/// Delete every `*.udm-old.*` file directly inside `dir` (the rename-
/// aside leftovers of SafeDeleteOrDefer). Non-recursive; a missing
/// directory is an empty report, not an error.
pub fn sweep_old_files(dir: &Path) -> SweepReport {
    let mut report = SweepReport::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return report;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_old = entry
            .file_name()
            .to_str()
            .map(|name| name.contains(OLD_FILE_INFIX))
            .unwrap_or(false);
        if !is_old || !path.is_file() {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => report.removed.push(path),
            Err(_) => report.kept.push(path),
        }
    }
    report
}

/// Consume the installer's pending-cleanup list: delete each listed
/// file (best effort), then remove the list itself. A missing or
/// malformed list is an empty report; a malformed list is left in
/// place for diagnosis.
pub fn apply_pending_cleanup(paths: &Paths) -> SweepReport {
    let mut report = SweepReport::default();
    let list_path = paths.root.join(PENDING_CLEANUP_NAME);
    let Ok(text) = std::fs::read_to_string(&list_path) else {
        return report;
    };
    let Ok(list) = serde_json::from_str::<Vec<String>>(&text) else {
        return report;
    };
    for item in list {
        let path = PathBuf::from(item);
        if path.is_file() {
            match std::fs::remove_file(&path) {
                Ok(()) => report.removed.push(path),
                Err(_) => report.kept.push(path),
            }
        }
    }
    let _ = std::fs::remove_file(&list_path);
    report
}

/// Caps marker (0.5.0 branding). New portable installs write this name;
/// the lowercase marker stays accepted (0.4.0 bridge zips carry it).
pub const PORTABLE_MARKER_CAPS: &str = "UDM.portable";

/// Pre-rename marker (quget 0.1.0). Still honoured so portable folders created
/// before the UDM rename keep their mode - and their data - after upgrading.
pub const LEGACY_PORTABLE_MARKER: &str = "quget.portable";
/// Pre-rename environment names, accepted as fallbacks.
pub const LEGACY_PORTABLE_ENV: &str = "QUGET_PORTABLE";
pub const LEGACY_DATA_DIR_ENV: &str = "QUGET_DATA_DIR";
pub const LEGACY_DOWNLOAD_DIR_ENV: &str = "QUGET_DOWNLOAD_DIR";
/// Pre-rename database file name; migrated in place on first start.
pub const LEGACY_DB_FILENAME: &str = "quget.redb";

/// Environment override: `UDM_PORTABLE=1` forces portable mode, `=0` forces
/// the per-user data directory.
pub const PORTABLE_ENV: &str = "UDM_PORTABLE";

/// Environment override for the data directory (`UDM_DATA_DIR`).
pub const DATA_DIR_ENV: &str = "UDM_DATA_DIR";

/// Resolved filesystem locations for this installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// Directory holding every file udm owns.
    pub root: PathBuf,
    /// The redb database (all tasks, segments, settings, Alt-Svc cache).
    pub db_file: PathBuf,
    /// Plain-text log file (local only, never uploaded).
    pub log_file: PathBuf,
    /// Scratch directory for imports/exports.
    pub temp_dir: PathBuf,
    /// Where new downloads go unless the user picks another folder.
    pub default_download_dir: PathBuf,
    /// `true` when running from a user-writable folder with the portable marker.
    pub portable: bool,
    /// Directory of the running executable (if it could be determined).
    pub exe_dir: Option<PathBuf>,
}

impl Paths {
    /// Discover locations without creating anything.
    pub fn discover() -> Result<Paths> {
        let exe_dir = current_exe_dir();
        let mut portable = detect_portable(exe_dir.as_deref());
        if portable {
            // Startup heal (0.5.3): undo an in-app update that
            // flipped a setup-style install to portable mode. Runs
            // before any store is opened on either root.
            portable = heal_if_flipped(exe_dir.as_deref());
        }

        let root = if let Some(dir) = env_or_legacy(DATA_DIR_ENV, LEGACY_DATA_DIR_ENV) {
            if dir.trim().is_empty() {
                return Err(Error::Other(format!("{DATA_DIR_ENV} is set but empty")));
            }
            PathBuf::from(dir)
        } else if portable {
            match exe_dir.as_ref() {
                Some(dir) => dir.join("data"),
                None => per_user_data_root()?,
            }
        } else {
            per_user_data_root()?
        };

        let default_download_dir = env_or_legacy("UDM_DOWNLOAD_DIR", LEGACY_DOWNLOAD_DIR_ENV)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(system_download_dir);

        Ok(Paths {
            db_file: migrate_legacy_db(&root),
            log_file: root.join("logs").join("udm.log"),
            temp_dir: root.join("tmp"),
            default_download_dir,
            portable,
            exe_dir,
            root,
        })
    }

    /// Create `root`, `logs` and `tmp`. Fails with a readable error if the
    /// location is not writable (e.g. someone put udm in `C:\Program Files`
    /// without the portable marker and without admin rights).
    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            &self.root,
            &self.temp_dir,
            self.log_file.parent().unwrap_or(&self.root),
        ] {
            fs::create_dir_all(dir).map_err(|e| Error::IoPath {
                path: dunce::simplified(dir).to_path_buf(),
                source: e,
            })?;
        }
        Ok(())
    }

    /// Human-readable summary for `udm-cli doctor` and the About view.
    pub fn describe(&self) -> String {
        let text = format!(
            "mode:        {}\n\
             data dir:    {}\n\
             database:    {}\n\
             log file:    {}\n\
             downloads:   {}\n\
             exe dir:     {}",
            if self.portable {
                "portable"
            } else {
                "per-user"
            },
            display(&self.root),
            display(&self.db_file),
            display(&self.log_file),
            display(&self.default_download_dir),
            self.exe_dir
                .as_ref()
                .map(|p| display(p))
                .unwrap_or_else(|| "<unknown>".to_string()),
        );
        match heal_notice() {
            Some(notice) => format!("{text}\nnotice:      {}", notice.to_line()),
            None => text,
        }
    }
}

/// `\\?\C:\foo` -> `C:\foo` for display purposes.
pub fn display(path: &Path) -> String {
    dunce::simplified(path).display().to_string()
}

fn current_exe_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    exe.parent().map(|p| dunce::simplified(p).to_path_buf())
}

/// `UDM_*` first, then the pre-rename `QUGET_*` name.
fn env_or_legacy(new: &str, legacy: &str) -> Option<String> {
    env::var(new).ok().or_else(|| env::var(legacy).ok())
}

/// Which startup heal fired, for the app to surface. Recorded for
/// BOTH heal cases: a flipped user should always be told their data
/// came back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealNotice {
    /// The marker is removed and the per-user data is live again;
    /// nothing had to be set aside.
    Restored,
    /// Both databases held data: the per-user one is primary and
    /// the portable database files were preserved under these
    /// backup names beside the portable database.
    SetAside { files: Vec<String> },
}

impl HealNotice {
    /// The English one-liner (doctor, About). The GUI renders its
    /// own localized text from the structured value instead.
    pub fn to_line(&self) -> String {
        match self {
            HealNotice::Restored => {
                "UDM restored your tasks and settings from before the update.".to_string()
            }
            HealNotice::SetAside { files } => format!(
                "UDM restored your tasks and settings from before the update. \
                 Downloads created after the update were not merged; they are \
                 preserved in {} beside the portable database.",
                files.join(", ")
            ),
        }
    }
}

/// The heal signal a startup heal leaves behind, surfaced by
/// `Paths::describe` (doctor, About) and `take_heal_notice` (the
/// app's first-start toast).
static HEAL_NOTICE: Mutex<Option<HealNotice>> = Mutex::new(None);

/// The heal signal from a startup heal that fired during
/// `Paths::discover`, if one is waiting.
pub fn heal_notice() -> Option<HealNotice> {
    HEAL_NOTICE.lock().ok().and_then(|slot| slot.clone())
}

/// Take the heal signal, clearing it: the app shows it once.
pub fn take_heal_notice() -> Option<HealNotice> {
    HEAL_NOTICE.lock().ok().and_then(|mut slot| slot.take())
}

fn marker_present(exe_dir: &Path) -> bool {
    [
        PORTABLE_MARKER,
        PORTABLE_MARKER_CAPS,
        LEGACY_PORTABLE_MARKER,
    ]
    .iter()
    .any(|marker| exe_dir.join(marker).exists())
}

/// The database files a root can hold: the current name, or the
/// pre-rename name before its in-place migration runs.
fn db_files(root: &Path) -> [PathBuf; 2] {
    [root.join("udm.redb"), root.join(LEGACY_DB_FILENAME)]
}

/// What a fired heal leaves behind: the backup file names in the
/// both-populated case, empty for the plain heal.
struct HealOutcome {
    set_aside: Vec<String>,
}

/// The startup heal proper, over explicit roots so it is testable
/// without touching process state. Returns Some when the install
/// proves flipped. Two signals prove a flip:
///
/// * the per-user database holds the user's data while a marker
///   sits next to the executable (the original heal), or
/// * an uninstall-registry entry points at this executable
///   directory (heal v2, task 20261206T114439-7f2b81): the app was
///   installed by the installer, so a marker beside the exe is a
///   leftover, never a portable choice - regardless of what the
///   per-user database holds.
///
/// Outcomes:
///
/// * portable database empty (or never created): just remove the
///   marker; the per-user root takes over (the field case).
/// * per-user database populated, portable database ALSO holds
///   data (tasks created after the flip): the per-user database
///   stays primary, each populated portable database file is
///   renamed to a timestamped backup beside itself - bytes
///   untouched, never merged, never deleted - and the marker is
///   removed.
/// * registry signal with an EMPTY per-user database and a
///   populated portable one (the 0.5.3 setup-overwrite field
///   case): the portable database is adopted - moved into the
///   per-user root under its own name, bytes untouched - and the
///   marker is removed.
/// * If a rename fails, the heal does not fire and nothing is
///   left half-moved: the next start retries.
fn heal_flipped(exe_dir: &Path, per_user_root: &Path) -> Option<HealOutcome> {
    heal_flipped_probed(exe_dir, per_user_root, uninstall_entry_points_at(exe_dir))
}

fn heal_flipped_probed(
    exe_dir: &Path,
    per_user_root: &Path,
    installed_signal: bool,
) -> Option<HealOutcome> {
    let per_user_dbs = db_files(per_user_root);
    let per_user_populated = per_user_dbs
        .iter()
        .any(|db| crate::store::db_has_user_data(db));
    if !per_user_populated && !installed_signal {
        return None; // nothing stranded, no install record: genuine portable
    }
    let portable_root = exe_dir.join("data");
    let populated: Vec<PathBuf> = db_files(&portable_root)
        .into_iter()
        .filter(|db| crate::store::db_has_user_data(db))
        .collect();
    let mut set_aside: Vec<String> = Vec::new();
    if per_user_populated && !populated.is_empty() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        for db in &populated {
            let backup = set_aside_name(db, stamp);
            if fs::rename(db, &backup).is_ok() {
                moved.push((db.clone(), backup));
            }
        }
        if moved.len() != populated.len() {
            // Preservation failed: put back whatever moved and stay
            // portable this run rather than heal over live data.
            for (db, backup) in &moved {
                let _ = fs::rename(backup, db);
            }
            return None;
        }
        set_aside = moved
            .iter()
            .map(|(_, backup)| {
                backup
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
    } else if !per_user_populated && !populated.is_empty() {
        // Registry-signal adoption: the per-user root is empty and
        // the populated portable database holds the user's data -
        // move it into the per-user root under its own name, bytes
        // untouched. Any failure rolls the moves back and stays
        // portable this run; the next start retries.
        let _ = fs::create_dir_all(per_user_root);
        let mut adopted: Vec<(PathBuf, PathBuf)> = Vec::new();
        for db in &populated {
            let target = per_user_root.join(db.file_name().unwrap_or_default());
            if fs::rename(db, &target).is_ok() {
                adopted.push((db.clone(), target));
            }
        }
        if adopted.len() != populated.len() {
            for (db, target) in &adopted {
                let _ = fs::rename(target, db);
            }
            return None;
        }
    }
    for marker in [
        PORTABLE_MARKER,
        PORTABLE_MARKER_CAPS,
        LEGACY_PORTABLE_MARKER,
    ] {
        let _ = fs::remove_file(exe_dir.join(marker));
    }
    Some(HealOutcome { set_aside })
}

/// Normalize an install path from the registry for comparison:
/// quotes stripped, forward slashes folded, trailing separator
/// dropped, case folded (Windows paths are case-insensitive).
fn norm_install_path(raw: &str) -> String {
    let mut out = raw.trim().trim_matches('"').replace('/', "\\");
    while out.ends_with('\\') && out.len() > 1 {
        out.pop();
    }
    out.to_lowercase()
}

/// The directory an UninstallString points at: the string is the
/// uninstaller path, optionally quoted, optionally followed by
/// arguments - the directory is its parent.
fn uninstall_string_dir(raw: &str) -> String {
    let trimmed = raw.trim();
    let exe = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or_default()
    } else {
        trimmed
    };
    let exe = exe.trim();
    match exe.rfind('\\') {
        Some(idx) => norm_install_path(&exe[..idx]),
        None => norm_install_path(exe),
    }
}

/// Whether one uninstall entry identifies UDM and points at
/// `exe_dir` - via InstallLocation (the directory itself) or
/// UninstallString (the uninstaller inside it). Pure, so the
/// registry-signal cases are unit-testable without a registry.
fn entry_points_at(
    key_name: &str,
    display_name: &str,
    install_location: &str,
    uninstall_string: &str,
    exe_dir: &Path,
) -> bool {
    let is_udm = key_name == "UDM" || display_name.starts_with("UDM");
    if !is_udm {
        return false;
    }
    let here = norm_install_path(&exe_dir.to_string_lossy());
    (!install_location.trim().is_empty() && norm_install_path(install_location) == here)
        || (!uninstall_string.trim().is_empty() && uninstall_string_dir(uninstall_string) == here)
}

/// The heal v2 signal: an uninstall entry under HKCU or HKLM
/// points at this executable directory, proving the installer put
/// the app here. A genuine portable copy has no such entry.
/// Non-Windows builds have no registry: always false.
fn uninstall_entry_points_at(exe_dir: &Path) -> bool {
    #[cfg(windows)]
    {
        uninstall_entry_points_at_windows(exe_dir)
    }
    #[cfg(not(windows))]
    {
        let _ = exe_dir;
        false
    }
}

#[cfg(windows)]
fn uninstall_entry_points_at_windows(exe_dir: &Path) -> bool {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_sz(hkey: HKEY, name: &[u16]) -> String {
        let mut ty: u32 = 0;
        let mut len: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if rc != 0 || len < 2 || (ty != 1 && ty != 2) {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize / 2) + 1];
        let mut len2 = (buf.len() * 2) as u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut len2,
            )
        };
        if rc != 0 {
            return String::new();
        }
        let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    fn hive_has_entry(hive: HKEY, exe_dir: &Path) -> bool {
        let path = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall");
        let mut root: HKEY = std::ptr::null_mut();
        let rc = unsafe { RegOpenKeyExW(hive, path.as_ptr(), 0, KEY_READ, &mut root) };
        if rc != 0 {
            return false;
        }
        let display = wide("DisplayName");
        let location = wide("InstallLocation");
        let uninstall = wide("UninstallString");
        let mut found = false;
        for index in 0..512u32 {
            let mut name_buf = vec![0u16; 256];
            let mut name_len = name_buf.len() as u32;
            let rc = unsafe {
                RegEnumKeyExW(
                    root,
                    index,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc != 0 {
                break;
            }
            let key_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let sub_path = wide(&format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{key_name}"
            ));
            let mut sub: HKEY = std::ptr::null_mut();
            let rc = unsafe { RegOpenKeyExW(hive, sub_path.as_ptr(), 0, KEY_READ, &mut sub) };
            if rc != 0 {
                continue;
            }
            let hit = entry_points_at(
                &key_name,
                &read_sz(sub, &display),
                &read_sz(sub, &location),
                &read_sz(sub, &uninstall),
                exe_dir,
            );
            unsafe { RegCloseKey(sub) };
            if hit {
                found = true;
                break;
            }
        }
        unsafe { RegCloseKey(root) };
        found
    }

    hive_has_entry(HKEY_CURRENT_USER, exe_dir) || hive_has_entry(HKEY_LOCAL_MACHINE, exe_dir)
}

/// `<name>.set-aside-<unix seconds>`, numbered further while the
/// name is taken.
fn set_aside_name(db: &Path, stamp: u64) -> PathBuf {
    let name = db.file_name().unwrap_or_default().to_string_lossy();
    let mut candidate = db.with_file_name(format!("{name}.set-aside-{stamp}"));
    let mut n = 1;
    while candidate.exists() {
        candidate = db.with_file_name(format!("{name}.set-aside-{stamp}-{n}"));
        n += 1;
    }
    candidate
}

/// The heal gate around `heal_flipped`: fires only for a
/// marker-driven portable verdict with no environment override
/// steering (an explicit `UDM_PORTABLE` / `UDM_DATA_DIR` choice is
/// never second-guessed). Returns the portable verdict after the
/// heal has had its say.
fn heal_if_flipped(exe_dir: Option<&Path>) -> bool {
    let Some(exe_dir) = exe_dir else {
        return true;
    };
    if env_or_legacy(PORTABLE_ENV, LEGACY_PORTABLE_ENV).is_some()
        || env_or_legacy(DATA_DIR_ENV, LEGACY_DATA_DIR_ENV).is_some()
    {
        return true;
    }
    if !marker_present(exe_dir) {
        return true;
    }
    let Ok(per_user_root) = per_user_data_root() else {
        return true;
    };
    match heal_flipped(exe_dir, &per_user_root) {
        Some(outcome) => {
            let signal = if outcome.set_aside.is_empty() {
                HealNotice::Restored
            } else {
                HealNotice::SetAside {
                    files: outcome.set_aside,
                }
            };
            if let Ok(mut slot) = HEAL_NOTICE.lock() {
                *slot = Some(signal);
            }
            false
        }
        None => true,
    }
}

fn detect_portable(exe_dir: Option<&Path>) -> bool {
    if let Some(v) = env_or_legacy(PORTABLE_ENV, LEGACY_PORTABLE_ENV) {
        let v = v.trim().to_ascii_lowercase();
        return v == "1" || v == "true" || v == "yes";
    }
    if let Some(dir) = exe_dir {
        if dir.join(PORTABLE_MARKER).exists()
            || dir.join(PORTABLE_MARKER_CAPS).exists()
            || dir.join(LEGACY_PORTABLE_MARKER).exists()
        {
            return true;
        }
        // A read-only location (Program Files, Windows, a mounted image) can
        // never be a portable install.
        if !dir_is_writable(dir) {
            return false;
        }
        // No LOCALAPPDATA (rare, e.g. a service account) -> fall back to portable.
        if per_user_data_root().is_err() {
            return true;
        }
    }
    false
}

/// Cheap writability probe: create and remove a temp file.
pub fn dir_is_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".udm-write-test-{}", std::process::id()));
    match fs::write(&probe, b"") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn per_user_data_root() -> Result<PathBuf> {
    let base = if cfg!(target_os = "windows") {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| {
                env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local"))
            })
            .ok_or_else(|| {
                Error::Other(
                    "cannot resolve a per-user data directory: neither %LOCALAPPDATA% nor \
                     %USERPROFILE% is set. Create a `UDM.portable` marker next to UDM.exe \
                     to run in portable mode, or set UDM_DATA_DIR."
                        .to_string(),
                )
            })?
    } else if cfg!(target_os = "macos") {
        let home = env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
            Error::Other("$HOME is not set; cannot resolve a per-user data directory".to_string())
        })?;
        home.join("Library").join("Application Support")
    } else {
        if let Ok(xdg) = env::var("XDG_DATA_HOME") {
            if !xdg.trim().is_empty() {
                PathBuf::from(xdg)
            } else {
                return Err(Error::Other("$XDG_DATA_HOME is empty".to_string()));
            }
        } else {
            let home = env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
                Error::Other(
                    "$HOME is not set; cannot resolve a per-user data directory".to_string(),
                )
            })?;
            home.join(".local").join("share")
        }
    };
    Ok(resolve_data_dir(&base))
}

/// Resolve the installed-mode data directory under `base`, migrating a
/// pre-rename `quget` directory in place when only the legacy one
/// exists. The rename carries everything with it (database, update state,
/// handoff journal), so nothing is stranded; if the rename fails - a locked
/// file, a read-only volume - the legacy directory is used for this run and
/// the migration is retried on the next start. On Windows the directory is
/// `UDM` (0.5.0 caps branding); a lowercase `udm` store from an older
/// install is flipped via an intermediate name. Linux/macOS keep `udm`.
fn resolve_data_dir(base: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    let name = "UDM";
    #[cfg(not(target_os = "windows"))]
    let name = "udm";
    let dir = base.join(name);
    if !dir.exists() {
        let legacy = base.join("quget");
        if legacy.is_dir() {
            if fs::rename(&legacy, &dir).is_ok() {
                return dir;
            }
            return legacy;
        }
        #[cfg(target_os = "windows")]
        if let Some(recovered) = recover_interrupted_flip(base) {
            return recovered;
        }
        return dir;
    }
    #[cfg(target_os = "windows")]
    return resolve_windows_case(base, &dir);
    #[cfg(not(target_os = "windows"))]
    dir
}

/// Fixed intermediate name for the case-only flip; a crash between the
/// two renames is recovered on the next start.
#[cfg(target_os = "windows")]
const FLIP_TEMP: &str = "udm.capsflip";

/// Our known store/config files: the redb database (current or
/// pre-rename name) or the log file.
#[cfg(target_os = "windows")]
fn is_our_store(dir: &Path) -> bool {
    dir.join("udm.redb").is_file()
        || dir.join(LEGACY_DB_FILENAME).is_file()
        || dir.join("logs").join("udm.log").is_file()
}

/// The exact on-disk spelling of a case-insensitive entry match.
#[cfg(target_os = "windows")]
fn actual_entry_name(base: &Path, want: &str) -> Option<String> {
    fs::read_dir(base).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        name.eq_ignore_ascii_case(want).then_some(name)
    })
}

/// Finish an interrupted flip: `udm.capsflip` holds our store and no
/// UDM entry exists yet.
#[cfg(target_os = "windows")]
fn recover_interrupted_flip(base: &Path) -> Option<PathBuf> {
    let temp = base.join(FLIP_TEMP);
    if temp.is_dir() && is_our_store(&temp) {
        let caps = base.join("UDM");
        if fs::rename(&temp, &caps).is_ok() {
            return Some(caps);
        }
        return Some(temp);
    }
    None
}

/// Flip a lowercase `udm` store to `UDM` through the intermediate name.
/// A foreign directory is never renamed; a failed flip keeps the
/// existing directory for this run.
#[cfg(target_os = "windows")]
fn resolve_windows_case(base: &Path, caps: &Path) -> PathBuf {
    let Some(actual) = actual_entry_name(base, "UDM") else {
        return caps.to_path_buf();
    };
    if actual == "UDM" {
        return caps.to_path_buf();
    }
    let current = base.join(&actual);
    if actual == "udm" && is_our_store(&current) {
        let temp = base.join(FLIP_TEMP);
        if fs::rename(&current, &temp).is_ok() {
            if fs::rename(&temp, caps).is_ok() {
                return caps.to_path_buf();
            }
            return temp;
        }
    }
    current
}

/// Rename a pre-rename `quget.redb` to `udm.redb` once, in place. If the
/// rename is impossible (read-only folder) the legacy path is used as-is.
fn migrate_legacy_db(root: &Path) -> PathBuf {
    let db = root.join("udm.redb");
    let legacy = root.join(LEGACY_DB_FILENAME);
    if !db.exists() && legacy.exists() {
        if fs::rename(&legacy, &db).is_ok() {
            return db;
        }
        return legacy;
    }
    db
}

/// The user's Downloads folder, resolved without any shell/COM calls so that no
/// privileges or extra dependencies are involved.
pub fn system_download_dir() -> PathBuf {
    if let Some(dir) = env_or_legacy("UDM_DOWNLOAD_DIR", LEGACY_DOWNLOAD_DIR_ENV) {
        return PathBuf::from(dir);
    }
    if cfg!(target_os = "windows") {
        if let Some(profile) = env::var_os("USERPROFILE").map(PathBuf::from) {
            let downloads = profile.join("Downloads");
            if downloads.is_dir() {
                return downloads;
            }
            return profile;
        }
    } else {
        // XDG user-dirs.dirs, if present.
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            if let Some(dir) = xdg_user_dir(&home, "DOWNLOAD") {
                return dir;
            }
            let downloads = home.join("Downloads");
            if downloads.is_dir() {
                return downloads;
            }
            return home;
        }
    }
    env::temp_dir()
}

#[cfg(not(target_os = "windows"))]
fn xdg_user_dir(home: &Path, key: &str) -> Option<PathBuf> {
    let dirs = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let content = fs::read_to_string(dirs.join("user-dirs.dirs")).ok()?;
    for line in content.lines() {
        let line = line.trim();
        let want = format!("XDG_{key}_DIR=");
        if let Some(value) = line.strip_prefix(&want) {
            let value = value.trim_matches('"');
            if let Some(rest) = value.strip_prefix("$HOME/") {
                return Some(home.join(rest));
            }
            if value.starts_with('/') {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn xdg_user_dir(_home: &Path, _key: &str) -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // The environment is process-global: unit tests run on parallel threads,
    // so the env-mutating tests must serialise their UDM_DATA_DIR /
    // UDM_PORTABLE writes and restore whatever the caller had set.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn restore_env(key: &str, prior: Option<String>) {
        match prior {
            Some(value) => env::set_var(key, value),
            None => env::remove_var(key),
        }
    }

    fn current_name() -> &'static str {
        if cfg!(target_os = "windows") {
            "UDM"
        } else {
            "udm"
        }
    }

    #[test]
    fn discover_yields_a_writable_layout() {
        let _guard = ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let prior_data = env::var(DATA_DIR_ENV).ok();
        let prior_portable = env::var(PORTABLE_ENV).ok();
        env::set_var(DATA_DIR_ENV, tmp.path().join("data"));
        env::set_var(PORTABLE_ENV, "0");
        let p = Paths::discover().unwrap();
        p.ensure_dirs().unwrap();
        assert!(p.db_file.parent().unwrap().is_dir());
        assert!(p.temp_dir.is_dir());
        assert!(!p.portable);
        restore_env(DATA_DIR_ENV, prior_data);
        restore_env(PORTABLE_ENV, prior_portable);
    }

    #[test]
    fn legacy_data_dir_is_migrated_to_the_current_name() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("quget");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("udm.redb"), b"db").unwrap();
        let dir = resolve_data_dir(tmp.path());
        assert_eq!(dir, tmp.path().join(current_name()));
        assert!(dir.join("udm.redb").exists());
        assert!(!legacy.exists());
    }

    #[test]
    fn current_data_dir_wins_over_legacy() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join(current_name())).unwrap();
        fs::create_dir_all(tmp.path().join("quget")).unwrap();
        let dir = resolve_data_dir(tmp.path());
        assert_eq!(dir, tmp.path().join(current_name()));
        assert!(tmp.path().join("quget").is_dir());
    }

    #[test]
    fn fresh_install_uses_the_current_name() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_data_dir(tmp.path()),
            tmp.path().join(current_name())
        );
    }

    /// Exact on-disk entry names under `base` (case preserved).
    #[cfg(target_os = "windows")]
    fn entry_names(base: &Path) -> Vec<String> {
        fs::read_dir(base)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn lowercase_store_is_flipped_to_caps() {
        let tmp = tempfile::tempdir().unwrap();
        let lower = tmp.path().join("udm");
        fs::create_dir_all(&lower).unwrap();
        fs::write(lower.join("udm.redb"), b"db-bytes").unwrap();
        let dir = resolve_data_dir(tmp.path());
        assert_eq!(dir, tmp.path().join("UDM"));
        let names = entry_names(tmp.path());
        assert!(names.iter().any(|n| n == "UDM"));
        assert!(!names.iter().any(|n| n == "udm" || n == "udm.capsflip"));
        assert_eq!(fs::read(dir.join("udm.redb")).unwrap(), b"db-bytes");
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn caps_store_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let caps = tmp.path().join("UDM");
        fs::create_dir_all(&caps).unwrap();
        fs::write(caps.join("udm.redb"), b"db-bytes").unwrap();
        let dir = resolve_data_dir(tmp.path());
        assert_eq!(dir, tmp.path().join("UDM"));
        let names = entry_names(tmp.path());
        assert!(names.iter().any(|n| n == "UDM"));
        assert!(!names.iter().any(|n| n == "udm" || n == "udm.capsflip"));
        assert_eq!(fs::read(dir.join("udm.redb")).unwrap(), b"db-bytes");
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn foreign_lowercase_dir_is_not_flipped() {
        let tmp = tempfile::tempdir().unwrap();
        let lower = tmp.path().join("udm");
        fs::create_dir_all(&lower).unwrap();
        fs::write(lower.join("notes.txt"), b"not ours").unwrap();
        let dir = resolve_data_dir(tmp.path());
        assert_eq!(dir, tmp.path().join("udm"));
        let names = entry_names(tmp.path());
        assert!(names.iter().any(|n| n == "udm"));
        assert!(!names.iter().any(|n| n == "UDM" || n == "udm.capsflip"));
        assert_eq!(fs::read(lower.join("notes.txt")).unwrap(), b"not ours");
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn interrupted_flip_is_recovered() {
        let tmp = tempfile::tempdir().unwrap();
        let temp = tmp.path().join("udm.capsflip");
        fs::create_dir_all(&temp).unwrap();
        fs::write(temp.join("udm.redb"), b"db-bytes").unwrap();
        let dir = resolve_data_dir(tmp.path());
        assert_eq!(dir, tmp.path().join("UDM"));
        let names = entry_names(tmp.path());
        assert!(names.iter().any(|n| n == "UDM"));
        assert!(!names.iter().any(|n| n == "udm" || n == "udm.capsflip"));
        assert_eq!(fs::read(dir.join("udm.redb")).unwrap(), b"db-bytes");
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn empty_lowercase_dir_is_not_flipped() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("udm")).unwrap();
        let dir = resolve_data_dir(tmp.path());
        assert_eq!(dir, tmp.path().join("udm"));
        let names = entry_names(tmp.path());
        assert!(names.iter().any(|n| n == "udm"));
        assert!(!names.iter().any(|n| n == "UDM" || n == "udm.capsflip"));
    }

    #[test]
    fn portable_marker_is_honoured() {
        let _guard = ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(PORTABLE_MARKER), b"").unwrap();
        let prior_data = env::var(DATA_DIR_ENV).ok();
        let prior_portable = env::var(PORTABLE_ENV).ok();
        env::remove_var(DATA_DIR_ENV);
        env::set_var(PORTABLE_ENV, "1");
        let p = Paths::discover().unwrap();
        assert!(p.portable);
        restore_env(DATA_DIR_ENV, prior_data);
        restore_env(PORTABLE_ENV, prior_portable);
    }

    fn populated_db(path: &Path) {
        let store = crate::store::Store::open(path).unwrap();
        store
            .save_ui_preferences(&crate::store::records::UiPreferences {
                columns: vec![],
                sort: None,
            })
            .unwrap();
        drop(store);
    }

    #[test]
    fn heal_restores_a_flipped_install_with_an_empty_portable_db() {
        // (c) Marker + a portable store the flipped run created but
        // never used + the populated pre-flip per-user database.
        let exe = tempfile::tempdir().unwrap();
        let per_user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER_CAPS), b"").unwrap();
        let portable_db = exe.path().join("data").join("udm.redb");
        drop(crate::store::Store::open(&portable_db).unwrap());
        let user_db = per_user.path().join("udm.redb");
        populated_db(&user_db);
        let outcome = heal_flipped(exe.path(), per_user.path()).expect("the heal must fire");
        assert!(
            outcome.set_aside.is_empty(),
            "the plain heal sets nothing aside"
        );
        assert!(
            !exe.path().join(PORTABLE_MARKER_CAPS).exists(),
            "the marker is removed"
        );
        assert!(
            crate::store::db_has_user_data(&user_db),
            "the per-user database is untouched"
        );
        assert!(
            portable_db.exists(),
            "the empty portable database is left in place, not deleted"
        );
    }

    #[test]
    fn heal_v2_registry_signal_adopts_a_populated_portable_db() {
        // The 0.5.3 setup-overwrite field case (7f2b81): the
        // per-user database is empty, the portable one holds the
        // user's tasks, and an uninstall entry points here. The
        // portable database is adopted into the per-user root.
        let exe = tempfile::tempdir().unwrap();
        let per_user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER), b"").unwrap();
        let portable_db = exe.path().join("data").join("udm.redb");
        populated_db(&portable_db);
        let bytes_before = fs::read(&portable_db).unwrap();
        let outcome = heal_flipped_probed(exe.path(), per_user.path(), true)
            .expect("the registry signal must fire the heal");
        assert!(outcome.set_aside.is_empty(), "adoption sets nothing aside");
        let adopted = per_user.path().join("udm.redb");
        assert!(
            adopted.exists(),
            "the database moved into the per-user root"
        );
        assert_eq!(
            fs::read(&adopted).unwrap(),
            bytes_before,
            "the adopted database is byte-identical"
        );
        assert!(
            !portable_db.exists(),
            "the portable copy was moved, not copied"
        );
        assert!(
            !exe.path().join(PORTABLE_MARKER).exists(),
            "the marker is removed"
        );
    }

    #[test]
    fn heal_v2_registry_signal_keeps_the_both_populated_rule() {
        // Signal present but BOTH databases populated: the existing
        // rule stands - per-user primary, portable set aside.
        let exe = tempfile::tempdir().unwrap();
        let per_user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER), b"").unwrap();
        let portable_db = exe.path().join("data").join("udm.redb");
        populated_db(&portable_db);
        let user_db = per_user.path().join("udm.redb");
        populated_db(&user_db);
        let user_bytes = fs::read(&user_db).unwrap();
        let outcome =
            heal_flipped_probed(exe.path(), per_user.path(), true).expect("the heal must fire");
        assert_eq!(outcome.set_aside.len(), 1, "the portable db is set aside");
        assert_eq!(
            fs::read(&user_db).unwrap(),
            user_bytes,
            "the per-user database is untouched"
        );
        assert!(!portable_db.exists(), "the portable db moved aside");
    }

    #[test]
    fn heal_v2_registry_signal_flips_with_no_data_anywhere() {
        // Signal present, no database on either side: the install
        // is still flipped - the marker is a leftover.
        let exe = tempfile::tempdir().unwrap();
        let per_user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER_CAPS), b"").unwrap();
        let outcome = heal_flipped_probed(exe.path(), per_user.path(), true)
            .expect("the registry signal alone flips the install");
        assert!(outcome.set_aside.is_empty());
        assert!(!exe.path().join(PORTABLE_MARKER_CAPS).exists());
    }

    #[test]
    fn heal_v2_no_signal_genuine_portable_stays_portable() {
        // No signal, empty per-user root, populated portable db:
        // a genuine portable install - the heal must NOT fire.
        let exe = tempfile::tempdir().unwrap();
        let per_user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER), b"").unwrap();
        let portable_db = exe.path().join("data").join("udm.redb");
        populated_db(&portable_db);
        assert!(
            heal_flipped_probed(exe.path(), per_user.path(), false).is_none(),
            "no signal and no per-user data means genuine portable"
        );
        assert!(exe.path().join(PORTABLE_MARKER).exists(), "marker stays");
        assert!(portable_db.exists(), "the portable database stays");
    }

    #[test]
    fn uninstall_entry_matching_points_at_this_dir_only() {
        let here = Path::new("C:\\Soft\\udm");
        // InstallLocation names the directory itself (any case,
        // trailing separator tolerated).
        assert!(entry_points_at(
            "UDM",
            "UDM 0.5.3",
            "c:\\soft\\udm\\",
            "",
            here
        ));
        // UninstallString names the uninstaller inside it, quoted.
        assert!(entry_points_at(
            "UDM",
            "UDM 0.5.3",
            "",
            "\"C:\\Soft\\udm\\uninstall.exe\"",
            here
        ));
        // A UDM entry for a DIFFERENT directory does not match.
        assert!(!entry_points_at(
            "UDM",
            "UDM 0.5.3",
            "C:\\Other\\udm",
            "",
            here
        ));
        // Another product pointing here is not a UDM entry.
        assert!(!entry_points_at(
            "OtherApp",
            "OtherApp 1.0",
            "C:\\Soft\\udm",
            "",
            here
        ));
        // No paths recorded at all: no match.
        assert!(!entry_points_at("UDM", "UDM 0.5.3", "", "", here));
    }

    #[test]
    fn heal_sets_a_populated_portable_db_aside_and_notices() {
        // (d) Both databases populated: per-user stays primary, the
        // portable database is preserved byte-for-byte as a
        // timestamped backup beside itself, and a notice is raised.
        let exe = tempfile::tempdir().unwrap();
        let per_user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER), b"").unwrap();
        let portable_db = exe.path().join("data").join("udm.redb");
        populated_db(&portable_db);
        let bytes_before = fs::read(&portable_db).unwrap();
        let user_db = per_user.path().join("udm.redb");
        populated_db(&user_db);
        let outcome = heal_flipped(exe.path(), per_user.path()).expect("the heal must fire");
        assert_eq!(
            outcome.set_aside.len(),
            1,
            "the both-populated heal sets the portable database aside"
        );
        assert!(
            outcome.set_aside[0].starts_with("udm.redb.set-aside-"),
            "backup name: {}",
            outcome.set_aside[0]
        );
        let line = HealNotice::SetAside {
            files: outcome.set_aside.clone(),
        }
        .to_line();
        assert!(line.contains("not merged"), "line: {line}");
        assert!(
            !exe.path().join(PORTABLE_MARKER).exists(),
            "the marker is removed"
        );
        assert!(
            !portable_db.exists(),
            "the portable database moved aside under its backup name"
        );
        let aside: Vec<_> = fs::read_dir(exe.path().join("data"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .starts_with("udm.redb.set-aside-")
            })
            .collect();
        assert_eq!(aside.len(), 1, "exactly one backup file: {aside:?}");
        assert_eq!(
            fs::read(&aside[0]).unwrap(),
            bytes_before,
            "the backup is the portable database, byte for byte"
        );
        assert!(crate::store::db_has_user_data(&user_db));
    }

    #[test]
    fn no_heal_when_the_per_user_db_has_no_data() {
        // A genuine portable install: marker, populated portable
        // database, nothing per-user. The heal must not fire.
        let exe = tempfile::tempdir().unwrap();
        let per_user = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER), b"").unwrap();
        let portable_db = exe.path().join("data").join("udm.redb");
        populated_db(&portable_db);
        assert!(heal_flipped(exe.path(), per_user.path()).is_none());
        assert!(
            exe.path().join(PORTABLE_MARKER).exists(),
            "the marker stays"
        );
        assert!(portable_db.exists(), "the portable database stays");
    }

    /// Save/restore the env vars the heal gate reads, and point the
    /// per-user base at the temp dir on every platform.
    struct HealEnv {
        saved: Vec<(&'static str, Option<String>)>,
    }

    impl HealEnv {
        fn new(base: &Path) -> Self {
            let keys = [
                PORTABLE_ENV,
                LEGACY_PORTABLE_ENV,
                DATA_DIR_ENV,
                LEGACY_DATA_DIR_ENV,
                "XDG_DATA_HOME",
                "LOCALAPPDATA",
                "HOME",
            ];
            let saved = keys
                .iter()
                .map(|k| (*k, env::var(k).ok()))
                .collect::<Vec<_>>();
            for k in keys {
                env::remove_var(k);
            }
            // Each platform resolves the per-user base through a
            // different var; set all three so the gate reads the
            // temp base everywhere.
            env::set_var("XDG_DATA_HOME", base);
            env::set_var("LOCALAPPDATA", base);
            env::set_var("HOME", base);
            HealEnv { saved }
        }
    }

    impl Drop for HealEnv {
        fn drop(&mut self) {
            for (k, v) in &self.saved {
                restore_env(k, v.clone());
            }
        }
    }

    fn per_user_root(base: &Path) -> PathBuf {
        if cfg!(target_os = "windows") {
            base.join("UDM")
        } else if cfg!(target_os = "macos") {
            base.join("Library").join("Application Support").join("udm")
        } else {
            base.join("udm")
        }
    }

    #[test]
    fn heal_signal_fires_restored_for_the_plain_heal() {
        let _guard = ENV_LOCK.lock().unwrap();
        let _ = take_heal_notice();
        let base = tempfile::tempdir().unwrap();
        let _env = HealEnv::new(base.path());
        let exe = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER_CAPS), b"").unwrap();
        let user_db = per_user_root(base.path()).join("udm.redb");
        populated_db(&user_db);
        assert!(
            !heal_if_flipped(Some(exe.path())),
            "the heal flips the verdict back to per-user"
        );
        assert_eq!(take_heal_notice(), Some(HealNotice::Restored));
        assert_eq!(take_heal_notice(), None, "the signal is taken once");
    }

    #[test]
    fn heal_signal_fires_set_aside_when_both_are_populated() {
        let _guard = ENV_LOCK.lock().unwrap();
        let _ = take_heal_notice();
        let base = tempfile::tempdir().unwrap();
        let _env = HealEnv::new(base.path());
        let exe = tempfile::tempdir().unwrap();
        fs::write(exe.path().join(PORTABLE_MARKER), b"").unwrap();
        populated_db(&exe.path().join("data").join("udm.redb"));
        let user_db = per_user_root(base.path()).join("udm.redb");
        populated_db(&user_db);
        assert!(!heal_if_flipped(Some(exe.path())));
        match take_heal_notice() {
            Some(HealNotice::SetAside { files }) => {
                assert_eq!(files.len(), 1);
                assert!(files[0].starts_with("udm.redb.set-aside-"));
            }
            other => panic!("expected the set-aside signal, got {other:?}"),
        }
    }

    #[test]
    fn heal_signal_stays_down_on_clean_starts() {
        let _guard = ENV_LOCK.lock().unwrap();
        let _ = take_heal_notice();
        let base = tempfile::tempdir().unwrap();
        let _env = HealEnv::new(base.path());
        // No marker at all.
        let exe = tempfile::tempdir().unwrap();
        assert!(heal_if_flipped(Some(exe.path())));
        assert_eq!(take_heal_notice(), None);
        // Marker but a genuine portable install (nothing per-user).
        fs::write(exe.path().join(PORTABLE_MARKER), b"").unwrap();
        populated_db(&exe.path().join("data").join("udm.redb"));
        assert!(heal_if_flipped(Some(exe.path())));
        assert_eq!(take_heal_notice(), None);
    }

    #[test]
    fn caps_portable_marker_is_honoured() {
        let _guard = ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(PORTABLE_MARKER_CAPS), b"").unwrap();
        let prior_data = env::var(DATA_DIR_ENV).ok();
        let prior_portable = env::var(PORTABLE_ENV).ok();
        let prior_legacy = env::var(LEGACY_PORTABLE_ENV).ok();
        env::remove_var(PORTABLE_ENV);
        env::remove_var(LEGACY_PORTABLE_ENV);
        env::remove_var(DATA_DIR_ENV);
        assert!(detect_portable(Some(tmp.path())));
        restore_env(DATA_DIR_ENV, prior_data);
        restore_env(PORTABLE_ENV, prior_portable);
        restore_env(LEGACY_PORTABLE_ENV, prior_legacy);
    }

    #[test]
    fn lowercase_portable_marker_still_honoured() {
        let _guard = ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(PORTABLE_MARKER), b"").unwrap();
        let prior_data = env::var(DATA_DIR_ENV).ok();
        let prior_portable = env::var(PORTABLE_ENV).ok();
        let prior_legacy = env::var(LEGACY_PORTABLE_ENV).ok();
        env::remove_var(PORTABLE_ENV);
        env::remove_var(LEGACY_PORTABLE_ENV);
        env::remove_var(DATA_DIR_ENV);
        assert!(detect_portable(Some(tmp.path())));
        restore_env(DATA_DIR_ENV, prior_data);
        restore_env(PORTABLE_ENV, prior_portable);
        restore_env(LEGACY_PORTABLE_ENV, prior_legacy);
    }
}

#[cfg(test)]
mod quit_sweep_tests {
    use super::*;

    fn test_paths(root: &Path) -> Paths {
        Paths {
            root: root.to_path_buf(),
            db_file: root.join("udm.redb"),
            log_file: root.join("udm.log"),
            temp_dir: root.join("tmp"),
            default_download_dir: root.join("downloads"),
            portable: false,
            exe_dir: None,
        }
    }

    #[test]
    fn dirty_marker_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = test_paths(dir.path());
        assert!(!dirty_pending(&paths));
        assert!(!clear_dirty(&paths));
        mark_dirty(&paths).expect("mark");
        assert!(dirty_pending(&paths));
        assert!(clear_dirty(&paths));
        assert!(!dirty_pending(&paths));
    }

    #[test]
    fn sweep_removes_only_old_infix_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let old = dir.path().join("UDM.exe.udm-old.1234");
        let keep = dir.path().join("UDM.exe");
        std::fs::write(&old, b"x").expect("write old");
        std::fs::write(&keep, b"x").expect("write keep");
        let report = sweep_old_files(dir.path());
        assert_eq!(report.removed, vec![old.clone()]);
        assert!(report.kept.is_empty());
        assert!(!old.exists());
        assert!(keep.exists());
    }

    #[test]
    fn pending_cleanup_consumes_listed_files_and_the_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = test_paths(dir.path());
        let victim = dir.path().join("stale.dll.udm-old.9");
        std::fs::write(&victim, b"x").expect("write victim");
        let list = dir.path().join(PENDING_CLEANUP_NAME);
        std::fs::write(
            &list,
            serde_json::to_string(&vec![victim.to_string_lossy().into_owned()]).expect("json"),
        )
        .expect("write list");
        let report = apply_pending_cleanup(&paths);
        assert_eq!(report.removed, vec![victim.clone()]);
        assert!(!victim.exists());
        assert!(!list.exists(), "the list itself is consumed");
    }
}
