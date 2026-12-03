//! Exports the D3D12 Agility SDK symbols (`src/agility.rs`) from the
//! `victory` exe: an exe exports nothing by default, and `/EXPORT` also
//! keeps both through LTO and dead-code stripping.
//!
//! `d3d12.dll` reads them when it loads, so it is delay-loaded: it loads at
//! the first D3D12 call, after `agility::declare` has settled the version.

/// The cargo profile this build is made with: the folder above `build` in
/// `OUT_DIR` (`<target>/<profile>/build/<crate>/out`), and the compiler's
/// version, for `victory build-info`.
fn identify() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let profile = out
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=VICTORY_BUILD_PROFILE={profile}");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let version = std::process::Command::new(rustc)
        .arg("-V")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=VICTORY_RUSTC={version}");
}

fn main() {
    identify();
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc");
    if msvc {
        for symbol in ["D3D12SDKVersion", "D3D12SDKPath"] {
            println!("cargo:rustc-link-arg-bins=/EXPORT:{symbol},DATA");
        }
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
}
