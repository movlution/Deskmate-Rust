# Deskmate-Rust interaction design

**Every action must produce visible feedback.** This applies to the dock,
Start, the notch, notifications, Quick Settings, dialogs and configuration.
It includes pointer, keyboard, touch, shortcuts and context menus. Motion
should make the result feel responsive and satisfying without making a small
action look bigger than it is.

## What the user needs to see

| Stage | Required visual response |
| --- | --- |
| Input received | Show a pressed state, selection marker, anchored highlight, or updated value at the source of the action. Target the next rendered frame; do not wait for the OS or network. |
| Still working | If the result is not immediate, show a local pending state. Indicate what is pending; prevent duplicate destructive requests without blocking unrelated controls. |
| Succeeded | Confirm the real result with a persistent state change, such as a new count, running marker, toggled icon, or saved value. Add short motion for a visible transition when enabled. |
| Failed, canceled or unavailable | Distinguish these from success. Keep or restore the last confirmed state and show a useful reason or way to retry. If an app refuses to close, keep its running marker. |
| No change | Explain a meaningful no-op where it occurs. Do not animate a success for an already empty list or an action Windows could not perform. |

Use one focused visual cue per stage, not a toast for every click. Success and
error feedback must be understandable without color, motion, or sound alone.

## Motion that supports the action

- Start with a short press-and-release or highlight at the control. For
  outcome motion, prefer a contained fade, collapse, or settle near the
  affected item. Keep icons, hit targets, and keyboard focus stable.
- Start around **70–120 ms** for input feedback and **120–220 ms** for a
  small outcome transition. These are tuning ranges, not delays before
  making the action available. Never block input or delay the real operation
  to finish an animation.
- Follow Windows animation settings. With motion disabled, keep immediate
  pressed, focus, pending, success, and error states; snap to the resulting
  layout rather than sliding, scaling, or staggering it.
- Make motion interruptible. Rapid clicks or wheel input must converge on
  the latest confirmed state, without overlapped flyouts or stale animation
  callbacks. Honor existing Shell focus, activation, and recovery behavior.

## Reference interactions

| Action | Feedback with motion enabled | Confirmed result and reduced-motion equivalent |
| --- | --- | --- |
| Dismiss one notification | Press the dismiss control; the confirmed row briefly fades and collapses, and neighboring rows settle into place. | Update the count and list together. Keep the row and show a local error if Windows does not remove it. |
| Clear all notifications | Confirmation is visible on the button. After confirmation, use one short grouped fade or collapse, not one long animation per notification. | Keep the list until removal is known. Then show the updated count or empty state; preserve any items still present if only some are removed. |
| Launch or switch to a dock app | Press the app icon; while launching, animate an anchored indicator once. On focus, let the active marker settle. Never invent or replay an OS window animation. | Differentiate launch pending, already running, and focused. Use a running/active marker only after Windows reports the matching state. |
| Close or minimize from the dock | Briefly press or highlight the affected app. Settle or fade a running marker only after Windows reports the window state. | Minimized is still running; an app that hides to tray keeps its tray behavior. A blocked or canceled close does not remove the running marker. |
| Open/close the notch, Start, or Quick Settings | Press the launcher and transition one panel in or out. When switching tabs, keep the selected marker and content in sync. | Show the active toggle, correct panel, and visible keyboard focus without motion. No invisible hit targets after closing. |
| Toggle, pin, change a setting, or save | Give the control a small local acknowledgment, then change its visual state when confirmed. | Keep the new icon, value, or label visible. On failure, restore the old state and explain the problem in place. |

## Review gate

For every added or changed action, the change author and reviewer must check:
input feedback, pending if applicable, confirmed outcome, failure/cancel/no-op
if applicable, and the same flow with Windows animation effects disabled.
Recheck rapid input and keyboard activation. A manual check on the installed
surface is required for interaction timing claims; a render fixture verifies
appearance only. Report unverified paths instead of marking them as passed.

For existing surfaces, see [Notch UX](docs/notch-ux.md) and
[Dock and Start UX](docs/dock-ux.md). This document defines the target
behavior; it does not assert that every existing action already meets it.
