//! Exports the luna fallback's symbols on the TV (src/luna.rs), and embeds the icon set: Framework7 Icons (assets/icons/open-icons.json, MIT), or with `CRUNCHY_ICONS=sf` Apple's SF
//! Symbols as the web app generates them (assets/icons/sf-symbols.json, local only: Apple's license keeps them out
//! of anything distributed) when that file is there.

use std::path::Path;

fn main() {
    // the luna registration fallback (src/luna.rs): the binary's LSRegister has to be in its dynamic symbol table to
    // be found before libluna-service2's. Zig's linker (cargo zigbuild) takes no --export-dynamic-symbol, so every
    // global symbol is exported: Rust's are mangled, aws-lc's and ring's prefixed, so none can stand in for a
    // library's.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux") {
        // (all of the package's targets, so the test build of the binary has them too)
        println!("cargo:rustc-link-arg=-Wl,--export-dynamic");
    }
    let icons = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icons");
    let (sf, open) = (icons.join("sf-symbols.json"), icons.join("open-icons.json"));
    println!("cargo:rerun-if-changed={}", sf.display());
    println!("cargo:rerun-if-changed={}", open.display());
    println!("cargo:rerun-if-env-changed=CRUNCHY_ICONS");
    let want_sf = std::env::var("CRUNCHY_ICONS").is_ok_and(|value| value == "sf");
    let source = if want_sf && sf.exists() { sf } else { open };
    let json = std::fs::read_to_string(&source).unwrap_or_else(|_| "{\"glyphs\":{}}".to_string());
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("icons.json");
    std::fs::write(out, json).unwrap();
}
