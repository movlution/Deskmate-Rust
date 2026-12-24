# Deskmate-Rust architecture

Deskmate-Rust is a single native Windows executable. Module boundaries enforce
ownership without adding processes, frameworks, or a separate crate per feature.

## Ownership and dependencies

| Area | Owns | Must not own |
| --- | --- | --- |
| `main.rs`, `app.rs`, `events.rs` | Startup, lifecycle, composition and message routing | New feature-specific rules and storage formats |
| Feature modules, e.g. `notifications/`, `controls/`, `search/` | Feature state, actions and policy; workers owned by the feature | Other features' private state |
| `taskbar/` and panel views | Dock and notch interactions, layout and view state | General-purpose Windows integrations for other features |
| `ui/`, `render/` | Geometry and drawing, UI-thread graphics resources | Background I/O or feature decisions |
| `platform/shell/` | Windows Shell identity validation, lookup, icon/thumbnail pixels and Explorer navigation | Feature state, GPU textures or window orchestration |
| `config/`, `kept.rs`, `settings/` | Config schema, persistence, and the Settings UI, respectively | Unrelated feature policy |
| `setup/`, `update/` | Installation, package identity, and update mechanics | Application feature behavior |

When extending a feature, use the narrowest existing seam:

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
- **Notch input:** the HWND stays hidden until its guarded handler is installed. In click mode the closed shell snaps to its final physical rectangle with its native hit region; the new content fades in without delaying input. Opening and hover-mode geometry still animate. Late compositor callbacks are generation-checked, and a lost callback can be recovered by the existing pointer poll. Hover dismissal requires a fresh leave only when the pointer is still over the closed target. No second hit window, global hook or mouse replay.
- **Detached Todo:** one `TodoPanel` owns the protected snapshot, tasks and drafts. The full native window reuses the detached compositor/input host with a distinct HWND, event route and icon; the Notch hands off instead of attaching a second model. Todo and Notes share the same validated motion adapter, independent presentation generations, and per-window DWM opt-outs; neither changes another app's transition policy.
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
- **Sharing:** share the capability, not the feature. For example, Shell
  returns BGRA pixels, `render::image` uploads them, and the dock keeps its own
  icon cache. A new consumer of Shell pixels does not import `taskbar::icons`.
- **Compatibility:** keep settings keys, defaults, saved data and command-line
  behavior stable. For Windows taskbar replacement, preserve the recovery
  marker and shutdown ordering. Explorer stays available until the requested
  docks have painted, a watchdog holding the process handle acknowledges
  readiness, and the original setting is recorded. A failed display or shell
  handoff gives Explorer its taskbar back. The current takeover and older
  watchdogs serialize recovery through a session lock; a watcher may recover
  only its own marker. After failed recovery the marker remains for retry.
  Legacy markers without an owner are still accepted at normal startup.

The initial dependency guard, `platform::tests::shell_adapter_does_not_depend_on_ui_or_features`,
checks direct crate paths in the Shell adapter. It is a smoke test of that seam,
not a whole-crate dependency analyzer.

## Checks before delivery

- Add or update a test for a changed decision or a reported regression.
- Run `cargo test --locked --offline --quiet` and
  `cargo test --locked --offline --quiet --features store --target-dir target/store`
  on the project's Windows environment when dependencies are cached. Follow
  CLAUDE.md for the build location and toolchain.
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

## Current refactoring priorities

1. **Shell dependency direction:** icons, thumbnail pixels, app identity
   validation, and Explorer navigation now live outside dock and search.
   The existing Search worker is still shared with Start and Notifications;
   only split the worker protocol when these consumers need different lifecycles.
2. **Island orchestration:** tab transitions (`app/switch.rs`), popups
   (`app/notices.rs`), applying the config (`app/reconfig.rs`) and the window
   messages (`app/messages.rs`), size and place (`app/placement.rs`) and what
   the closed island watches (`app/watching.rs`) are child modules of `app.rs`, which keeps
   startup, drawing and input routing. Next, make each a tested state machine
   of its own rather than methods on `App`.
3. **Dock behavior:** menus (`taskbar/menus.rs`), the Start flyout
   (`start_host.rs`) and Quick Settings with the calendar (`panes.rs`) are out
   of `taskbar/buttons.rs`, which keeps app buttons, the windows flyout and
   the flyouts' shared input. The host in `taskbar/mod.rs` keeps lifecycle
   and routing; its messages (`messages.rs`), the PC's state (`status.rs`),
   standing in for Windows' bar (`shell_bar.rs`), keeping app buttons current
   (`task_watch.rs`) and the lone Windows key
   (`start_key.rs`) are beside it. Lock down focus and close-to-tray behavior
   before moving native handlers.
4. **Quick Controls:** the tiles, detail rows and glyphs (`controls/tiles.rs`)
   are shared by the notch's tab and the dock's Quick Settings. The dock still
   takes `draw_switch` from the tab's `controls/panel.rs`; move drawing that
   both use beside the model only when it changes.

Prefer a small, verified migration over a rewrite. The current code has legacy
cross-feature links; do not expand them merely to avoid touching an interface.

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
