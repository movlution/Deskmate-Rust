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
- **Notch startup:** its HWND remains hidden until its guarded message handler is installed. In click mode only the settled visible button gets a native input region, so even the first click does not depend on the cursor-poll timer. Clear the region before geometry transitions; hover, drag and popup behavior remain separate.
- **Dock cold start:** first-frame app artwork is a nonblocking request for the
  visible slots only. The bounded Shell worker returns pixels; the UI uploads
  those and repaints the same slots. Built-in Notes does not depend on that
  worker: its icon or vector fallback and its hit target share the first frame.
  Private Notes documents are still read only on demand.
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
