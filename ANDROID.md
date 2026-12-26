# WezTerm Android (`wezterm-android`)

This repository is an Android-focused fork of [WezTerm](https://github.com/wezterm/wezterm). Desktop WezTerm remains upstream-compatible; the Android app lives under `android/`.

## Identity / rename map (scope A)

- Project/fork name: `wezterm-android`
- Android app label: `wezterm-android`
- Android applicationId: `org.wezterm`
- Android Rust crate/cdylib: `wezterm-android` → `libwezterm_android.so`
- Internal library crates (`wezterm-term`, `mux`, `portable-pty`, `config`, `wezterm-gui`, etc.) keep their names to preserve path dependencies and desktop builds.
- Desktop binaries (`wezterm`, `wezterm-gui`) are unchanged.

## Android architecture (agreed)

- Kotlin/AGP app (`android/`) with a `SurfaceView` and a custom in-app IME (no winit).
- Rust cdylib `wezterm-android` with JNI, a lifecycle-aware `SurfaceHost`, and one backend enum: Vulkan (ash, primary) or GLES (glow, fallback).
- No root; no Termux; proot-next (seccomp user notification, `PROOT_NO_PTRACE=1` where supported) for shells; rootfs per distro under `/data/data/org.wezterm/files/rootfs/<distro>/`.
- Distro switching is command-driven (`wezterm distro ...`) and uses Nix-style declarative generations + base-rootfs snapshots/health/rollback.
- Later integration: `wezterm-term`, `mux`, `portable-pty`, `config`, `wezterm-font` from this workspace; replace the hello-world renderer with a cell-grid renderer.

## Status

- Phase 1 (fork/branch/identity/docs): complete on branch `android`.
- Phase 2 scaffold (Android Gradle app + JNI `ANativeWindow` stub): complete; `assembleDebug` succeeds. `libwezterm_android.so` is built with `cargo ndk` and copied into `jniLibs` locally (not tracked; CI builds it).
- Phase 2 rendering (Vulkan/GLES triangle): next.
- Phase 3 (PTY + proot-next echo), Phase 4 (WezTerm core/cell rendering), Phase 5 (input/IME/config/SSH/distro switching), Phase 6 (CI/verification): separate plans.

See `docs/superpowers/plans/2026-12-26-wezterm-android-fork.md`.

## Device profile

- `minSdk` 24, `targetSdk` 28, `maxSdkVersion` 36 (manifest), versionName `0.0.1`.
- Activity runs fullscreen with status bar and navigation hidden: `FLAG_FULLSCREEN` plus, on API 30+, `WindowInsetsControllerCompat` hiding system bars (transient bars on swipe), and legacy immersive sticky flags below 30.
- The `SurfaceView` fills the window with `MATCH_PARENT` layout params.

## Build (Android)

```powershell
cd android
# build Rust cdylibs (cargo-ndk 4.1.2)
cargo ndk -t arm64-v8a -t x86_64 build --release
# copy libwezterm_android.so into app/src/main/jniLibs/<abi>/
C:\Android\gradle-8.9\bin\gradle.bat :app:assembleDebug
```

## Non-goals / constraints

- No winit, no Termux, no root, no Play Store publishing.
- Not a security boundary; proot-next confines paths, not privileges.
- Desktop WezTerm behavior remains the upstream baseline unless a task explicitly changes it.
