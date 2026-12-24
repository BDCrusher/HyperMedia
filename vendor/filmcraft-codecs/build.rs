use std::{env, fs, path::PathBuf};
fn main() {
    println!("cargo:rustc-check-cfg=cfg(directlook_dav1d)");
    println!("cargo:rerun-if-env-changed=DIRECTLOOK_DAV1D_INCLUDE");
    println!("cargo:rerun-if-env-changed=DIRECTLOOK_DAV1D_ARCHIVE");
    println!("cargo:rerun-if-changed=src/dav1d_bridge.c");
    if env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-msvc") { return; }
    let (inc, lib) = match (env::var_os("DIRECTLOOK_DAV1D_INCLUDE"), env::var_os("DIRECTLOOK_DAV1D_ARCHIVE")) {
        (None, None) => return,
        (Some(i), Some(l)) => (PathBuf::from(i), PathBuf::from(l)),
        _ => panic!("Set both dav1d build paths together"),
    };
    println!("cargo:rerun-if-changed={}", inc.join("dav1d").display());
    println!("cargo:rerun-if-changed={}", lib.display());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::copy(&lib, out.join("directlook_dav1d_native.lib")).expect("verified MSVC dav1d archive");
    cc::Build::new().static_crt(true).include(inc).include(lib.parent().unwrap().parent().unwrap().join("include/dav1d")).file("src/dav1d_bridge.c").compile("directlook_dav1d_bridge");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=directlook_dav1d_native");
    println!("cargo:rustc-cfg=directlook_dav1d");
}

