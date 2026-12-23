use std::env;
use std::path::PathBuf;
use std::process::Command;

fn is_safe_build_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn main() {
    println!("cargo:rerun-if-env-changed=AIVTUBER_BUILD_NAMESPACE");
    if let Some(namespace) = env::var_os("AIVTUBER_BUILD_NAMESPACE") {
        let namespace = namespace.to_str().expect("build namespace must be UTF-8");
        assert!(
            (1..=32).contains(&namespace.len())
                && namespace.as_bytes()[0].is_ascii_lowercase()
                && namespace.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
            "build namespace must start with a lowercase letter and contain only lowercase ASCII letters, digits, or hyphens",
        );
        println!("cargo:rustc-env=AIVTUBER_INSTANCE_NAMESPACE={namespace}");
    } else {
        println!("cargo:rustc-env=AIVTUBER_INSTANCE_NAMESPACE=");
    }
    println!("cargo:rerun-if-env-changed=AIVTUBER_BUILD_ID");
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_MACOS_CAMERA");
    let camera_helper = if env::var_os("CARGO_FEATURE_MACOS_CAMERA").is_some() {
        println!("cargo:rerun-if-env-changed=SDKROOT");
        build_macos_camera_helper()
    } else {
        None
    };
    let build_id = env::var("AIVTUBER_BUILD_ID")
        .ok()
        .filter(|value| is_safe_build_id(value));
    println!(
        "cargo:rustc-env=AIVTUBER_BUILD_ID={}",
        build_id.as_deref().unwrap_or("")
    );
    println!(
        "cargo:rustc-env=AIVTUBER_CAMERA_HELPER_PATH={}",
        camera_helper.unwrap_or_default().display()
    );
}

fn build_macos_camera_helper() -> Option<PathBuf> {
    println!("cargo:rerun-if-changed=assets/macos/camera_tracker.swift");
    if env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("macos")
        || !env::var("HOST").is_ok_and(|host| host.contains("apple-darwin"))
    {
        return None;
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR")?);
    let source = manifest_dir.join("assets/macos/camera_tracker.swift");
    let output = PathBuf::from(env::var_os("OUT_DIR")?).join("aivtuber-camera-tracker");
    let status = Command::new("/usr/bin/swiftc")
        .args([
            "-O",
            "-parse-as-library",
            "-framework",
            "AVFoundation",
            "-framework",
            "Vision",
        ])
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .status()
        .unwrap_or_else(|error| {
            panic!("Could not invoke Swift to build the opt-in camera helper: {error}")
        });
    if !status.success() {
        panic!("Swift camera helper compilation failed with status {status}");
    }
    Some(output)
}
