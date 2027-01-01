# Android app UI (Nirvana) — handoff notes

Owner: the UI thread (app look and feel: toolbar, omnibox, tabs, start page, menus, settings,
video player, theme, type, icons, motion). Engine internals belong to the other threads.

## Building an APK that carries the current engine (fixed 2027-01-01)

Until now a plain Gradle build (`./gradlew :app:assembleDebug`, or Android Studio's Build APK)
packaged whatever `libnirvana_engine.so` was left in `android/app/src/main/jniLibs/`. Only
`scripts/build_android.*` refreshed that file, and `jniLibs/` is git-ignored, so an APK built
after `git pull` ran the new Kotlin with an old engine.

- `android/app/build.gradle.kts`: task `buildEngine` runs
  `cargo ndk -t arm64-v8a -o src/main/jniLibs build --release -p nirvana_android --lib`
  before every `merge<Variant>JniLibFolders` (APK packaging only; Kotlin compiles, unit tests
  and lint don't run it). Cargo is incremental, so an unchanged engine costs seconds.
  `-PnirvanaEngine=prebuilt` skips it. `-PnirvanaAbis=x86_64` (or a comma list) picks ABIs.
- The engine carries its own commit and build time (`crates/nirvana_android/build.rs`,
  JNI `nativeEngineBuildId` on `EngineInfoKt`). Settings → About shows "Engine <commit> · built
  <time>" under the app version, and says when the engine is older than the app, predates build
  ids ("an old build from before Jan 2027") or is missing.

## CI: APK and emulator screenshots

`.github/workflows/android-apk.yml` runs on pushes to `main` and `ui/**` that touch the app or
the engine:
- **apk**: arm64 release engine + `assembleRelease` + Kotlin unit tests → artifact `nirvana-apk`.
  Kotlin/Gradle errors are also printed as `::error::` annotations.
- **screenshots**: x86_64 engine + APK on an API 35 emulator; `scripts/android_ui_shots.sh`
  takes home (light/dark), typing in the omnibox, a Wikipedia page, menu, tabs and settings →
  artifact `ui-screenshots`. Steps that don't happen are `::warning::` annotations.

Artifact downloads are not reachable from the agents' sandbox; Aryan downloads them from the
run page on GitHub (Actions → the run → Artifacts).
