//! The TV's libraries are opened at run time: nothing links against them, so the app starts (and the simulator
//! builds) without them.

use std::ffi::{CStr, CString, c_void};

use anyhow::{Result, bail};

pub struct Library(*mut c_void);

// a dlopen handle is process-wide
unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    pub fn open(name: &str) -> Result<Library> {
        let cname = CString::new(name)?;
        let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if handle.is_null() {
            bail!("dlopen {name}: {}", last_error());
        }
        Ok(Library(handle))
    }

    /// Opens `name` only if it exports `symbol`: probed privately first (`RTLD_LOCAL`), so a library of the wrong kind
    /// (say a symlink to another Widevine build) never lends its symbols to the ones loaded after it, then made
    /// global like [`Library::open`].
    pub fn open_with(name: &str, symbol: &str) -> Result<Library> {
        let cname = CString::new(name)?;
        let probe = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if probe.is_null() {
            bail!("dlopen {name}: {}", last_error());
        }
        let csymbol = CString::new(symbol)?;
        if unsafe { libc::dlsym(probe, csymbol.as_ptr()) }.is_null() {
            let error = last_error();
            unsafe { libc::dlclose(probe) };
            bail!("{name} isn't the right library: dlsym {symbol}: {error}");
        }
        let global = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL | libc::RTLD_NOLOAD) };
        if global.is_null() {
            // still usable through the private handle
            return Ok(Library(probe));
        }
        unsafe { libc::dlclose(probe) };
        Ok(Library(global))
    }

    /// A function pointer of type `T` (an `unsafe extern "C" fn`) for `symbol`.
    pub unsafe fn get<T: Copy>(&self, symbol: &str) -> Result<T> {
        assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
        let cname = CString::new(symbol)?;
        let pointer = unsafe { libc::dlsym(self.0, cname.as_ptr()) };
        if pointer.is_null() {
            bail!("dlsym {symbol}: {}", last_error());
        }
        Ok(unsafe { std::mem::transmute_copy(&pointer) })
    }
}

fn last_error() -> String {
    let error = unsafe { libc::dlerror() };
    if error.is_null() { "unknown error".to_string() } else { unsafe { CStr::from_ptr(error) }.to_string_lossy().into_owned() }
}
