---
name: android
description: Build, install, run, debug and drive Motif on the user's Android phone (APK builds, adb, logcat, WebView DevTools). Use for any phone build or phone test.
---

# Motif on Android

The phone is the user's daily player: the verify skill's rules apply (no
`monkey`, no volume or settings changes, scripts only on a test page).

## Before building

- Needs the SDK, NDK and Rust Android targets, with `ANDROID_HOME`, `NDK_HOME`
  and `JAVA_HOME` set. libopus's CMake build also needs `ANDROID_NDK_ROOT`.
- The YouTube source's rquickjs generates bindings with the NDK's libclang, so
  both `tauri android` commands need, with `T=$NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64`:
  `LIBCLANG_PATH=$T/lib BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--target=aarch64-linux-android26 -I$T/lib/clang/21/include --sysroot=$T/sysroot"`.
- Each debug APK build writes several GB to a low-endurance SSD. Build only
  when a desktop or browser check can't answer the question, and batch fixes
  before rebuilding. In a worktree, `scripts/seed-build.sh --android` first.

## Build and install (64-bit phone, USB debugging on)

Debug builds are `io.github.mgwabel.motif.dev` (add-on `….ytdlp.dev`), so they
sit next to the release app (`io.github.mgwabel.motif`, #431) and never touch
its data. Release builds and tags: README "Releasing Android". Pairing links
name the release package and both apps take `motif://` links, so to test
pairing on a dev build, have the release app uninstalled.

```bash
ANDROID_NDK_ROOT=$NDK_HOME npm run tauri android build -- --debug --apk --target aarch64
adb install -r apps/desktop/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
adb shell am start -n io.github.mgwabel.motif.dev/io.github.mgwabel.motif.MainActivity
```

`ANDROID_NDK_ROOT=$NDK_HOME npm run tauri android dev` runs it with hot reload.

On a fresh install, Settings → Library → Allow All files access opens the
system toggle; "Add folder" then uses the system folder picker.

## Logs

`adb logcat --pid=$(adb shell pidof io.github.mgwabel.motif.dev)`; the engine's
tracing is tagged `RustStdoutStderr`.

## WebView DevTools (debug builds)

```bash
adb forward tcp:9333 localabstract:webview_devtools_remote_$(adb shell pidof io.github.mgwabel.motif.dev)
adb reverse tcp:5182 tcp:5182      # the phone reaches your dev server
```

Then `chrome://inspect`, or `CDP=http://127.0.0.1:9333 node scripts/landing.mjs http://localhost:5182`
(also `scripts/jank.mjs`). A locked or hidden phone pauses the WebView.
Scripts act only on the dev server's page, never the app's own page or its
storage (it holds the user's engines and tokens), and go back to the app's
page when done. A test engine on the phone: `adb forward tcp:7799 tcp:7700`
and `soak.mjs` with `ATTACH`/`ADB_PID` (see the script).

## The yt-dlp add-on

`apps/ytdlp-addon` is a separate Android app: `./gradlew assembleDebug` there.
