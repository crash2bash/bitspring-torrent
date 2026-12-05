//! The four C functions of include/bitspring_torrent.h.
//!
//! Nothing here may unwind into Swift or C#: every entry point runs under `catch_unwind` and
//! turns whatever went wrong into an error (a panic crossing a C frame aborts the process).
//!
//! Strings go both ways as NUL-terminated UTF-8. What Rust hands the app is the app's until it
//! gives it back to `bst_free`; what the app hands Rust is only borrowed for the call.

use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, OnceLock};

use torrent_engine::{Engine, Paths};

/// The engine and the runtime its tasks run on, for the rest of the process.
struct Door {
    engine: Arc<Engine>,
    rt: tokio::runtime::Runtime,
}

static DOOR: OnceLock<Door> = OnceLock::new();

/// An error as the app reads it: a JSON string.
fn error(message: impl std::fmt::Display) -> String {
    serde_json::to_string(&message.to_string()).unwrap_or_else(|_| "\"error\"".to_owned())
}

/// JSON for the app, to come back through `bst_free`. JSON never holds a NUL byte (one inside
/// a string is written `\u0000`): the fallback only keeps this from giving NULL.
fn to_c(json: String) -> *mut c_char {
    CString::new(json)
        .or_else(|_| CString::new(error("an answer with a NUL byte in it")))
        .unwrap_or_default()
        .into_raw()
}

/// # Safety
/// `s` is NULL or a NUL-terminated string that stays put for the call.
unsafe fn bytes<'a>(s: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: as the caller promises.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_bytes())
}

/// A path as the file system has it, or None for NULL or "".
///
/// # Safety
/// As for [`bytes`].
unsafe fn path(s: *const c_char) -> Option<PathBuf> {
    // SAFETY: as the caller promises.
    let b = unsafe { bytes(s) }.filter(|b| !b.is_empty())?;
    // On a Mac a path is the file system's own bytes; on Windows it is UTF-16, which the app
    // hands over as UTF-8 (it never holds anything UTF-8 cannot say but lone surrogates).
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(b)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(b).into_owned()))
    }
}

fn start(state: PathBuf, default_downloads: PathBuf) -> Result<(), String> {
    if DOOR.get().is_some() {
        return Err(error("the engine is started already"));
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("torrent-engine")
        .build()
        .map_err(error)?;
    let engine = rt
        .block_on(Engine::start(Paths {
            state,
            default_downloads,
        }))
        .map_err(|e| error(format!("{e:#}")))?;
    DOOR.set(Door { engine, rt })
        .map_err(|_| error("the engine is started already"))
}

/// Starts the engine with its state folder (settings, the list, resume data) and the folder
/// downloads go to on a first start. NULL when it started; otherwise the error, for `bst_free`.
///
/// # Safety
/// Both are NUL-terminated strings valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bst_start(
    state_dir: *const c_char,
    download_dir: *const c_char,
) -> *mut c_char {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: as bst_start's caller promises.
        let state = unsafe { path(state_dir) }.ok_or_else(|| error("state_dir is missing"))?;
        // SAFETY: as above.
        let downloads = unsafe { path(download_dir) }.unwrap_or_else(|| state.join("downloads"));
        start(state, downloads)
    }));
    match result {
        Ok(Ok(())) => ptr::null_mut(),
        Ok(Err(e)) => to_c(e),
        Err(_) => to_c(error("the engine broke while starting")),
    }
}

/// Runs a command with its arguments (a JSON object; NULL or "" for none). The answer or
/// the error as JSON, never NULL, for `bst_free`; `*ok` says which. Blocks until the command is
/// done: never on the main thread. Any number of threads may call it at once.
///
/// # Safety
/// `command` and `args_json` are NULL or NUL-terminated strings valid for the call; `ok` is
/// NULL or points to a bool.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bst_invoke(
    command: *const c_char,
    args_json: *const c_char,
    ok: *mut bool,
) -> *mut c_char {
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let door = DOOR
            .get()
            .ok_or_else(|| error("the engine is not started"))?;
        // SAFETY: as bst_invoke's caller promises.
        let command = unsafe { bytes(command) }
            .and_then(|b| std::str::from_utf8(b).ok())
            .ok_or_else(|| error("no command"))?;
        // SAFETY: as above.
        let args = match unsafe { bytes(args_json) } {
            None | Some(b"") => serde_json::Value::Object(Default::default()),
            Some(b) => serde_json::from_slice(b)
                .map_err(|e| error(format!("{command}: arguments that aren't JSON: {e}")))?,
        };
        // Calls that start tasks of their own find the runtime this way.
        let _inside = door.rt.enter();
        let value = crate::commands::run(&door.engine, &door.rt, command, args).map_err(error)?;
        serde_json::to_string(&value).map_err(error)
    }));
    let (answer, fine) = match result {
        Ok(Ok(json)) => (json, true),
        Ok(Err(e)) => (e, false),
        Err(_) => (error("the command broke"), false),
    };
    if !ok.is_null() {
        // SAFETY: as the caller promises.
        unsafe { *ok = fine };
    }
    to_c(answer)
}

/// Gives back a string `bst_start` or `bst_invoke` returned. NULL does nothing.
///
/// # Safety
/// `json` is NULL or a string one of them returned, not given back before.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bst_free(json: *mut c_char) {
    if !json.is_null() {
        // SAFETY: it came from CString::into_raw in to_c, once.
        drop(unsafe { CString::from_raw(json) });
    }
}

/// The app is about to quit: resume data is written, so the next start does not check the
/// files again.
#[unsafe(no_mangle)]
pub extern "C" fn bst_shutdown() {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(door) = DOOR.get() {
            door.rt.block_on(door.engine.shutdown());
        }
    }));
}
