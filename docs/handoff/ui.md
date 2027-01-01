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

## UI rounds (2027-01-01)

All app-side (Kotlin/XML) unless noted. Shared helpers live in `ui/kit/Ui.kt`:
`tintShadow` (accent-tinted shadows, API 28+), `halo`, `accentEnd`/`accentGradient`
(indigo → violet), `Wells` (icon-tile colours), `pressScale` (press-in StateListAnimator),
`Ui.row(..., iconWell = colour)` (white glyph on a coloured tile).

1. Start page: `AuroraBackdropView` drifting glows (paused when hidden, still when animations
   are off, faded under the toolbar); emblem halo; greeting (`HomeController.greetingRes`);
   38sp gradient wordmark; raised search box, shortcut tiles and blocking card. Floating
   bottom-bar capsule (`ToolbarScrollBehavior` slides it past its margin).
2. Menu (`OverflowMenuSheet`): page header, round quick actions, toggle chips, 4-column tiles.
   Tabs: raised cards, active accent ring, gradient New tab pill. Gradient load bar.
3. Settings: icon tiles per section, theme picture chooser (`themePreview`/`miniBrowser`),
   gradient hero card with the engine build. Error page (`ui/pages/ErrorPageCopy.kt` +
   `buildErrorPageHtml`). Omnibox focus ring. Suggestion icon wells.
4. Video player seek bubbles and fading top bar; list tiles and empty states; start page
   rise-in; tab count bump. Link long-press (`NirvanaView.onLinkLongPressListener` →
   `LinkActionsSheet`).
5. Site info banner, shield ring badge, rounded find bar.
6. Pull to refresh (`NirvanaView.onPullListener`, indicator in `MainActivity.setupPullToRefresh`);
   press-in on cards and tiles.
7. Swipe tab cards away (`TabSwitcherSheet.attachSwipeToClose`); dimmed path in the omnibox
   (`omniboxText`).
8. "Jump back in" recent pages on the start page (`HomeController.recentPages/renderRecent`).
9. Start page fades out when a page opens; reload/stop icon spins between states.
10. Page alerts/confirm/prompt, `<select>` and value pickers use AppCompat's AlertDialog (themed);
    one-time `WhatsNewSheet` (bump `EDITION` for the next set of visible changes); tab switcher
    Tabs/Private segments.
11. Add to start page sheet with live preview (`PageDialogs.showAddShortcutSheet`).
12. Reader view style laid over the engine's reader page (`ui/pages/ReaderStyle.kt`).
13. Wide screens: 560dp start page column, 520dp bottom bar (`MainActivity.applyWideLayout`).
14. Settings header.
15. Android 12+ launch screen (`values-v31/themes.xml`, `Theme.NirvanaBrowser` now extends
    `Base.Theme.NirvanaBrowser`); private-tab counter in the accent.

16. `ui/chrome/NoticePill.kt`: themed message pill replaces Toasts in MainActivity (`notice()`),
    SettingsActivity and PageDialogs; video seek bar colours.
17. Menu contents settle in with a stagger.
18-19. History search (`BrowserListsSheet.matchesHistory`).
20. Shortcut long-press sheet (`HomeController.showShortcutActions`) with edit.

21. Press-dip on bar buttons, bookmark star pop.
22. Bookmarks search (shared `searchBox`, `matchesWords`).
23. Search engine picker tiles and accent-tinted selection.
24. Clear browsing data sheet (`PageDialogs.showClearDataConfirm`, palette optional).
25. Tab cards and Settings sections rise in one after another (`playEntrance`).
26. Bottom bar home button gets an accent pill on the start page.
27. Accent colour picker in Settings > Appearance: `BrowserPrefs.accent`, `BrowserTheme.ACCENTS`,
    `withAccent` (the default `indigo` returns the palette untouched; private tabs unchanged).
    `resolveForContext` applies it, so every screen built from it follows; `Ui.accentEnd`,
    `NoticePill` and `AuroraBackdropView.glowColors` read `palette.accentKey`.
28. Accent in AppCompat widgets: `values/themes_accent.xml` overlays (`BrowserTheme.accentOverlay`,
    `applyAccentTheme` in MainActivity/SettingsActivity onCreate and MainActivity onResume),
    `?attr/nirvanaAccent` in `Nirvana.Dialog`; colours in `colors_accent.xml` (day and night) must
    match `BrowserTheme.ACCENTS`. Video player spinner and seek bar use the accent.
29. Downloads sheet (`ui/downloads/DownloadsSheet.kt`) from the menu; `data/DownloadLog.kt` keeps
    the list (download manager id, or content uri for page-made files); `Downloads.start/save`
    take optional callbacks. Private tabs record nothing. Menu's Clear data became a red row.
30. What's new `EDITION = 2`; emulator script shoots Downloads and the teal accent.
31. Back to top (`ui/chrome/BackToTopButton.kt`, `NirvanaView.smoothScrollToTop` using the
    abs-scroll path of `scheduleScrollRender`; a touch cancels it).
32. Undo a closed tab: `MainActivity.closedTabs` (10, normal tabs only, with back history),
    `NoticePill.show(actionLabel, onAction)`, Reopen closed tab row in `TabSwitcherSheet`.
33. Download pills get a View action that opens the Downloads sheet.
34. Long-press Back: `BrowserListsSheet.showBackHistory` + `MainActivity.jumpBack` (passed-over
    pages go to the forward stack in order).
35. Focused address bar with nothing typed (or the page's own address): `renderOmniboxZeroState`
    (current page card with Copy/Share, Paste and go that reads the clip only on tap, 4 recent
    sites, none in private tabs).
36. What's new trimmed to six items (long lists hid Got it); emulator script reports failed UI
    dumps and finds the sheet by its title.
37. Suggestions end with "Search with" chips (`buildOtherEnginesRow`): the other engines' normal
    results pages, once.
38. Shortcut sheet: Move earlier / Move later (`HomeController.moved`).
39. Settings: Make Nirvana your default browser card (RoleManager on 29+, default apps screen
    below), hidden once it is. Emulator script presses Wait on system ANR dialogs.
40. Tab switcher Close all (second tap confirms) for the side shown: `MainActivity.closeAllTabs`.
    CI: the emulator's Pixel Launcher kept showing "isn't responding" over the app after cold
    boots; the script disables it on CI only and names any dialog it dismisses.
41. Menu text size row (60-160% in 10% steps, live via `NirvanaView.userZoomFactor`, same pref
    as Settings > Text size); shown on pages only.
42. Share sheet (`ui/sheets/ShareSheet.kt`) with a QR code from `data/QrCode.kt` (level M, byte
    mode, versions 1-40; checked module for module against a reference encoder for 4 inputs x 8
    masks, one pinned in `QrCodeTest`). Menu Share and the address bar's Share open it.
43. Long-press a bookmark or history row: the link sheet (`BrowserListsSheet.withLongPress`).
44. Swipe along the bottom bar to change tab (`ui/chrome/BarSwipeTabs.kt`, a touch listener on
    every bar view that cancels the button once the finger moves sideways past 56dp);
    `MainActivity.swipeToNeighbourTab` keeps to the same side (normal or private).
45. Long-press the tab counter: New tab, New private tab, Reopen, Close this tab
    (`MainActivity.showTabQuickActions`).

Stopped Jan 1 (Aryan asked to stop and push). Rounds 1-45 are on main, each passed the APK job
(build, unit tests, lint) and the emulator shots. Round 46 (Share > Add to phone's home screen,
`MainActivity.pinPageToLauncher` with `ShortcutManagerCompat`) is on `wip/ui-round-46`: its APK
job passed, the emulator run had not finished when work stopped. Next: finish its check, then
merge it.

Not done yet / ideas: the native search results page (`NirvanaEngine.fetchSearchSerpHtml`, Rust) is
engine-owned and still Google-styled; the Kotlin fallback `buildResultsPageHtml` is the same.
