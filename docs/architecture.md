# Deskmate-Rust architecture

Deskmate-Rust is a single native Windows executable designed to coexist with—and
cleanly replace—default Windows system surfaces (taskbar, Start key, tray host,
and volume/brightness OSD) on both Windows 11 and Windows 10 (version 2004,
build 19041+). Strict layered module boundaries and automated architecture tests
keep the codebase modular, maintainable, and free of OS-level conflicts without
adding extra processes, frameworks, or per-feature crates.

## 5-Layer Architecture

Dependencies point strictly downward. Upper layers compose lower layers; lower
layers never import hosts, shell controllers, or unrelated features.

```mermaid
flowchart TD
    L4["Layer 4: Shell Hosts and Composition (main, app, taskbar, settings, setup, update)"]
    L3["Layer 3: Isolated Features (ai, calendar, clipboard, controls, music, notes, notifications, popups, preview, screentime, search, shelf, taskmgr, todo, tools, wallpaper, widgets)"]
    L2["Layer 2: Display, Render, Window and UI (monitors, render, window, ui, panels, events, config)"]
    L1["Layer 1: OS Adapters (platform: clock, cursor, dpapi, dwm, explorer, keyhook, process, registry, shell, win_facts)"]
    L0["Layer 0: Pure Core (log, hex, i18n, support, store, time, net, autostart, layout, presence, kept)"]

    L4 --> L3
    L4 --> L2
    L4 --> L1
    L4 --> L0
    L3 --> L2
    L3 --> L1
    L3 --> L0
    L2 --> L1
    L2 --> L0
    L1 --> L0
```

## Ownership and dependencies

| Layer | Area | Owns | Must not own |
| --- | --- | --- | --- |
| **0 — Core** | `log`, `hex`, `i18n`, `support`, `store`, `time`, `net`, `autostart`, `layout`, `presence`, `kept` | Pure domain utilities, localization, Windows build capability checks (`OLDEST_BUILD = 19041`), Store variant flag, monotonic/relative timestamps, atomic JSON persistence | UI, rendering, windowing, shell hosts, or feature logic (`kept` may call `platform::dpapi`; `layout`/`presence` may read `config`) |
| **1 — OS Adapters** | `platform/` (`clock`, `cursor`, `dpapi`, `dwm`, `explorer`, `keyhook`, `process`, `registry`, `shell`, `win_facts`) | All shared Win32/COM/DWM/Shell/HKCU/hook boundaries under single owners; PID-safe real Explorer discovery; build-gated DWM backdrops; dedicated-thread `WH_KEYBOARD_LL` host | `config`, `events`, `monitors`, `panels`, GPU textures, UI state, window orchestration, or any feature/host import |
| **2 — UI & Surface** | `monitors`, `render/`, `window/`, `ui/`, `panels/`, `events`, `config/` | Monitor geometry and fullscreen detection, Direct2D/Composition graphics, overlay/detached window hosts, shared input/drawing primitives, typed `AppEvent` channel, `config.toml` schema | Reverse dependencies to `taskbar`, `settings`, `setup`, `update`, or unapproved features (only documented seams: `window/overlay.rs -> app`, `window/notes.rs -> notes/todo`, `ui/hit.rs`, `ui/textbox.rs -> clipboard`) |
| **3 — Features** | `ai/`, `calendar/`, `clipboard/`, `controls/`, `music/`, `notes/`, `notifications/`, `popups/`, `preview/`, `screentime/`, `search/`, `shelf/`, `taskmgr/`, `todo/`, `tools/`, `wallpaper/`, `widgets/` | Feature state, pure policy decisions, typed actions, and bounded feature-owned background workers | Any dependency on `app`, `taskbar`, or `update`; any new cross-feature dependency |
| **4 — Shell Hosts** | `main.rs`, `app.rs`, `taskbar/`, `settings/`, `setup/`, `update/` | Process lifecycle, single-instance mutex, UI-thread event routing, Windows taskbar replacement (`taskbar/`), Settings UI, installer/package identity, signed updates | General-purpose OS primitives needed by Layer 3 features (move those down into `platform/` instead) |

## Default Windows Replacement and Non-Conflict Contract

Replacing Windows' taskbar, Start menu, system tray, and volume/brightness OSD
creates subtle failure modes if multiple modules call Windows shell APIs
independently. Every OS-level replacement seam therefore has a **single owner**
enforced automatically by `src/arch_tests.rs`:

| Windows System Seam | Single Owner(s) | Non-Conflict Invariant |
| --- | --- | --- |
| **Real Explorer discovery & shell classes** (`Shell_TrayWnd`, `Shell_SecondaryTrayWnd`, `Progman`, `WorkerW`) | `platform/explorer.rs` (`taskbar/tray/host.rs` is sole creator of our `Shell_TrayWnd`) | Because `TrayHost` creates Deskmate's own topmost `Shell_TrayWnd` to intercept `Shell_NotifyIcon`, any raw `FindWindowW("Shell_TrayWnd", None)` hits Deskmate's own window and PID. `platform::explorer::explorer_trays()`, `explorer_main_tray()`, and `explorer_process_id()` always exclude our own PID (falling back to `GetShellWindow()`), ensuring OSD suppression (`popups/osd.rs`), taskbar hiding, and tray forwarding always target real Explorer. |
| **Taskbar hiding, recovery marker & watchdog** (`taskbar-hidden.txt`) | `taskbar/explorer.rs`, `taskbar/watchdog.rs` | Original Explorer auto-hide state and owner `(pid, generation)` are written to `taskbar-hidden.txt` *before* Explorer is hidden. Explorer stays visible until requested docks paint and the watchdog acknowledges readiness. A session lock serializes takeover and recovery; watchdogs only recover their own marker; failed recovery retains the marker for retry. |
| **AppBar reservation & Work Area** (`SHAppBarMessage`, `SPI_SETWORKAREA`) | `taskbar/appbar.rs`, `taskbar/explorer.rs`, `taskbar/workarea.rs` | Dock screen reservation goes through AppBar APIs first; fallback work-area updates write quietly without broadcasting `SPIF_SENDCHANGE` (preventing Explorer fight-loops) and are bounded by `workarea::Guard`. |
| **System tray & `TaskbandHWND` bridging** | `taskbar/tray/host.rs`, `taskbar/tray/held.rs` | Our `Shell_TrayWnd` forwards every tray message to real Explorer, adopts pre-existing/elevated icons via `held.rs`, and mirrors Explorer's `TaskbandHWND` property so apps calling `ITaskbarList::DeleteTab` / `AddTab` (close-to-tray and restore) never lose their taskbar button. |
| **Low-level keyboard hooks** (`WH_KEYBOARD_LL`) | `platform/keyhook.rs` (used by `window/keyhook.rs`, `taskbar/numkeys.rs`, `taskbar/alt_tab/keys.rs`, `popups/volume_keys.rs`) | Every hook runs on a dedicated thread with its own Win32 message pump so a busy UI thread can never stall system typing or hit Windows' low-level hook timeout. Dropping `KeyHook` posts `WM_QUIT`, calls `UnhookWindowsHookEx`, and joins cleanly. `NumberKeys` resets target/held/start state on drop and startup error; raw input (`sources::unregister_caps_lock`) unregisters on `App::drop`. |
| **DWM attributes & Windows 10/11 backdrops** | `platform/dwm.rs` | `DWMWA_USE_HOSTBACKDROPBRUSH` (Win11 22000+) and `DWMWA_SYSTEMBACKDROP_TYPE` + `DwmExtendFrameIntoClientArea` (Win11 22621+) are gated through `support::is_windows_11()` and `support::system_backdrop()` in one place so Windows 10 (19041–19045) never receives unsupported backdrop calls. |
| **OS version & capability probing** (`RtlGetVersion`) | `support.rs` | Build checks read the real kernel build via `RtlGetVersion` (no manifest shim lies). `OLDEST_BUILD = 19041`; every newer OS capability has a pure build-gate decision tested for both Win10 and Win11. |
| **Fullscreen, desktop & cloaking** | `monitors.rs`, `platform/explorer.rs`, `platform/win_facts.rs` | Both `Shell_TrayWnd` and `Shell_SecondaryTrayWnd` (plus `Progman`, `WorkerW`, `Windows.UI.Core.CoreWindow`) are excluded from fullscreen detection, taskbar button lists, and clipboard auto-paste. Cloaked virtual-desktop/suspended windows are queried through `platform::dwm::is_cloaked`. |
| **HKCU Registry & Store virtualization** | `platform/registry.rs` | Standalone writes HKCU directly; Microsoft Store builds (`--features store`) route writes through System32 `reg.exe` so settings affect real Windows rather than the app's virtualized hive. |
| **Session end & Store update/uninstall** | `window/overlay.rs` | `WM_ENDSESSION` closes Deskmate and restores Explorer on `ENDSESSION_CLOSEAPP` (Store update/removal, when Windows also terminates the watchdog), while leaving normal user sign-out untouched (`an_uninstall_closes_the_app_but_signing_out_does_not`). |
| **Window timer & `WM_APP_*` isolation** | `events.rs`, `app.rs`, `taskbar/mod.rs`, `settings/window.rs` | Every overlay `WM_APP_*` message ID and every per-HWND `WM_TIMER` ID (overlay, dock bar, dock flyout, settings) is strictly unique and verified by unit tests so timers and custom messages never collide. |

### Balatro pointer

On startup, accepted config changes and pause/resume, App calls
`sync_theme_surfaces`. Layer 2 `window/cursor.rs` uses `Config::is_stock_balatro`
and the pause state to maintain one UI-thread cache of ten faces at seven
sizes. The overlay, detached Notes/Todo, Settings, file preview, dock, flyouts,
peek, desktop launcher and switcher delegate cursor messages before normal
dispatch. Only the window's own client-area `WM_SETCURSOR` and the reserved
cursor timer are consumed. Child windows, resize borders, setup, the color
picker and missing sizes keep native handling. No new preference is stored.

Hosts report targets from their existing hit regions. Press and capture
messages change the artwork without activating controls or acknowledging
success. Text, slider and disabled symbols keep their center hotspots during
work. All arrow variants share the top-left tip. Features expose visible
pending work through `Panel::working` or their own host's accepted requests.
Completion, cancellation and errors clear the hint through the same owner.
Event routing also refreshes the hint when an answer needs no repaint.
Preview selection polling and routine icon fetches do not signal work.

Work belongs to its HWND. Only the current client can animate a four-frame
chip, using a 120 ms timer reserved in the host timer tests. Each tick checks
the window under the pointer and current handle before drawing. Leaving,
switching owners, finishing, disabling motion, pausing or destroying the
window stops the timer. Reduced motion keeps a static chip and immediate
hover/press colors. The cursor never owns input capture or feature progress.

Layer 2 `window/cursor/session.rs` maps 14 standard Windows roles to the same
artwork for unpaused stock Balatro. Windows selects the role outside Deskmate.
Applications that provide their own cursor retain it. Wait and AppStarting
use four-frame native ANI resources with a static fallback. No mouse hook,
input replay or registry write is needed. Unit and rendering fixtures never
start a session helper.

The helper's Layer 2 `window/cursor/spark.rs` owns one transparent,
nonactivating layered window, one reusable 32-bit bitmap and one mouse-only
raw input registration. The helper processes up to 64 messages before checking
its stop signals again. It waits indefinitely when idle. Left, right and
middle presses start distinct 224 ms bursts centered on the pointer. A new
press replaces the current effect. A moving custom cursor outside Deskmate
gets a small gold accent without changing its shape or hotspot. The native
cursor remains the only input target. Hidden pointers and fullscreen clients
suppress new effects. Reduced motion uses a 112 ms static click mark and
omits movement accents. No input history is retained. If the window or
registration fails, the Windows cursor scheme continues on its own.
Shutdown unregisters raw input and releases the bitmap, DC and HWND before
restoring the scheme.

The UI owns a stop event keyed by process ID and activation generation.
A worker starts the same executable with `--cursor-session`. This helper
opens both the parent process and the event before making any change.
A session mutex serializes rapid restarts and old generations check for
cancellation before installing. The helper waits for either the stop event
or parent exit, so even an unexpected UI exit releases the scheme. Pause,
theme exit and shutdown signal the event. A change of animation preference
replaces the helper. This lifetime is independent of dock takeover.

Layer 1 `platform/cursor.rs` owns native cursor resources. The architecture
test confines `SetCursor`, `SetSystemCursor` and `SPI_SETCURSORS` to that adapter.
Only private handles are handed to Windows. A guard reloads the user's saved
scheme before releasing the mutex, including on partial installation failure.
If both processes are forcibly terminated, reapplying the saved pointer scheme
in Windows restores the desktop. No persistent preference migration is needed.

### Balatro window switcher

The overlay owns the lifetime of `taskbar::Switcher` independently of dock
takeover. Only unpaused stock Balatro registers its hook. The hook posts
gesture IDs to the overlay. The UI thread snapshots task handles in Z order,
uses the dock's cached artwork when available, and owns all thumbnail and
composition resources. The pure grid and motion timeline in
`taskbar/alt_tab/deck.rs` place every eligible window on one screen. The
view registers live images in batches of eight per frame. Focus commits
only once, before the outgoing animation. The overlay timer owns that
animation until it reaches the stack or a new gesture reverses it.
A theme change or pause drops both active and closing surfaces immediately.
Retired gestures cannot affect a later selection.

The switcher owns the cached phase field and reusable BGRA buffer in
`taskbar/alt_tab/flow.rs`. The visible view owns a separate 480 × 270
composition surface for the spiral. The same overlay timer advances it
using elapsed time, independently of card pace. Once the cards settle,
only the spiral updates. Reduced motion freezes the background and returns
to the slow Alt-release check. No background loop runs outside a gesture.

## Automated Architecture Enforcement

Every `cargo test` run (standalone and `--features store`) executes
[`src/arch_tests.rs`](../src/arch_tests.rs) plus per-host timer tests:

- `arch_tests::layer_0_core_modules_never_depend_on_upper_layers`
- `arch_tests::layer_1_platform_adapters_never_depend_on_ui_hosts_or_features`
- `arch_tests::layer_2_display_render_window_and_ui_have_no_unapproved_reverse_dependencies`
- `arch_tests::layer_3_features_never_depend_on_hosts_or_unapproved_siblings`
- `arch_tests::windows_shell_replacement_seams_have_single_owners`
- `arch_tests::overlay_wm_app_messages_are_distinct`
- `arch_tests::windows_10_and_11_compatibility_contract_holds`
- `platform::tests::shell_adapter_does_not_depend_on_ui_or_features`
- `app::tests::overlay_timer_ids_are_distinct`, `taskbar::tests::dock_bar_and_flyout_timer_ids_are_distinct`, and `settings::window::keyboard_tests::settings_timer_ids_are_distinct`

Legacy cross-feature seams are ratcheted in `arch_tests.rs`: existing documented
seams stay tested while any newly introduced reverse or cross-feature dependency
fails compilation/tests immediately.

## Design and Extension Guidelines

When extending a feature or adding a Windows integration, use the narrowest
existing seam:

- **Adding a shared Windows API:** place it in the matching `platform/` module
  (or add a focused private adapter under `platform/`), depend only on Layer 0,
  gate any post-19041 behavior via `support`, and unit-test pure decisions for
  both Windows 10 and Windows 11.
- **Adding a feature or tab:** keep state, pure policy, and bounded workers
  inside the feature folder (`Layer 3`). Consume shared OS behavior from
  `platform/` and communicate with `App` via `Panel` + `AppEvent` (`events.rs`)
  + `Action` (`ui/hit.rs`). Never import `app`, `taskbar`, or sibling feature
  internals.
- **State and policy:** prefer plain Rust values and pure decisions for
  ordering, selection, hit regions and transitions. Views consume those
  decisions and emit typed actions; drawing does not own domain state.
- **Adapters:** wrap Win32/COM in small functions; validate handles and input
  at the boundary. Track ownership of registrations and native resources.
  Document the thread or apartment requirement where callers need it.
- **Workers:** do slow operations off the UI thread. Keep queues bounded, or
  coalesce/deduplicate work by request key. Stop work when its owner closes
  when feasible; otherwise drop late results before applying them. Send plain
  data back via typed events and create graphics resources on the UI thread.
- **Sharing:** share the capability, not the feature. For example, Shell
  returns BGRA pixels (`platform::shell::icons`), `render::image` uploads them,
  and the dock keeps its own icon cache. A new consumer of Shell pixels does
  not import `taskbar::icons`.
- **Compatibility:** keep settings keys, defaults, saved data and command-line
  behavior stable. Preserve the recovery marker, session lock, and shutdown
  ordering for Windows taskbar replacement. Legacy markers without an owner are
  still accepted at normal startup.

## Preserved Runtime Invariants

- **Notch input:** the HWND stays hidden until its guarded handler is installed. In click mode the closed shell snaps to its final physical rectangle with its native hit region; the new content fades in without delaying input. Opening and hover-mode geometry still animate. Late compositor callbacks are generation-checked, and a lost callback can be recovered by the existing pointer poll. Hover dismissal requires a fresh leave only when the pointer is still over the closed target. No second hit window, global hook or mouse replay.
- **Detached Todo:** one `TodoPanel` owns the protected snapshot, tasks and drafts. The full native window reuses the detached compositor/input host with a distinct HWND, event route and icon; the Notch hands off instead of attaching a second model. Todo and Notes share the same validated motion adapter, independent presentation generations, and per-window DWM opt-outs (`platform::dwm::set_transitions_disabled`); neither changes another app's transition policy.
- **Dock cold start:** first-frame app artwork is a nonblocking request for the
  visible slots only. The bounded Shell worker returns pixels; the UI uploads
  those and repaints the same slots. Built-in Notes does not depend on that
  worker: its icon or vector fallback and its hit target share the first frame.
  Private Notes documents are still read only on demand.
- **Notes window motion:** Notes and Todo keep native Windows transitions for
  Casino; Glide retains its validated owned-HWND opt-out. Casino warm restore
  dispatches native immediately and displays only an exact-launcher Snap Reveal
  three-card local cue with original Arcade Ace pixel-print card art. Native minimize is confirmed before displaying the
  reverse card cue; both are nonactivating, local, and independent of source
  window geometry. No app-sized DWM projection or deferred native restore is
  required. Off and reduced motion preserve native actions and markers;
  cancellation or invalid identity retires the decorative layer.
- **Named Balatro theme:** stock Graphite is replaced by canonical `balatro`
  with the original Arcade Ace tokens. Legacy stock `graphite` is an in-memory
  alias, not a forced config rewrite; custom Graphite and other theme choices
  remain intact. The Settings tile and active theme are the same identity.
- **Theme profile ownership:** `Config` resolves the selected visual profile
  into the existing effective island/taskbar settings. Named design defaults
  separate the stock Balatro/Arcade Ace family from neutral themes; sparse
  typed overrides are keyed by canonical theme identity and retain legacy
  top-level preference compatibility. Central settings writes bind the active
  theme and update only its table; behavior/data keys stay global. Settings
  distinguishes visual groups from all-theme functional settings. A queued
  Dock slider preview, pointer gesture, accessibility action or release is
  valid only for its original profile even when dimensions match. Switching
  uses existing config sync and native reflow and retires stale decoration,
  without cancelling unrelated native actions or rewriting other profiles.
- **Notch Arcade Ace:** stock Balatro with Casino icon style derives
  a dedicated Notch paint/compositing palette. The compact Notch entry points
  explicitly tag their painter and renderer; shared panels, detached windows,
  Dock and Start stay on their own settings. Custom, light and coloured themes
  keep their existing behavior. The optional chrome is decorative, leaving
  native size, input, popup routing, pacing and accessibility ownership intact.
- **Earned impact:** popup celebration ownership is a one-shot receipt on the
  generation actually presented. Settings uses the atomic write's old/new
  semantic state receipt, not a stale view comparison. Todo binds acknowledgements
  to a persisted task identity; notifications and converter require confirmed
  outcomes. All feedback remains decorative and cannot own input or native action.
- **Notification activation:** clicking a notification in the Notch (popup
  banner or Notifications tab) or Dock Calendar flyout grants foreground
  activation on the UI thread, validates live Windows listener access
  (`GetNotification` with bounded `GetNotificationsAsync` fallback), and
  dispatches in two ordered tiers off the UI thread: (1) exact original payload
  activation when still live (verified protocol URI, COM
  `INotificationActivationCallback` via registry/shortcut/manifest CLSID with
  `AllowSetForegroundWindow(ASFW_ANY)` for IPC proxy helpers, or packaged
  `IApplicationActivationManager::ActivateApplication` with original `launch`
  args via `platform::shell::activate_app_with_args`), then (2) verified
  sender-app activation (build-gated Windows 10/11 system-toast destinations,
  foregrounding an existing window via `platform::win_facts::focus_app_window`
  matching exact AUMID/executable, same `PackageFamilyName` sibling, or
  unambiguous verified display name / PE metadata, or launching the verified
  AUMID / `PackageFamilyName` sibling / unambiguous `AppsFolder` or Start Menu
  entry / `App Paths` / registered executable via `platform::shell`). Replaced
  IDs and unsafe URI schemes are refused, and Deskmate never falls back to
  opening Windows' own Action Center panel.

## Checks before delivery

- Add or update a test for a changed decision or a reported regression.
- Run `cargo test --locked --offline --quiet` and
  `cargo test --locked --offline --quiet --features store --target-dir target/store`
  on the project's Windows environment when dependencies are cached. Follow
  CLAUDE.md for the build location and toolchain.
- Confirm `arch_tests` and timer/message uniqueness tests pass in both variants
  with zero new compiler warnings.
- For a Shell or UI change, verify the appropriate Windows entry point: e.g.
  the Shell adapter integration test for actual icon retrieval, or the installed
  dock/notch for input, focus and animation. A fixture render is not a desktop
  interaction test. Record which checks used fixtures and which were live.
- Keep Windows 10 (build 19041 and later) working as well as Windows 11
  (AGENTS.md rule 7): check when each new API or Shell detail arrived, decide
  differences through `support::is_windows_11` or `support::system_backdrop`,
  and test that decision for both builds.
- If a boundary or compatibility behavior intentionally changes, record why,
  the affected consumers, and any migration or recovery plan.

## Ongoing refactoring priorities

1. **Island orchestration:** tab transitions (`app/switch.rs`), popups
   (`app/notices.rs`), applying the config (`app/reconfig.rs`) and the window
   messages (`app/messages.rs`), size and place (`app/placement.rs`) and what
   the closed island watches (`app/watching.rs`) are child modules of `app.rs`,
   which keeps startup, drawing and input routing. Next, make each a tested
   state machine of its own rather than methods on `App`.
2. **Dock behavior:** menus (`taskbar/menus.rs`), the Start flyout
   (`start_host.rs`) and Quick Settings with the calendar (`panes.rs`) are out
   of `taskbar/buttons.rs`, which keeps app buttons, the windows flyout and
   the flyouts' shared input. The host in `taskbar/mod.rs` keeps lifecycle
   and routing; its messages (`messages.rs`), the PC's state (`status.rs`),
   standing in for Windows' bar (`shell_bar.rs`), keeping app buttons current
   (`task_watch.rs`) and the lone Windows key (`start_key.rs`) are beside it.
   Lock down focus and close-to-tray behavior before moving native handlers.
3. **Ratcheted legacy seams:** shrink the remaining cross-feature allowlist in
   `src/arch_tests.rs` incrementally when touching those features (e.g., moving
   calendar date primitives or shared UI switches out of feature panels when
   next modified), rather than via speculative rewrites.

### Desktop launcher

The Layer 4 host in `taskbar/desktop/` owns one primary-monitor tool window,
its own timers and its DirectComposition surface. App startup, monitor and
config changes, Pause and shutdown route through `desktop::sync` and
`desktop::stop`. The opt-in `taskbar.desktop_launcher` requires the active
dock and stock Balatro. The window stays at the bottom of application Z order.
It never reparents Explorer windows, changes the wallpaper or writes the work
area. The common shell classifier excludes DeskmateDesktop from task lists,
fullscreen detection and automatic paste.

The STA worker reads AppsFolder and obtains visible icons through
`platform::shell`. Only names, IDs, pixels and launch results cross its bounded
channels. A query filters registered entries and cannot become a command.
The UI thread keeps the bitmap cache and transforms used by both painting
and picking. Only the first catalog response can start the deal. A page transition
retains at most five outgoing indices for painting and immediately uses the new
entries for input. Catalog replacement invalidates those indices before the
next draw. The animation timer retires at rest. The clock follows the next
minute boundary. An accepted Shell invocation acknowledges dispatch only.
