#!/usr/bin/env python3
"""Check direct Cargo features and build-helper behavior without building the app."""
import json
import plistlib
from pathlib import Path
import subprocess
import tempfile

from build_preflight_hints import documented_defaults

ROOT = Path(__file__).resolve().parents[1]
APPLE = {"block2", "security-framework"}
SYMBOL = "cargo:rustc-env=AIVTUBER_CAMERA_HELPER_PATH="
DARWIN = 'cfg(target_os = "macos")'


def check_direct_features(package):
    features = package["features"]
    if features["default"] != [] or features["macos-camera"] != []:
        raise ValueError("default must stay feature-free and camera remains opt-in")
    syphon = features["syphon"]
    aliases = {dep["rename"] or dep["name"]: dep for dep in package["dependencies"]}
    if not syphon or not all(item.startswith("dep:") for item in syphon):
        raise ValueError("Syphon must explicitly activate optional dependencies")
    for item in syphon:
        dep = aliases[item.removeprefix("dep:")]
        if dep["target"] != DARWIN or not dep["optional"]:
            raise ValueError("Syphon dependency is not optional and macOS-only")
    for dep in package["dependencies"]:
        name = dep["name"]
        if (name.startswith(("objc2", "apple-sdk", "swift")) or name in APPLE) and dep["target"] != DARWIN:
            raise ValueError("Apple dependency is not macOS-only")
    # Empty default closure: no feature edges can reach Syphon. Verify
    # that dependencies enabled without features do not indirectly attach a
    # Syphon feature request at this declaration boundary.
    for dep in package["dependencies"]:
        if not dep["optional"] and "syphon" in dep.get("features", []):
            raise ValueError("standard direct dependency requests Syphon")
    return {"linux_default_syphon": False, "windows_default_syphon": False,
            "scope": "cargo_direct_declarations_only"}


def bundle_minimum_claim(info):
    value = info.get("LSMinimumSystemVersion")
    if not isinstance(value, str) or not value or not all(
            part.isascii() and part.isdecimal() for part in value.split(".")):
        raise ValueError("missing or invalid macOS bundle declaration")
    return {"bundle_declared_minimum": value, "signed_native_launch_verified": False}


def check():
    meta = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"],
        text=True, cwd=ROOT,
    )
    package = next(p for p in json.loads(meta)["packages"]
                   if Path(p["manifest_path"]).resolve() == ROOT / "Cargo.toml")
    documented_defaults((ROOT / "docs/COMPATIBILITY-EVIDENCE.md").read_text(encoding="utf-8"),
                        package["features"]["default"])
    direct = check_direct_features(package)
    print(json.dumps(direct, sort_keys=True))
    with (ROOT / "assets/macos/Info.plist").open("rb") as source:
        print(json.dumps(bundle_minimum_claim(plistlib.load(source)), sort_keys=True))
    with tempfile.TemporaryDirectory() as tmp:
        binary = str(Path(tmp) / "build-helper")
        subprocess.run(["rustc", "--edition=2024", "build.rs", "-o", binary], cwd=ROOT, check=True)
        cases = [
            ("Linux default", "linux", "x86_64-unknown-linux-gnu", False),
            ("Linux explicitly selecting camera", "linux", "x86_64-unknown-linux-gnu", True),
            ("Windows default", "windows", "x86_64-pc-windows-msvc", False),
            ("Windows explicitly selecting camera", "windows", "x86_64-pc-windows-msvc", True),
            ("macOS Apple Silicon default", "macos", "aarch64-apple-darwin", False),
            ("macOS Intel default", "macos", "x86_64-apple-darwin", False),
            ("Linux ARM default", "linux", "aarch64-unknown-linux-gnu", False),
            ("non-macOS host targeting macOS", "macos", "x86_64-unknown-linux-gnu", True),
        ]
        for label, target, host, camera in cases:
            env = {"CARGO_CFG_TARGET_OS": target, "HOST": host, "SDKROOT": "/nonexistent-sdk"}
            if camera:
                env["CARGO_FEATURE_MACOS_CAMERA"] = "1"
            proc = subprocess.run([binary], env=env, capture_output=True, text=True, check=True)
            paths = [line.removeprefix(SYMBOL) for line in proc.stdout.splitlines()
                     if line.startswith(SYMBOL)]
            if paths != [""]:
                raise ValueError(f"{label}: unexpected native camera helper")
            if ("cargo:rerun-if-env-changed=SDKROOT" in proc.stdout) != camera:
                raise ValueError(f"{label}: unintended SDK-related configuration")
    print(f"OK: direct Cargo feature declarations and {len(cases)} simulated build-helper cases")
    print("Not a native Linux/Windows app build or desktop test, or macOS camera/Syphon test.")


if __name__ == "__main__":
    check()
