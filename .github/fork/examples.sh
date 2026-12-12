#!/usr/bin/env bash
# The examples' tests on a real platform (`nsh test --target <target>`):
# macOS, iOS, Android and the web. `fork-full.yml` runs it on GitHub's
# runners at night, and `local.sh` on a Mac for macOS, iOS and Android.
# Usage: examples.sh <target> (in a checkout, after `cargo build -p nsh-cli`;
# the script itself may come from another checkout).
#
# Each platform runs the gallery's test files it passes, measured by running
# every one of them there and on the runners; a file (or a test of it) is
# left out for what the platform does not do or does not report yet, or
# for what does not end within its 30 s on a runner (named below), and
# comes back once it does. Every listed test runs, and the failures are
# listed at the end (an Android emulator that goes away ends the run at the
# tests that lost it). A file that fails runs once more before it counts:
# the runners' small windows and slow frames make tests that pass at a desk
# miss now and then (scrolling a control into view, a drag); one that passes
# the second time is reported as flaky (a warning on the run). A listed file
# the branch does not have is skipped, with a notice.
set -uo pipefail
target="$1"
# "<file> <filter>": tests run one by one, by a part of their name, from a
# file that runs only in part.
filtered=()
case "$target" in
  # Left out: context-menu (passes on a Mac, but did not end on the
  # runner: the menu's tracking loop), context-menu-press, overlays (touch
  # screens' menus and tooltips), controls (the segmented control is not a
  # tab list), menus (a row's menu, submenus), text-view (a streamed reply's
  # code), picker (`picks()` runs headless only). On the runner: animations
  # and toasts' pointer (13.6 s of waits) do not end in 30 s, network's
  # presses on `fetch()`, far down its page, stall in the window (390 × 653;
  # the request itself is the engine's, run on the other platforms), and
  # environment's rotation expects an 844 pt tall window. Toasts' close
  # button, back and dismissToast: since upstream's #1305 (the toast
  # stack's springs run until they settle) its third toast does not show
  # within the test's 5 s on the runner. Since upstream's windowed roots
  # (sync #289) more pass on a Mac but fail twice on the runner, one run to
  # the next: form's sign-up form ("`label:Create account` is not on screen
  # (it has no native view)" in its 390 × 2400 window) and toasts that wait
  # for one to close by itself ("a toast shows, then closes…", "at most
  # three show at once…"). Since upstream's #3842, which completes an app's
  # own menu with the standard ones, Cmd+A selects nothing in the gallery's
  # inputs on the runner's macOS 15, so form's "a controlled input shows…"
  # clears one letter only (upstream's main fails it there too, the commit
  # before #3842 passes; macOS 26 passes). Off the runner (`local.sh` on a
  # Mac) they run.
  macos)
    gallery=(device dock error-boundary gestures hover keymap-defaults links list-search mention navigation
      photos press resizable shaders shortcuts storage timers)
    filtered=("environment appearance" "form Shift with a key" "form an input stops at its maxLength"
      "form the password shows" "form the search field" "form a disabled field")
    if [[ -z "${GITHUB_ACTIONS:-}" ]]; then
      filtered+=("form a controlled input shows" "form submitting checks every field" "form a valid form waits"
        "toasts a toast shows" "toasts an undo restores" "toasts at most three" "toasts a swipe")
    fi
    ;;
  # The web runs only tests of the fork's own web code (`nsh.js` and the
  # web platform differ from upstream's): upstream runs no examples' tests
  # on the web, and the fork does not check upstream's code where upstream
  # does not. A listed file that later fails on upstream's own code leaves
  # the list; upstream's files are never patched to make it pass.
  # Context-menu-press runs its tap and its Shift+F10: the test's held
  # finger is the mouse in the browser, and a held mouse button opens no
  # menu since upstream's #1555.
  web)
    gallery=(form navigation shaders shortcuts)
    filtered=("context-menu-press a tap presses" "context-menu-press Shift+F10")
    ;;
  # Left out: context-menu, dock, hover, overlays, resizable, shortcuts,
  # toasts (a mouse, a keyboard or a desktop's windows), picker (the
  # system's photo picker stays open over the tests after it); environment
  # runs its appearance only (its rotation expects a 390 × 844 window).
  # Form runs its Input demo and its disabled field: the sign-up form and the
  # search field set the viewport, which an emulator keeps at its device's
  # size. Controls runs all but six tests: its number input's lock, a code's
  # Clear and a PIN's Change PIN (presses right after typing, which do not
  # land on the emulator), its pasted codes (Android's tests do not paste
  # yet), its Tab order (a desktop's, which the device does not follow) and
  # the gallery's toggle (below).
  # On the runner, animations does not end in 30 s, and about one run in
  # five neither does the gallery's toggle: it opens the Styles page, whose
  # progressive blur (five stacked backdrop blurs, since upstream's #930)
  # the emulator draws in software on the runner's four cores. The emulator
  # stalls on that page, then goes away, and every test after it fails (a
  # Mac's emulator, drawing in software too, passes it). Text-view runs its
  # Text View demo: a press on the chat's featured cards starts no reply on
  # Android (its chips do), with the test's clock and without.
  # Context-menu-press runs its tap: its Shift+F10 opens the app as the web,
  # which `--target android` refuses, and since the sync with upstream
  # `6a4f1de19` the menu its held finger opens has chosen its item before
  # the test's press on it, which finds no menu (iOS too). Menus runs all
  # but three tests (undo and redo, a choice of one in a submenu, a row's
  # menu changes the list): since that sync a press on an item of a menu
  # that has just opened lands on the item next to it on the emulator (Copy
  # for Undo Save, Duplicate for Delete); they pass on iOS. Device runs all
  # but its size classes (upstream's #2081): it opens the gallery at
  # 500 × 700, and an emulator keeps its device's size. Gestures runs its
  # PanResponder ball only: since the sync with upstream `a4f08d746` the
  # page's vertical scroll view keeps the photo's diagonal drag once it
  # passes the touch slop (upstream's #2106, ScrollBox.claim), so the pan
  # ends at 13 pt; it passes with ScrollBox.java as before #2106.
  android)
    gallery=(error-boundary links list-search mention
      navigation network photos press shaders storage timers)
    filtered=("gestures the ball follows the finger"
      "environment appearance" "form the Input demo" "form a disabled field"
      "device the locale and reduced motion" "device the safe area"
      "text-view the Text View demo"
      "menus submenus three levels" "menus settings are checkable" "menus a choice of one closes"
      "menus a row's context menu" "menus the placement and alignment" "menus a long menu scrolls"
      "menus a command that takes a while"
      "context-menu-press a tap presses"
      "controls a switch turns" "controls a quick setting" "controls check" "controls a radio picks"
      "controls choice cards and sized" "controls tabs show" "controls collapsible"
      "controls accordion" "controls progress bar" "controls uploads" "controls stepped setup"
      "controls slider" "controls equalizer" "controls cart's quantities"
      "controls segmented control")
    ;;
  # Left out: context-menu, dock, hover, overlays, resizable, toasts (a
  # mouse or a desktop's windows), shortcuts (it opens the gallery as macOS,
  # a desktop's platform, which `--target ios` refuses), picker (the
  # system's photo picker);
  # environment runs its appearance only (its rotation expects a 390 × 844
  # window, the newest simulators are bigger). Form runs its Input demo and
  # its disabled field: the sign-up form and the search field set the
  # viewport, which a simulator keeps at its device's size. Controls runs
  # all but five tests: its slider (the volume's drag past its end leaves
  # the demo), its number input's typed seats, a code's Clear and a PIN's
  # Change PIN (the first press after typing only ends the editing), and
  # its Tab order (a desktop's). Context-menu-press runs its tap: its
  # Shift+F10 opens the app as the web, which `--target ios` refuses, and
  # since the sync with upstream `6a4f1de19` the menu its held finger opens
  # has chosen its item before the test's press on it, which finds no menu.
  # Menus runs all but one test: "off iOS the system's menu card…"
  # (upstream's #1736) opens the gallery as macOS, which `--target ios`
  # refuses; so does controls' "off the phones the system's switch card…"
  # (upstream's #2284), which its switch filters leave out. Device runs all
  # but its size classes (upstream's #2081): it opens the gallery at
  # 500 × 700, and a simulator keeps its device's size.
  ios)
    gallery=(animations error-boundary gestures links list-search
      mention navigation network photos press shaders storage text-view timers)
    filtered=("environment appearance" "form the Input demo" "form a disabled field"
      "device the locale and reduced motion" "device the safe area"
      "menus submenus three levels" "menus undo and redo" "menus settings are checkable"
      "menus a choice of one closes" "menus a choice of one in a submenu"
      "menus a row's context menu" "menus a row's menu changes"
      "menus the placement and alignment" "menus a long menu scrolls"
      "menus a command that takes a while" "menus on iOS the system's menu card"
      "context-menu-press a tap presses"
      "controls a switch turns" "controls on a phone the system's switch card"
      "controls a quick setting is a tile" "controls the gallery's toggle is a switch"
      "controls check" "controls a radio picks" "controls choice cards and sized"
      "controls tabs show" "controls collapsible" "controls accordion" "controls progress bar"
      "controls uploads" "controls stepped setup" "controls equalizer" "controls cart's quantities"
      "controls a sign-in code" "controls segmented control")
    ;;
  # The files upstream's `windows.yml` runs (`fork-full.yml` lists them in
  # its `windows` job; this entry is for a run by hand).
  windows)
    gallery=(clock-pause combobox-click context-menu device dock form gestures hover keymap-defaults links navigation
      network photos resizable shortcuts storage timers)
    filtered=("environment appearance")
    ;;
  *)
    echo "examples.sh: no tests for target $target" >&2
    exit 2
    ;;
esac

failed=()
flaky=()
# The tests that lost the emulator, once it is gone.
lost=""
# Whether the Android emulator is gone: `adb devices` lists no device, which
# is where `nsh test` looks for one.
emulator_gone() {
  [[ "$target" == android ]] || return 1
  local adb="${ANDROID_HOME:+$ANDROID_HOME/platform-tools/}adb"
  command -v "$adb" > /dev/null || return 1
  ! "$adb" devices 2> /dev/null | grep -q $'\tdevice$'
}
run() {
  # Without its emulator every test only fails: the run ends at the tests
  # that lost it, and says so.
  [[ -n "$lost" ]] && return
  # The lists follow the fork's main; a pull request cut from upstream
  # before a gallery test landed there has no file for it yet.
  if [[ "$1" == *.test.tsx && ! -e "$1" ]]; then
    echo "::notice title=Test file not on this branch::$1"
    return
  fi
  ./target/debug/nsh test "$@" --target "$target" && return
  if ./target/debug/nsh test "$@" --target "$target"; then
    flaky+=("$*")
  else
    failed+=("$*")
    if emulator_gone; then
      lost="$*"
      echo "::error title=The emulator went away::during $lost; the tests after it did not run"
    fi
  fi
}
run examples/counter
for file in "${gallery[@]}"; do
  run "examples/gallery/tests/$file.test.tsx"
done
# (Guarded: Bash 3.2, macOS's, takes an empty array for an unset one.)
for entry in ${filtered[@]+"${filtered[@]}"}; do
  read -r file filter <<< "$entry"
  run "examples/gallery/tests/$file.test.tsx" --filter "$filter"
done
# The macOS host's own check of a press under a hidden title bar: on the
# runners' macOS 15 the title bar's toolbar view is what AppKit hits there.
if [[ "$target" == macos ]]; then
  run crates/nsh-platform-macos/tests/host/TitleBar.test.tsx
fi
# Apps with Rust crates, in hosts built with them: a TSX app and a Rust app
# (its root). The TSX app's `modules.test.tsx` runs headless only (`open`'s
# `modules`), so its `App.test.tsx` is named, as in upstream's workflows.
# (Not on the web: they check upstream's Rust apps there, which the
# `rust-app-web` job of `fork-full.yml` packages.)
if [[ "$target" != web ]]; then
  run examples/rust-exports/App.test.tsx
  run examples/gallery-rs/App.test.tsx
fi

for entry in ${flaky[@]+"${flaky[@]}"}; do
  echo "::warning title=Flaky test::$entry failed, then passed when run again"
done
if ((${#failed[@]})); then
  printf 'failed: %s\n' "${failed[@]}" >&2
  exit 1
fi
