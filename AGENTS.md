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
