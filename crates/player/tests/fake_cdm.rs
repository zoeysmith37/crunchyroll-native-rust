//! cdm.rs against a stand-in for LG's Widevine library (tests/fake_cdm/fake_cdm.cpp), on a computer. Skipped unless
//! `CRUNCHY_FAKE_CDM` names the built library: `tools/test-fake-cdm.sh` builds it and runs this.

#![cfg(target_os = "linux")]

use std::ffi::CString;
use std::time::Duration;

use crunchy_player::Subsample;
use crunchy_player::cdm::{Backend, Encrypted, PipelineDrm, Scheme, Widevine};

const KEY_ID: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

fn counter(library: &str, name: &str) -> i32 {
    let library = CString::new(library).unwrap();
    let handle = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD) };
    assert!(!handle.is_null(), "the fake library isn't loaded");
    let name = CString::new(name).unwrap();
    let symbol = unsafe { libc::dlsym(handle, name.as_ptr()) };
    assert!(!symbol.is_null());
    let function: unsafe extern "C" fn() -> i32 = unsafe { std::mem::transmute(symbol) };
    unsafe { function() }
}

fn sample<'a>(data: &'a [u8], iv: &'a [u8], subsamples: &'a [Subsample], video: bool) -> Encrypted<'a> {
    Encrypted {
        data,
        scheme: Scheme::Cenc,
        key_id: &KEY_ID,
        iv,
        subsamples,
        pattern: (0, 0),
        timestamp_us: 40_000,
        video,
    }
}

#[test]
fn a_whole_session_on_the_fake_wrapper() {
    let Ok(library) = std::env::var("CRUNCHY_FAKE_CDM") else {
        eprintln!("CRUNCHY_FAKE_CDM not set: skipped (tools/test-fake-cdm.sh runs it)");
        return;
    };
    // what drm.json's "library" would do, through the environment
    unsafe { std::env::set_var("CRUNCHY_CDM_LIBRARY", &library) };

    assert_eq!(Widevine::backend().unwrap(), Backend::Wrapper, "a library named *wrapper* is the newer backend");
    assert_eq!(Widevine::version().unwrap(), "fake-17.1.1");
    assert_eq!(counter(&library, "fake_cdm_module_initialized"), 1, "InitializeCdmModule_10 is called once");
    assert_eq!(
        Widevine::pipeline_drm(),
        PipelineDrm { svp_version: Some(40), drm_type: Some("WIDEVINE_MODULAR".into()) },
        "the wrapper's samples go to the secure video path"
    );

    let mut cdm = Widevine::new().expect("the CDM initializes (the answer comes from another thread)");
    assert_eq!(counter(&library, "fake_cdm_initialize_secure"), 1, "the wrapper is asked for hardware-secure codecs");

    assert!(cdm.set_server_certificate(&[]).is_err(), "a rejected promise is an error");
    cdm.set_server_certificate(b"certificate").expect("a resolved promise");
    assert_eq!(cdm.license_request(b"pssh").unwrap(), b"challenge");
    let keys = cdm.update(b"license").unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].id, KEY_ID);
    assert_eq!(keys[0].status, 0);

    let data = b"0123456789abcdef0123456789abcdef";
    let iv = [7u8; 8];
    let subsamples = [Subsample { clear: 4, cipher: 28 }];
    let video = cdm.decrypt(&sample(data, &iv, &subsamples, true)).unwrap();
    assert_eq!(&video[..4], b"ibpi", "video is serialized for the secure path");
    assert_eq!(&video[4..], data);
    let audio = cdm.decrypt(&sample(data, &iv, &subsamples, false)).unwrap();
    assert_eq!(audio, data, "audio comes back clear");

    // from several threads at once: still one at a time on the CDM's thread
    let cdm = std::sync::Arc::new(std::sync::Mutex::new(cdm));
    let workers: Vec<_> = (0..4)
        .map(|index| {
            let cdm = cdm.clone();
            std::thread::spawn(move || {
                for _ in 0..50 {
                    let out = cdm.lock().unwrap().decrypt(&sample(data, &iv, &subsamples, index % 2 == 0)).unwrap();
                    assert_eq!(out.len(), data.len() + if index % 2 == 0 { 4 } else { 0 });
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }

    // the renewal timer and the output protection answer come back as calls of their own
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(counter(&library, "fake_cdm_timers_fired"), 1, "TimerExpired reached the CDM");
    assert_eq!(counter(&library, "fake_cdm_output_protection_answers"), 1, "output protection was answered");

    let cdm = std::sync::Arc::try_unwrap(cdm).ok().unwrap().into_inner().unwrap();
    drop(cdm);
    // a second instance, as the next episode makes
    let mut next = Widevine::new().unwrap();
    assert_eq!(next.license_request(b"pssh").unwrap(), b"challenge");
    drop(next);

    assert_eq!(counter(&library, "fake_cdm_violations"), 0, "every call came from the CDM's own thread, correctly");
}
