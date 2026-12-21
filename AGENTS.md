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
