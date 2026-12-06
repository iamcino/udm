//! # UDM-host: UDM's local browser bridge
//!
//! Bridges Chrome/Firefox Native Messaging to the running UDM handoff
//! coordinator. It does not own a download engine or start the desktop app.
//!
//! What runs is decided by the invocation shape (see `launch`):
//!
//! * A browser launch — Chromium family: the `chrome-extension://<id>/`
//!   origin, optionally followed by `--parent-window=<handle>`; Firefox:
//!   the application-manifest path plus the add-on ID — runs the bridge:
//!   stdin/stdout carry length-prefixed JSON frames and stdout is
//!   reserved for framed replies. The calling browser and extension are
//!   taken from the launch arguments and validated against the
//!   registered allowed identity in that browser's generated host
//!   manifest (`<data>/handoff/host-manifest-<browser>.json`). A launch
//!   whose identity is not registered is answered `unavailable`; it is
//!   never paired under another browser's identity.
//! * A bare launch (no arguments; developer harnesses and manual stdio
//!   testing) runs the bridge with the legacy caller sidecar
//!   `udm-host.caller` beside this executable.
//! * `--register <chrome|firefox> <extension-id>` and
//!   `--unregister <browser>` are the explicit per-user registry CLI.
//! * `--quit-app` asks the running app to quit for an install: it
//!   pairs on the handoff pipe under the installer caller identity,
//!   sends the `quit` op, and waits for the app process to exit
//!   (installer/host package unit 2). Exit status is the installer
//!   contract: 0 = the app exited inside the grace window, 3 = the
//!   app accepted but is still running after it (the installer
//!   decides on a force-kill), 1 = the app could not be asked (not
//!   running, no pairing key, pairing refused).
//! * Any other shape is rejected: usage on stderr, exit status 2,
//!   stdout untouched.
//!
//! Each bridge request reads the local pairing key, opens a fresh
//! per-user pipe connection, pairs under the validated caller identity
//! and forwards the request. Connection/pairing failure returns
//! `unavailable`; the host never invents a successful commitment or
//! guarantees browser ownership. Coarse diagnostics are appended to
//! `<data>/handoff/host.log`.
//!
//! Registration writes an HKCU Native Messaging key, a host manifest,
//! the coordinator caller list and the `udm-host.caller` sidecar. The
//! sidecar records only the most recent registration; since P1 it is
//! not the bridge's identity source for browser launches (relying on
//! it was the multi-browser mislabelling defect). App and host must
//! resolve the same data root. The current packaging scripts omit this
//! binary; see `extension/README.md` for build, registration and
//! recovery limits.

mod launch;
mod reg;
mod shadow;

use std::sync::atomic::{AtomicBool, Ordering};

use launch::{classify, BrowserInvocation, Launch};
use serde_json::{json, Value};
use usagi::handoff_pipe::{pipe_name, read_frame, write_frame, PipeClient};
use usagi::Paths;

/// Set by `handle` when the coordinator's expected host build differs
/// from this process's exe: the pending reply is the last one this
/// process serves, and `bridge` returns right after writing it so the
/// browser respawns the registered (new) host.
static EXIT_AFTER_REPLY: AtomicBool = AtomicBool::new(false);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == shadow::SHADOW_FLAG) {
        // Shadow child: the parent staged this copy and waits for the
        // readiness line. Strip the internal flag, re-check the copy's
        // self-path sanity (Jax P2), then serve.
        let args: Vec<String> = args
            .into_iter()
            .filter(|a| a != shadow::SHADOW_FLAG)
            .collect();
        if let Ok(exe) = std::env::current_exe() {
            if !shadow::self_path_sane(&exe) {
                return;
            }
        }
        match classify(&args) {
            Launch::Bridge(invocation) => {
                // Readiness (Jax P0): the parent hands the browser
                // over only once this line lands on stderr.
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "{}", shadow::READY_LINE);
                bridge(invocation);
            }
            Launch::Maintenance => std::process::exit(reg::run(&args)),
            Launch::QuitApp => std::process::exit(quit_app()),
            Launch::Reject => reject(),
        }
        return;
    }
    match classify(&args) {
        Launch::Maintenance => std::process::exit(reg::run(&args)),
        Launch::QuitApp => std::process::exit(quit_app()),
        Launch::Reject => reject(),
        Launch::Bridge(invocation) => match shadow::hand_over_to_shadow(&args) {
            Ok(true) => {}
            Ok(false) => bridge(invocation),
            Err(detail) => {
                start_failed(&detail);
                std::process::exit(1);
            }
        },
    }
}

fn reject() -> ! {
    eprintln!("usage: UDM-host --register <chrome|firefox> <extension-id>");
    eprintln!("       UDM-host --unregister <chrome|firefox>");
    eprintln!("       UDM-host            (bridge mode, run by the browser)");
    std::process::exit(2);
}

/// Surface a shadow start failure on the browser channel (Jax P0/P1):
/// one framed HOST_START_FAILED, never a silent dead pipe.
fn start_failed(detail: &str) {
    if let Ok(paths) = Paths::discover() {
        log(&paths, &format!("shadow start failed: {detail}"));
    }
    let frame = json!({"v": 1, "op": "host_start_failed", "status": "error", "code": "HOST_START_FAILED", "detail": detail});
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = write_frame(&mut lock, &frame);
}

/// Append one coarse diagnostic line to `<data>/handoff/host.log`.
/// Op and outcome only - no URLs, no transaction contents, no payloads.
fn log(paths: &Paths, line: &str) {
    let dir = paths.root.join("handoff");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let stamp = usagi::util::now_millis();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("host.log"))
    {
        use std::io::Write;
        let _ = writeln!(f, "{stamp} {line}");
    }
}

/// This host's legacy caller identity, from the registration sidecar
/// next to the executable. Used only by bare launches; browser launches
/// validate their own invocation identity instead (see `launch`).
/// `None` means the host was never registered for a browser.
fn read_caller() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let sidecar = exe.with_file_name("udm-host.caller");
    let text = std::fs::read_to_string(sidecar).ok()?;
    let caller = text.trim().to_string();
    if caller.contains(':') && !caller.is_empty() {
        Some(caller)
    } else {
        None
    }
}

fn unavailable(op: &str, tx: &str) -> Value {
    json!({"v": 1, "op": op, "tx": tx, "status": "unavailable"})
}

/// Forward one browser request to the coordinator and return its reply,
/// or the transport-level `unavailable` answer. The caller identity is
/// resolved per request: a browser launch's validated invocation
/// identity, or the legacy sidecar for a bare launch.
fn handle(req: &Value, invocation: &Option<BrowserInvocation>) -> Value {
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    let tx = req.get("tx").and_then(Value::as_str).unwrap_or("");
    let paths = match Paths::discover() {
        Ok(p) => p,
        Err(_) => return unavailable(op, tx),
    };
    let caller = match invocation {
        Some(inv) => match launch::registered_caller(&paths.root, inv) {
            Some(c) => c,
            None => {
                log(
                    &paths,
                    "launch identity not registered for this browser; answering unavailable",
                );
                return unavailable(op, tx);
            }
        },
        None => match read_caller() {
            Some(c) => c,
            None => {
                log(&paths, "no registration sidecar; answering unavailable");
                return unavailable(op, tx);
            }
        },
    };
    let secret = match std::fs::read_to_string(paths.root.join("handoff").join("pairing.key")) {
        Ok(s) => s.trim().to_string(),
        Err(_) => {
            log(
                &paths,
                "no pairing key (coordinator not running); unavailable",
            );
            return unavailable(op, tx);
        }
    };
    let name = match pipe_name() {
        Ok(n) => n,
        Err(_) => return unavailable(op, tx),
    };
    let mut client = match PipeClient::connect(&name) {
        Ok(c) => c,
        Err(_) => {
            log(&paths, "pipe connect failed; unavailable");
            return unavailable(op, tx);
        }
    };
    match client.pair(&secret, &caller) {
        Ok(true) => {}
        _ => {
            log(&paths, "pairing refused; unavailable");
            return unavailable(op, tx);
        }
    }
    if host_version_mismatch(&mut client) {
        log(
            &paths,
            "coordinator expects a different host build; answering host_version_mismatch and exiting for a respawn",
        );
        EXIT_AFTER_REPLY.store(true, Ordering::SeqCst);
        return json!({"v": 1, "op": op, "tx": tx, "status": "host_version_mismatch"});
    }
    match client.request(req) {
        Ok(resp) => resp,
        Err(_) => {
            log(&paths, "pipe request failed; unavailable");
            unavailable(op, tx)
        }
    }
}

fn bridge(invocation: Option<BrowserInvocation>) {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    loop {
        let req = match read_frame(&mut input) {
            Ok(Some(v)) => v,
            _ => return,
        };
        let resp = handle(&req, &invocation);
        if write_frame(&mut output, &resp).is_err() {
            return;
        }
        if EXIT_AFTER_REPLY.load(Ordering::SeqCst) {
            return;
        }
    }
}

/// Ask the coordinator which host build it expects: the hello reply
/// carries the SHA-256 of the host exe beside the app, recorded at app
/// start. A shadow still running from before an update hashes
/// differently; it must answer `host_version_mismatch` and exit so the
/// browser respawns the registered (new) host instead of serving as a
/// stale protocol peer (Jax P1). A reply without the field (dev or
/// portable layouts with no sibling host exe) means no check.
fn host_version_mismatch(client: &mut PipeClient) -> bool {
    let hello = json!({"v": 1, "op": "hello"});
    let Ok(resp) = client.request(&hello) else {
        return false;
    };
    let Some(expected) = resp.get("host_sha256").and_then(Value::as_str) else {
        return false;
    };
    own_sha256().is_some_and(|own| own != expected)
}

/// This process's own exe SHA-256, computed once.
fn own_sha256() -> Option<String> {
    static OWN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    OWN.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let bytes = std::fs::read(exe).ok()?;
        Some(shadow::sha256_hex(&bytes))
    })
    .clone()
}

/// `udm-host --quit-app`: the installer's speaker for the pipe `quit`
/// op (installer/host package unit 2). Pairs under the installer
/// caller identity - the only identity the app accepts the op from -
/// sends the op, then waits on the app process handle for the grace
/// window (Jax: 5-8 s, flush-gated). Exit codes are the installer
/// contract stated in the module docs: 0 exited, 3 still running,
/// 1 could not be asked.
fn quit_app() -> i32 {
    let paths = match Paths::discover() {
        Ok(p) => p,
        Err(_) => return 1,
    };
    let secret = match std::fs::read_to_string(paths.root.join("handoff").join("pairing.key")) {
        Ok(s) => s.trim().to_string(),
        Err(_) => {
            log(&paths, "quit-app: no pairing key (app not running)");
            return 1;
        }
    };
    let name = match pipe_name() {
        Ok(n) => n,
        Err(_) => return 1,
    };
    let mut client = match PipeClient::connect(&name) {
        Ok(c) => c,
        Err(_) => {
            log(&paths, "quit-app: pipe connect failed (app not running)");
            return 1;
        }
    };
    match client.pair(&secret, usagi::handoff_pipe::INSTALLER_CALLER) {
        Ok(true) => {}
        _ => {
            log(&paths, "quit-app: pairing refused");
            return 1;
        }
    }
    let resp = match client.request(&json!({"v": 1, "op": "quit"})) {
        Ok(r) => r,
        Err(_) => {
            log(&paths, "quit-app: quit request failed");
            return 1;
        }
    };
    if resp.get("status").and_then(Value::as_str) != Some("ok") {
        log(&paths, "quit-app: app refused the quit op");
        return 1;
    }
    let pid = resp.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
    log(&paths, "quit-app: app accepted, waiting for exit");
    if wait_for_exit(pid, 8_000) {
        0
    } else {
        log(&paths, "quit-app: app still running after the grace window");
        3
    }
}

/// Wait until `pid` exits or `timeout_ms` passes; true = exited.
/// Windows: WaitForSingleObject on the process handle (Jax: handle
/// wait, never tasklist polling). A process that cannot be opened is
/// already gone, which counts as exited.
#[cfg(windows)]
fn wait_for_exit(pid: u32, timeout_ms: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return true;
        }
        let rc = WaitForSingleObject(handle, timeout_ms);
        let _ = CloseHandle(handle);
        rc == WAIT_OBJECT_0
    }
}

/// Non-Windows builds are development-only: the quit ack means the
/// app has committed to exit, so there is nothing further to wait on.
#[cfg(not(windows))]
fn wait_for_exit(_pid: u32, _timeout_ms: u32) -> bool {
    true
}
