# Milestone 4 Implementation Plan: Modular Chrome-Grade Android Browser UI & `@font-face` Engine Hook

> **For agentic workers:** Execute task-by-task in clean, well-factored modules with zero leftover prototype styling and full test/build verification.

**Goal:** Transform the Android browser shell from a 2,189-line monolithic `MainActivity.kt` into clean production packages (`ui/theme/`, `ui/chrome/`, `ui/tabs/`, `ui/sheets/`, `ui/home/`), add System Auto-Theme + Chrome-grade 2-column Visual Tab Switcher Grid with live rendered tab thumbnails + scroll-responsive chrome, and complete end-to-end `@font-face` TTF/OTF web font fetching & `FontSrc` security gating inside `crates/nirvana_android/src/engine.rs`.

---

## Task 1: End-to-End `@font-face` Fetching & Registration in `nirvana_net` + `nirvana_android`

1. `crates/nirvana_net/src/security.rs` & `crates/nirvana_net/src/sandbox.rs`:
   - Add `CspDirective::FontSrc` (`"font-src"`) and `RequestKind::Font` (`"font"`), permitting `data:` fonts cleanly under sandbox rules.
2. `crates/nirvana_android/src/engine.rs` (`fetch_web_fonts_from_sheets` helper):
   - Collect unique `FontFaceRule` entries across parsed external stylesheets (`css_vec` with base CSS URL) and inline `<style>` stylesheets (with document URL).
   - Resolve `.ttf`/`.otf` or `data:font/...;base64,...` URLs (ignoring `.woff`/`.woff2`/`.eot` cleanly or decoding raw `data:` bytes, bounded to max 8 web fonts per navigation, max 2 MB each, gated by `SecurityGate::check(RequestKind::Font, ...)` + `check_redirect(...)`).
   - Also keep `load_html` inline `<style>` `@font-face` working with `data:` font URLs via `try_register_data_font` so unit tests without HTTP sockets work deterministically!
   - Register decoded bytes via `nirvana_font::register_web_font(&rule.family, rule.weight, rule.italic, &bytes)`.
   - Add `crates/nirvana_android/tests/m4_webfont_engine_test.rs` testing that `<style>@font-face { font-family: 'CustomTest'; src: url('data:font/ttf;base64,...'); }</style>` loads through `NirvanaEngine::load_html` and resolves to the registered font face cleanly.

---

## Task 2: Unified System-Aware Theme & Drawable Factory (`ui/theme/` & `ui/chrome/`)

1. `android/app/src/main/kotlin/com/nirvana/browser/data/BrowserModels.kt` & `SettingsActivity.kt`:
   - Set default / supported `appTheme` values to `"system"` (default / follows Android `Configuration.UI_MODE_NIGHT_MASK`), `"light"` (Pure Light), `"dark"` (Midnight Dark), `"paper"` (Soft Slate).
   - Add `"Follow System"` as first option in `SettingsActivity.kt` and update `SettingsActivity.applySettingsTheme()` to use `BrowserTheme.resolvePalette(...)`.
2. `android/app/src/main/kotlin/com/nirvana/browser/ui/theme/BrowserTheme.kt`:
   - Pure Kotlin `BrowserPalette` and `BrowserTheme.resolvePalette(appTheme: String, isSystemNight: Boolean, isIncognito: Boolean): BrowserPalette` (zero Android `Color.parseColor` dependency in pure resolution logic — stores ARGB `Int` constants directly so JVM unit tests in `BrowserThemeTest.kt` run cleanly without Robolectric!).
   - Clean slate/blue-neutral dark & light surface colors (eliminating all stale warm/peach hexes `#2E2623`, `#FBF1EC`, `#1C1B19`).
3. `android/app/src/main/kotlin/com/nirvana/browser/ui/AuroraBackdropView.kt`:
   - Delegate palette choice to `BrowserTheme.resolvePalette(themeMode, isSystemNight, isIncognito)` so Home Screen backdrop matches top/bottom bars and sheets in `"system"`, `"light"`, `"dark"`, `"paper"`, and Incognito.
4. `android/app/src/main/kotlin/com/nirvana/browser/ui/chrome/DrawableFactory.kt`:
   - Extract `createStrokeBox`, `createTopRoundedBox`, `createOutlineStrokeBox`, `createCircleBadgeDrawable` into reusable helpers used across `MainActivity`, sheets, and home shortcuts.

---

## Task 3: Live Tab Thumbnails & 2-Column Visual Tab Switcher Grid (`engine/NirvanaView.kt` & `ui/tabs/`)

1. `android/app/src/main/kotlin/com/nirvana/browser/engine/NirvanaView.kt`:
   - Add thread-safe `captureThumbnail(maxWidth: Int = 380): Bitmap?` that safely scales `pixelBitmap` when valid & non-recycled, plus `onScrollDeltaListener: ((dy: Float) -> Unit)?` for responsive Chrome-grade toolbar collapse/expand.
2. `android/app/src/main/kotlin/com/nirvana/browser/ui/tabs/TabThumbnailStore.kt`:
   - LRU-bounded memory cache (`ConcurrentHashMap` / `LruCache<Long, Bitmap>` keyed by `BrowserTab.id`) so `BrowserTab` stays lightweight & JVM-testable while open tabs render real live previews! Cleanly recycles/evicts closed tab bitmaps.
3. `android/app/src/main/kotlin/com/nirvana/browser/ui/tabs/TabSwitcherSheet.kt`:
   - Chrome/Firefox-style bottom sheet featuring header pill counters (`N Open` + `+ New Tab` + `+ Private`), active filter indicator, and a **2-column visual card Grid** (`GridLayout` / paired horizontal rows inside `ScrollView`):
     - Card header bar: favicon/private badge, concise title, close `×` touch target.
     - Card preview body (`16:11` / `146dp` scaled frame): renders captured live `Bitmap` screenshot of the web page (`ImageView` with `CENTER_CROP`), OR clean branded Start Page card when `tab.isOnHome`, OR styled Incognito shield card.
     - Active tab highlighted with a crisp Royal Blue (`#2563EB`) or Incognito Violet (`#9333EA`) `2dp` focus ring + host footer.

---

## Task 4: Modularize Overflow, Bookmarks/History/Search, Dialogs & Home Speed Dial (`ui/sheets/`, `ui/home/`, `ui/chrome/`)

1. `android/app/src/main/kotlin/com/nirvana/browser/ui/sheets/OverflowMenuSheet.kt`:
   - Clean action callback interface for New Tab, Private Tab, Find in Page, Desktop Site toggle, Reader Mode toggle, Share, Bookmarks, History, Clear Data, Settings.
2. `android/app/src/main/kotlin/com/nirvana/browser/ui/sheets/BrowserListsSheet.kt`:
   - Handles Bookmarks sheet, History sheet (with "Clear"), and Search Engine selector sheet cleanly against `BrowserPalette`.
3. `android/app/src/main/kotlin/com/nirvana/browser/ui/sheets/PageDialogs.kt`:
   - Handles Site Security / HTTPS & Certificate info dialog, Privacy Shield / Ad-Block tracker count & toggle dialog, and Add Shortcut dialog.
4. `android/app/src/main/kotlin/com/nirvana/browser/ui/home/HomeController.kt`:
   - Encapsulates Speed Dial 4-column shortcut grid rendering + search engine chip row + Home search/private pill styling.
5. `android/app/src/main/kotlin/com/nirvana/browser/ui/chrome/ToolbarScrollBehavior.kt`:
   - Smooth scroll-responsive bottom bar visibility (`onScrollDelta(dy)`, `showChrome()`, reset on Home/New Tab/Page Finish) + omnibox clean domain helper reuse.
6. Slim down `MainActivity.kt` into a clean activity lifecycle & tab coordinator (`< 950` lines).

---

## Task 5: Full Multi-Crate Rust + JVM Unit Tests & ARM64 APK Build

- Add pure-JVM unit tests in `android/app/src/test/kotlin/com/nirvana/browser/ui/BrowserThemeTest.kt` (verifying `"system"` day/night resolution, `"light"`, `"dark"`, `"paper"`, Incognito overrides, zero stale hexes).
- Run `cargo test --workspace --no-fail-fast`.
- Cross-compile `libnirvana_engine.so` (`aarch64-linux-android24`), copy to `jniLibs/arm64-v8a`.
- Run `gradle.bat testDebugUnitTest assembleDebug --no-daemon`.
- Verify live `render_probe` on `https://www.arivna.com/` + inspect screenshot; check `adb devices` and install if phone is attached.
