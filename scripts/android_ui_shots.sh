#!/usr/bin/env bash
# Installs the Nirvana APK on a running emulator (or phone) and takes screenshots of the
# app's main screens, for before/after comparisons of UI work.
#
#   scripts/android_ui_shots.sh path/to/app.apk out_dir
#
# Needs adb and python3. Steps that fail (a view that isn't found) are logged and skipped,
# so one missing screen never loses the rest.
set -u
APK="$1"
OUT="$2"
PKG=com.nirvana.browser
mkdir -p "$OUT"
LOG="$OUT/steps.log"
: > "$LOG"

log() {
    echo "$*" | tee -a "$LOG"
    # Steps that didn't happen show as warnings on the CI run.
    case "$*" in MISSING*|*failed*) [ -n "${GITHUB_ACTIONS:-}" ] && echo "::warning::$*" ;; esac
}

shot() {
    sleep "${2:-2}"
    adb exec-out screencap -p > "$OUT/$1.png" && log "shot $1"
}

dump() {
    local err=""
    for _ in 1 2 3 4; do
        if err=$(adb shell uiautomator dump /sdcard/ui.xml 2>&1) && ! echo "$err" | grep -qi "error"; then
            adb exec-out cat /sdcard/ui.xml
            return 0
        fi
        sleep 1
    done
    # A screen that never goes idle (an endless animation) makes every dump fail; say so once
    # per step, so the MISSING lines after it aren't mistaken for missing buttons.
    log "MISSING ui dump failed: $(echo "$err" | tr '\n' ' ' | cut -c1-160)" >&2
    return 1
}

# Prints "x y" of the centre of the first node whose resource-id ends in ":id/<value>"
# (kind=id), whose text or content-desc equals <value> (kind=text).
find_node() {
    python3 -c '
import sys, re, xml.etree.ElementTree as ET
kind, value = sys.argv[1], sys.argv[2]
try:
    root = ET.fromstring(sys.stdin.read())
except ET.ParseError:
    sys.exit(1)
for n in root.iter("node"):
    if kind == "id":
        ok = n.get("resource-id", "").endswith(":id/" + value)
    else:
        ok = value in (n.get("text"), n.get("content-desc"))
    if ok:
        x1, y1, x2, y2 = map(int, re.findall(r"\d+", n.get("bounds", "")))
        print((x1 + x2) // 2, (y1 + y2) // 2)
        sys.exit(0)
sys.exit(1)
' "$1" "$2"
}

# A cold-booted emulator sometimes puts a system "isn't responding" dialog over everything;
# press Wait on it so it doesn't hide the app. Prints which app the screen shows otherwise.
clear_system_dialog() {
    local xml xy
    xml=$(dump) || return 1
    if xy=$(echo "$xml" | find_node text "Wait"); then
        local what
        what=$(echo "$xml" | python3 -c '
import sys, re
t = [x for x in re.findall(r" text=\"([^\"]+)\"", sys.stdin.read()) if x not in ("Wait", "Close app", "OK")]
print(" / ".join(t[:3]))')
        # Another app that isn't responding is closed; for Nirvana itself, wait for it.
        local close
        case "$what" in
            *Nirvana*) ;;
            *) if close=$(echo "$xml" | find_node text "Close app"); then xy="$close"; fi ;;
        esac
        adb shell input tap $xy
        log "dismissed a system dialog ($([ -n "${close:-}" ] && echo "Close app" || echo Wait)): $what"
        sleep 2
        return 0
    fi
    echo "$xml" | python3 -c '
import sys, re, collections
pk = collections.Counter(re.findall(r"package=\"([^\"]+)\"", sys.stdin.read()))
print("screen shows: " + ", ".join(p for p, _ in pk.most_common(3)))' | while read -r l; do log "$l"; done
    return 1
}

tap() {
    local xy
    if xy=$(dump | find_node "$1" "$2"); then
        adb shell input tap $xy
        log "tap $1=$2 at $xy"
        return 0
    fi
    if clear_system_dialog && xy=$(dump | find_node "$1" "$2"); then
        adb shell input tap $xy
        log "tap $1=$2 at $xy"
        return 0
    fi
    log "MISSING $1=$2"
    return 1
}

long_press() {
    local xy
    if xy=$(dump | find_node "$1" "$2"); then
        adb shell input swipe $xy $xy 900
        log "long-press $1=$2 at $xy"
        return 0
    fi
    log "MISSING $1=$2"
    return 1
}

# Like tap, but scrolls the screen down a little between tries, for rows below the fold.
tap_scrolling() {
    for _ in 1 2 3 4 5; do
        local xy
        if xy=$(dump | find_node "$1" "$2"); then
            adb shell input tap $xy
            log "tap $1=$2 at $xy"
            return 0
        fi
        adb shell input swipe 540 1600 540 1000 300
        sleep 1
    done
    log "MISSING $1=$2"
    return 1
}

back() { adb shell input keyevent KEYCODE_BACK; sleep 1; }

# On the CI emulator only: its Pixel Launcher often stops responding after a cold boot and its
# dialog covers the app. The launcher isn't needed for these shots. (Never done on a phone.)
if [ -n "${GITHUB_ACTIONS:-}" ]; then
    adb shell pm disable-user --user 0 com.google.android.apps.nexuslauncher >/dev/null 2>&1 && log "emulator launcher disabled"
fi

adb install -r -g "$APK" || { log "install failed"; exit 1; }
adb shell pm clear "$PKG" >/dev/null 2>&1
adb logcat -c

# 1. Start page, light theme.
adb shell am start -W -n "$PKG/.MainActivity" >/dev/null
shot 01_home_light 8
adb shell pidof "$PKG" >/dev/null 2>&1 || log "MISSING app process after start (crashed?)"
clear_system_dialog && shot 01_home_light 2
# The one-time "What's new" sheet comes up on a fresh install: keep a picture, then close it.
if dump | find_node text "What's new in Nirvana" >/dev/null; then
    shot 00_whats_new 1
    tap_scrolling text "Got it"
    sleep 1
    shot 01_home_light 2
fi

# 2. Typing in the search box: suggestions panel.
if tap id homeSearchCard || tap id etUrl; then
    sleep 1
    adb shell input text "wiki"
    shot 02_omnibox_typing 3
    back
fi
back

# 3. A real page.
adb shell am start -W -a android.intent.action.VIEW -d "https://en.wikipedia.org/wiki/Taj_Mahal" -n "$PKG/.MainActivity" >/dev/null
shot 03_page_wikipedia 25
adb shell input swipe 540 1700 540 700 400
shot 04_page_scrolled 3
# Far down the page, a small scroll back up brings the Back to top button.
for _ in 1 2 3 4; do adb shell input swipe 540 1700 540 500 250; sleep 0.5; done
sleep 1
adb shell input swipe 540 900 540 1250 400
sleep 1
if dump | find_node text "Back to top" >/dev/null; then
    shot 04a_back_to_top 1
    tap text "Back to top" && shot 04a2_back_at_top 2
else
    log "MISSING text=Back to top"
fi
adb shell input swipe 540 700 540 1900 300
sleep 2

# Bookmark the page: the "Bookmark saved" pill.
tap id btnBookmark && shot 04b_bookmark_notice 1
# Long-press a spot on the page: the link sheet when it lands on a link.
adb shell input swipe 300 900 300 900 800
sleep 2
if dump | find_node text "Copy link" >/dev/null; then
    shot 04c_link_sheet 1
    back
else
    log "long press did not land on a link"
fi

# Share sheet with the page's QR code.
tap id btnMenu && sleep 2 && tap text "Share" && shot 04d_share_qr 2 && back

# 4. Overflow menu.
tap id btnMenu && shot 05_menu 2 && back
tap id btnMenu && sleep 2 && tap text "Downloads" && shot 05b_downloads 2 && back

# Swipe along the bottom bar: back to the previous tab (the Wikipedia page opened a second one,
# or nothing happens at the end).
adb shell input swipe 800 2229 250 2229 250 && shot 05c_bar_swipe 1

# Long-press the tab counter: the quick tab actions.
long_press id btnTabs && shot 05d_tab_quick_actions 2 && back

# 5. Tab switcher.
tap id btnTabs && shot 06_tabs 2 && back

# 6. Settings, then dark theme.
if tap id btnMenu && sleep 2 && tap text "Settings"; then
    shot 07_settings 3
    adb shell input swipe 540 1700 540 600 400
    shot 08_settings_scrolled 2
    adb shell input swipe 540 600 540 1900 300
    sleep 1
    if tap_scrolling text "Dark"; then
        shot 09_settings_dark 3
    fi
    # The accent picker sits under the theme chooser; the dark shots after this use teal.
    if tap_scrolling text "Teal accent"; then
        shot 09b_accent_teal 3
    fi
    back
fi
sleep 2
shot 10_page_dark 2
tap id btnHome && shot 11_home_dark 3
tap id btnMenu && shot 12_menu_dark 2 && back

adb logcat -d -b main,system,crash > "$OUT/logcat.txt" 2>/dev/null
# App crashes show as errors on the CI run: the exception and the top of its stack.
if [ -n "${GITHUB_ACTIONS:-}" ]; then
    grep -A14 "FATAL EXCEPTION" "$OUT/logcat.txt" | grep -E "AndroidRuntime" | head -30 | \
        sed 's/^.*AndroidRuntime: //' | while IFS= read -r l; do echo "::error::crash: $l"; done
    grep -E "ANR in $PKG" "$OUT/logcat.txt" | head -3 | while IFS= read -r l; do echo "::error::$l"; done
    # Another app not responding (the emulator's own, usually) explains missing steps.
    grep -E "ANR in " "$OUT/logcat.txt" | grep -v "ANR in $PKG" | sed 's/^.*ANR in /ANR in /' | sort -u | head -3 | \
        while IFS= read -r l; do echo "::warning::$l"; done
fi
log "done"
