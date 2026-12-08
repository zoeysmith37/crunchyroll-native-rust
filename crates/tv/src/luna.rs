//! A fallback for the Widevine wrapper's luna registration (webOS 23 and later).
//!
//! `libwidevine-wrapper.so` registers itself on the luna bus under a name of its own (`com.webos.widevine-wrapper.…`)
//! to reach the Widevine service. The TV's roles may not give that name to an app other than LG's own, and then the
//! registration fails and so does the CDM. The webOS DRM bridge project met this on webOS 25 and registers the wrapper
//! anonymously instead.
//!
//! The binary exports `LSRegister` and `LSRegisterPubPriv` (build.rs puts them in its dynamic symbol table), so every
//! library's calls to them come here first. Each call goes to libluna-service2 unchanged; only when one under the
//! wrapper's name is refused is it tried again anonymously. Nothing else changes: the app's own registration and
//! LG's media pipeline's pass straight through. `CRUNCHY_LUNA_FALLBACK=0` turns the retry off.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const LIBRARY: &str = "libluna-service2.so.3";
const WRAPPER_PREFIX: &[u8] = b"com.webos.widevine-wrapper.";

type Register = unsafe extern "C" fn(*const c_char, *mut *mut c_void, *mut c_void) -> bool;
type RegisterPubPriv = unsafe extern "C" fn(*const c_char, *mut *mut c_void, bool, *mut c_void) -> bool;
type ErrorCall = unsafe extern "C" fn(*mut c_void);

struct Luna {
    register: Option<Register>,
    register_pub_priv: Option<RegisterPubPriv>,
    error_free: Option<ErrorCall>,
    error_init: Option<ErrorCall>,
}

fn luna() -> &'static Luna {
    static LUNA: OnceLock<Luna> = OnceLock::new();
    LUNA.get_or_init(|| {
        let name = CString::new(LIBRARY).unwrap();
        // already loaded by whichever library is calling; this only finds it
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        let symbol = |symbol: &str| -> *mut c_void {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let symbol = CString::new(symbol).unwrap();
            // with the library's handle, its own definition (never ours)
            unsafe { libc::dlsym(handle, symbol.as_ptr()) }
        };
        unsafe {
            Luna {
                register: as_fn(symbol("LSRegister")),
                register_pub_priv: as_fn(symbol("LSRegisterPubPriv")),
                error_free: as_fn(symbol("LSErrorFree")),
                error_init: as_fn(symbol("LSErrorInit")),
            }
        }
    })
}

unsafe fn as_fn<T: Copy>(pointer: *mut c_void) -> Option<T> {
    (!pointer.is_null()).then(|| unsafe { std::mem::transmute_copy(&pointer) })
}

fn fallback_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("CRUNCHY_LUNA_FALLBACK").map_or(true, |value| value != "0"))
}

/// Whether a refused registration under `name` is tried again anonymously.
unsafe fn retry_anonymously(name: *const c_char) -> bool {
    !name.is_null() && unsafe { CStr::from_ptr(name) }.to_bytes().starts_with(WRAPPER_PREFIX) && fallback_enabled()
}

unsafe fn describe(name: *const c_char) -> String {
    if name.is_null() { "(anonymous)".into() } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned() }
}

/// Clears what the refused attempt left in `error`, so the retry starts from a clean one.
unsafe fn reset(error: *mut c_void) {
    if error.is_null() {
        return;
    }
    let luna = luna();
    unsafe {
        if let Some(free) = luna.error_free {
            free(error);
        }
        if let Some(init) = luna.error_init {
            init(error);
        }
    }
}

static LOGGED: AtomicBool = AtomicBool::new(false);

fn log_retry(name: &str, anonymous_ok: bool) {
    // once is enough: it's the same every playback
    if !LOGGED.swap(true, Ordering::Relaxed) || !anonymous_ok {
        eprintln!(
            "luna: registering as {name} was refused; anonymously instead: {}",
            if anonymous_ok { "ok" } else { "refused too" }
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn LSRegister(name: *const c_char, handle: *mut *mut c_void, error: *mut c_void) -> bool {
    let Some(register) = luna().register else { return false };
    if unsafe { register(name, handle, error) } {
        return true;
    }
    if !unsafe { retry_anonymously(name) } {
        return false;
    }
    unsafe { reset(error) };
    let ok = unsafe { register(std::ptr::null(), handle, error) };
    log_retry(&unsafe { describe(name) }, ok);
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn LSRegisterPubPriv(
    name: *const c_char,
    handle: *mut *mut c_void,
    public_bus: bool,
    error: *mut c_void,
) -> bool {
    let Some(register) = luna().register_pub_priv else { return false };
    if unsafe { register(name, handle, public_bus, error) } {
        return true;
    }
    if !unsafe { retry_anonymously(name) } {
        return false;
    }
    unsafe { reset(error) };
    let ok = unsafe { register(std::ptr::null(), handle, public_bus, error) };
    log_retry(&unsafe { describe(name) }, ok);
    ok
}

// keeps the exports referenced from main, so no optimization can drop them
#[used]
static KEEP: [unsafe extern "C" fn(*const c_char, *mut *mut c_void, *mut c_void) -> bool; 1] = [LSRegister];
#[used]
static KEEP_PUB_PRIV: [unsafe extern "C" fn(*const c_char, *mut *mut c_void, bool, *mut c_void) -> bool; 1] =
    [LSRegisterPubPriv];

#[cfg(test)]
mod tests {
    use std::ffi::CString;

    fn counter(library: &str, name: &str) -> i32 {
        let library = CString::new(library).unwrap();
        let handle = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD) };
        assert!(!handle.is_null(), "{library:?} isn't loaded");
        let name = CString::new(name).unwrap();
        let symbol = unsafe { libc::dlsym(handle, name.as_ptr()) };
        assert!(!symbol.is_null());
        let function: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(symbol) };
        unsafe { function() }
    }

    /// A fake wrapper that won't make a CDM unless it registers on (a fake) luna under its own name, which the fake
    /// bus refuses: the retry has to rescue it. Skipped unless `CRUNCHY_FAKE_LUNA_CDM` names that library
    /// (tools/test-fake-cdm.sh builds both and runs this).
    #[test]
    fn a_refused_wrapper_registration_is_retried_anonymously() {
        let Ok(library) = std::env::var("CRUNCHY_FAKE_LUNA_CDM") else {
            eprintln!("CRUNCHY_FAKE_LUNA_CDM not set: skipped (tools/test-fake-cdm.sh runs it)");
            return;
        };
        unsafe { std::env::set_var("CRUNCHY_CDM_LIBRARY", &library) };
        let cdm = crunchy_player::cdm::Widevine::new();
        assert!(cdm.is_ok(), "the CDM was made: {:?}", cdm.err());
        assert_eq!(counter("libluna-service2.so.3", "fake_luna_refused"), 1, "the wrapper's name was tried first");
        assert_eq!(counter("libluna-service2.so.3", "fake_luna_anonymous"), 1, "then anonymously");
        assert_eq!(counter("libluna-service2.so.3", "fake_luna_freed"), 1, "the refusal's error was freed");
    }
}
