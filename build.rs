//! Build script for `waterui-winui`.
//!
//! On Windows targets it generates `src/bindings.rs` into `OUT_DIR`; the
//! crate `include!`s it, so generated output — and the Windows App SDK
//! `.winmd` metadata it reads — never lives in the repository (#93).
//!
//! With the `self-contained` feature, stages the Windows App Runtime next to
//! the produced binaries via `windows-reactor-setup` and embeds the marker
//! manifest that `bootstrap` uses to recognize the staged runtime. The package
//! has a bin target (`src/bin/smoke.rs`) so the `rustc-link-arg-bins`
//! instructions emitted by `as_self_contained` are valid.

use std::path::PathBuf;

#[path = "build/bindgen.rs"]
mod bindgen;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(waterui_feature, values(any()))");

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));

    #[cfg(feature = "self-contained")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_reactor_setup::as_self_contained();
        stage_self_contained_manifest(&out_dir);
    }

    for input in [
        "build/runtime.txt",
        "build/controls.txt",
        "build/extras.rdl",
        "build.rs",
    ] {
        println!("cargo::rerun-if-changed={input}");
    }

    let manifest =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let output = out_dir.join("bindings.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        // The library is `#![cfg(target_os = "windows")]`, so the include is
        // stripped on every other target; an empty file keeps it cheap.
        std::fs::write(&output, "// not a Windows target\n").expect("write stub bindings.rs");
        return;
    }

    // Forward `waterui-core`'s enabled feature markers as `waterui_feature`
    // cfgs so `impl NativeBackend for WinUiRenderer` matches the trait
    // definition generated in `waterui-backend-core`.
    let features = std::env::var("DEP_WATERUI_FEATURES").unwrap_or_default();
    for feature in features.split(',').filter(|feature| !feature.is_empty()) {
        println!("cargo::rustc-cfg=waterui_feature=\"{feature}\"");
    }

    // The pinned package content is immutable, so a hash-verified copy in
    // OUT_DIR satisfies every later build in this target dir.
    let nupkg_cache = out_dir.join(format!(
        "Microsoft.WindowsAppSDK.Runtime-{}.nupkg",
        bindgen::WASDK_VERSION
    ));
    let nupkg = std::fs::read(&nupkg_cache)
        .ok()
        .filter(|cached| bindgen::verify_nupkg(cached))
        .unwrap_or_else(|| {
            let bytes = bindgen::download_nupkg().expect("WASDK nupkg download");
            std::fs::write(&nupkg_cache, &bytes).expect("cache WASDK nupkg");
            bytes
        });

    let winmd_dir = out_dir.join("winmd");
    bindgen::extract_winmds(&nupkg, &winmd_dir).expect("extract WASDK winmds");
    bindgen::compile_extras(
        &manifest.join("build/extras.rdl"),
        &winmd_dir.join("extras.winmd"),
    )
    .expect("compile extras.rdl");
    bindgen::generate(
        &winmd_dir,
        &[
            manifest.join("build/runtime.txt"),
            manifest.join("build/controls.txt"),
        ],
        &output,
    );
}

#[cfg(feature = "self-contained")]
fn stage_self_contained_manifest(out_dir: &std::path::Path) {
    // Downstream binaries (such as generated preview runners without their own
    // `build.rs`) do not receive `cargo:rustc-link-arg-bins` from this crate.
    // Copy the generated activation manifest beside the staged Windows App
    // Runtime DLLs so `bootstrap` can activate it via `CreateActCtxW`.
    let Some(profile_dir) = profile_dir_from_out(out_dir) else {
        return;
    };
    let src = out_dir.join("app.manifest");
    if !src.is_file() {
        return;
    }
    let dst = profile_dir.join("waterui-winui-self-contained.manifest");
    std::fs::copy(&src, &dst).unwrap_or_else(|error| {
        panic!(
            "failed to stage self-contained manifest {} -> {}: {error}",
            src.display(),
            dst.display()
        )
    });
}

#[cfg(feature = "self-contained")]
fn profile_dir_from_out(out_dir: &std::path::Path) -> Option<PathBuf> {
    out_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(|build_dir| build_dir.parent().map(std::path::Path::to_path_buf))
}
