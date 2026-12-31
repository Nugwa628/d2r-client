fn main() {
    // Without a rerun-if-changed line Cargo reruns this script after any change in the package, and every
    // target that depends on it (the d2r_client_core library and the bin) rebuilds. It only reads the
    // configuration Cargo passes in its environment, which reruns it on change anyway.
    println!("cargo:rerun-if-changed=build.rs");
    private_overlay();
    world_host();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // The connected render host initializes on the event-loop (main) thread. Reserve 64 MB of address space
        // for its startup path and keep the initial committed stack at one page. The linker sets it, so the exe the
        // build writes is the one the gate stages and the package ships (no editbin step after the build).
        println!("cargo:rustc-link-arg-bin=d2r-client=/STACK:67108864,4096");
    }
}

/// `d2r_world_host`: the connected render host (feature `world`) runs on the platforms the engine's world host
/// supports, Windows (DX12), Linux (Vulkan) and macOS (Metal). Source gates name this cfg instead of `all(windows, feature = "world")`.
/// The Windows-only parts (diagnostics, Win32 window placement) keep `windows` in their own gates.
fn world_host() {
    println!("cargo:rustc-check-cfg=cfg(d2r_world_host)");
    let world = std::env::var_os("CARGO_FEATURE_WORLD").is_some();
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if world && (os == "windows" || os == "linux" || os == "macos") {
        println!("cargo:rustc-cfg=d2r_world_host");
    }
}

/// The private test overlay: tests and diagnostics that read private data live in the gitignored
/// `.workspace/private` tree of the checkout, at the path of the public file that includes them. Each public
/// hook is `#[cfg(d2r_private_overlay)] include!(...)`. The cfg is set when the overlay's manifest
/// (`.workspace/private/MANIFEST.sha256`, written by `tools/private_overlay.py`) exists, unless
/// `D2R_PRIVATE_OVERLAY=off`. Without it the hooks compile out and the public build is complete on its own.
fn private_overlay() {
    println!("cargo:rustc-check-cfg=cfg(d2r_private_overlay)");
    // A missing path in rerun-if-changed would rerun the script on every build, so only an existing manifest is
    // watched. Builders set D2R_PRIVATE_OVERLAY (the manifest hash or `absent`) to rerun it when the overlay
    // appears or goes away.
    println!("cargo:rerun-if-env-changed=D2R_PRIVATE_OVERLAY");
    let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let manifest = root.join(".workspace/private/MANIFEST.sha256");
    let off = std::env::var("D2R_PRIVATE_OVERLAY").is_ok_and(|v| v == "off");
    if manifest.is_file() {
        println!("cargo:rerun-if-changed={}", manifest.display());
        if !off {
            println!("cargo:rustc-cfg=d2r_private_overlay");
            return;
        }
    }
    println!("cargo:warning=private test overlay not used (.workspace/private): its tests and diagnostics are compiled out");
}
