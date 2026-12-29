# Deskmate-Rust contributor rules

These rules apply to every contributor and coding agent in this repository.
Read [the architecture guide](docs/architecture.md) and the relevant sections
of [CLAUDE.md](CLAUDE.md) before changing code. This file is the repository-wide
source of truth; tool-specific instruction files only point here.

1. Keep one owner for each feature's state and policy. Separate deterministic
   rules from rendering, Win32/COM calls, storage, and background work.
   Use private modules by default and expose the smallest typed interface.
2. Keep `main.rs`, `app.rs`, and the dock host focused on wiring, lifecycle,
   and event routing. Put new feature decisions beside the feature and their
   tests, not in a global manager. Do not add reverse dependencies from
   shared adapters to the dock, notch, settings, or feature UI.
3. Keep the UI thread responsive. Do not add blocking I/O, COM lookups,
   process waits, or unbounded polling to draw or input callbacks. Use
   bounded, lifecycle-owned work and typed events; ignore stale responses.
   Preserve Windows thread affinity and existing reentrancy guards.
4. Preserve behavior, user data, settings compatibility, shell recovery,
   and standalone/Store differences unless the task explicitly changes them.
   Keep refactors separate from behavioral changes. Do not add a framework,
   crate, service locator, or trait layer merely for consistency; justify it
   with a real boundary or independent consumer.
5. Test the changed behavior and run both Windows variants for runtime changes.
   For UI or Shell changes, exercise the relevant entry point where possible.
   Report exact checks and what remains unverified. Update the architecture
   guide when an owner, boundary, dependency direction, or invariant changes.
6. For any UI or interaction change, follow [DESIGN.md](DESIGN.md). Every action
   must give visible feedback, including with Windows animation effects off.
   Cover applicable pending, result, and failure states and run the design
   review gate before calling a UI change complete.
7. Deskmate supports both Windows 11 and Windows 10 from version 2004
   (build 19041, `support::OLDEST_BUILD`). Every change must keep working on
   both. Before using a Windows API, DWM attribute, WinRT class, Shell window
   class, font, Settings page or app that ships with Windows, check the build
   that introduced it. If it is newer than 19041, give Windows 10 a fallback
   or show the feature as missing (greyed out, as `support.rs` does), never a
   control that silently does nothing. Decide the difference in one place
   through `support::is_windows_11` or `support::system_backdrop`, keep the
   decision a pure function with a test for both builds, and say in the
   report what could only be checked on Windows 11.
8. Keep the Settings window in step with every change. A new or changed
   config key, choice, range or default gets its row in
   `settings/model.rs` (with its words in every language file), or a line
   with the reason in `NOT_IN_SETTINGS` there;
   `every_config_key_has_a_place_in_settings` fails otherwise. A row must
   show what the app really uses: when config.toml holds a value no choice
   stands for, show none chosen rather than a wrong one. When a feature's
   behaviour changes, check that the Settings text describing it is still
   true.
9. Enforce the strict 5-layer dependency direction documented in
   [docs/architecture.md](docs/architecture.md):
   - **Layer 0 (Core):** `log`, `hex`, `i18n`, `support`, `store`, `time`,
     `net`, `autostart`, `layout`, `presence`, `kept` never depend on UI,
     rendering, windowing, shell hosts, or features (`kept` may use
     `platform::dpapi`; `layout` and `presence` may use `config`).
   - **Layer 1 (OS Adapters):** `platform/` (`clock`, `dpapi`, `dwm`,
     `explorer`, `keyhook`, `process`, `registry`, `shell`, `win_facts`)
     depends only on Layer 0 primitives—never on `config`, `events`,
     `monitors`, `panels`, UI, rendering, hosts, or features.
   - **Layer 2 (Display, Rendering, Windowing & UI):** `monitors`, `render`,
     `window`, `ui` must not add reverse dependencies to `taskbar`, `app`,
     `settings`, `setup`, `update`, or features outside documented seams.
   - **Layer 3 (Features):** feature modules never depend on `app`, `taskbar`,
     or `update`, and must not add new cross-feature imports; extract shared
     Windows capabilities to `platform/` or pure utilities to Layer 0 instead.
   - **Layer 4 (Shell Hosts & Composition):** `main`, `app`, `taskbar`,
     `settings`, `setup`, `update`.
10. Preserve the single-owner Windows replacement and non-conflict contracts
    so Deskmate replaces default Windows surfaces cleanly without colliding
    with Explorer or breaking system input:
    - Never run raw `FindWindowW`/`FindWindowExW` for `Shell_TrayWnd` or
      `Shell_SecondaryTrayWnd` outside `platform/explorer.rs` (and
      `taskbar/tray/host.rs`, the sole creator of our `Shell_TrayWnd`).
      Deskmate's own `TrayHost` sits topmost, so raw lookups hit our own PID.
    - All `WH_KEYBOARD_LL` hooks go through `platform/keyhook.rs` on a
      dedicated thread with its own message pump and clean `Drop` teardown.
    - All DWM attribute and backdrop calls (`DwmSetWindowAttribute`,
      `DwmGetWindowAttribute`, `DwmExtendFrameIntoClientArea`) go through
      `platform/dwm.rs` with explicit Windows 10/11 build gating.
    - `SHAppBarMessage` belongs only to `taskbar/appbar.rs` and
      `taskbar/explorer.rs`; `SPI_SETWORKAREA` writes belong only to
      `taskbar/workarea.rs`; `taskbar-hidden.txt` belongs only to
      `taskbar/explorer.rs` and `taskbar/watchdog.rs`; `RtlGetVersion`
      belongs only to `support.rs`.
    - Keep every HWND's `WM_TIMER` IDs and `WM_APP_*` message IDs distinct,
      and unregister every hook, raw-input device, shell hook, or power
      notification on drop/shutdown.
11. Keep the automated architecture guard suite (`src/arch_tests.rs`, plus
    timer-uniqueness tests in `app.rs`, `taskbar/mod.rs`, and
    `settings/window.rs`) green in both standalone and Store builds. Fix
    boundary violations at the source instead of widening allowlists without
    documenting a justified seam in [docs/architecture.md](docs/architecture.md).
