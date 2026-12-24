# Deskmate-Rust interaction design

**Every action must produce visible feedback.** This applies to the dock,
Start, the notch, notifications, Quick Settings, dialogs and configuration.
It includes pointer, keyboard, touch, shortcuts and context menus. Motion
should make the result feel responsive and satisfying without making a small
action look bigger than it is.


## Product direction: Arcade Ace (gamified productivity)

**Design north star:** Deskmate is a productivity-first Windows workspace with
the tactile, expressive feel of a card game inspired by Balatro. It should
reward deliberate actions with legible feedback, not turn basic desktop work
into a game users must play. This is the long-term direction for all new UI
and animation work, not just the Casino Dock.

### Visual language

Use original assets and motifs: printed playing cards, stepped/pixel edges,
geometric patterned backs, small suit-like symbols and matte gold ink. Do not
copy Balatro's sprites, logos, UI assets or copyrighted audio. The reference is
the feeling: a deck fans, a card flips from its back to its face, a result
lands with a satisfying but contained response.

| Token | Reference color | Intended use |
| --- | --- | --- |
| Stage / dark navy | `#171A29` | Calm Notch/body canvas; retain shell backdrop and opacity. |
| Card stock | `#23273A` | Content tiles and grouped rows, not every empty area. |
| Indigo | `#435278` | Secondary card/chrome, patterned backs. |
| Cherry / wine | `#85374B` | Selected cards and active surfaces; never the only signal. |
| Cream | `#F4E8CC` | Legible text and card faces; preserve actual app artwork. |
| Steel | `#B0BACB` | Subtext and inactive information. |
| Matte gold | `#D2AB6A` | Fine borders, small print marks and success ticks; no glare. |

These are reference tokens, not permission to override user choices.
Use the existing style/theme gate and scope it to the surface being changed.
Casino Dock and the approved Arcade Ace Notch provide the first examples.
**Balatro** is the named built-in theme replacing stock Graphite, using the
original Arcade Ace palette. Existing stock `graphite` selections resolve to
`balatro` without rewriting the file; explicitly customized Graphite is kept.
Other named themes retain their own palettes and now have a separate editable
visual configuration profile. Their future redesigns are separate. Stock
Balatro earns the Arcade Ace decorative motion with Casino style; Plain, Light,
colored, wallpaper, custom, system accent, opacity and reduced motion choices
remain respected. Do not silently theme unrelated windows or rewrite settings.
Maintain semantic danger, availability, muted and success states; distinguish
them with text/icon/position, not color alone. Use original icons, readable
system text, consistent spacing and accessible focus. Pixel motifs decorate
cards; body text is not pixelated.

### Theme profiles: isolated design, animation and palette

Theme is a complete visual design profile, not merely a tint. A stock theme
has its named palette, default motion, decorative motifs, and visual feedback.
Balatro owns the original Arcade Ace design; other stock and custom themes
retain their palettes and neutral default appearance and motion until their
individual redesigns are approved. Do not spread the latest theme's ornament,
print palette, cards, or result effects to unrelated themes. Explicit legacy
profile choices remain compatible; distinguish these from the built-in design
family rather than silently migrating custom themes or discarding settings.

**Settings presentation:** choose a theme in Appearance, then customize only
its meaningful controls (e.g. animation pace/effect, geometry, opacity and
zoom). The built-in style, decorative icon art, hover language and running
marks are design decisions belonging to that theme, not a list of unrelated
presets in the normal Settings flow. Keep native/Off and OS accessibility
choices available. Mark scoped groups with their current theme, distinguish
all-theme functional groups, and show dependent controls only as applicable
or disabled with a clear reason; saved preferences must survive switches.
Keep controls readable and keyboard/UI Automation accessible across themes,
scales, and languages. The Settings preview must use the effective profile.

Store the selected theme's visual configuration independently under
`[theme_profiles.<theme>.taskbar]`, `[theme_profiles.<theme>.island]`, and `[theme_profiles.<theme>.music]` (tint only).
Visual controls including Dock shape, height/gap, zoom amount, hover, running
marks, icon style, window effect and animation speed, and Notch shape,
sizes, corners, offset, opacity, solid/idle appearance, line mode and music tint resolve
from that theme. Editing one theme must never rewrite another theme or the
legacy global baseline. Geometry, pace and other compatible visual values
inherit the existing baseline. Historical global Casino/Cards/Chips/Casino
(default values) no longer select the design for every theme: those defaults
resolve to the named design family. Divergent legacy preferences, including
motion Off, and explicit theme profile fields remain effective; the raw file
is not rewritten. A new theme may define different defaults without resetting
deliberately saved overrides. Preserve custom palette definitions and user
Windows accent/reduced-motion preference.

Operational settings are not visual profile data: monitor selection, edge,
auto-hide/overlap, fullscreen/dodge, opening input policy, pins, app visibility,
notifications permissions, keyboard shortcuts, data and service options remain
global and independent. A change of theme may update physical geometry and
appearance only through existing safe placement and reservation paths.
Never let an interaction started under one theme (especially a slider drag,
queued preview, keyboard or accessibility action) write or temporarily apply
to another theme, even when their values happen to be equal. Capture the
canonical theme identity; reject stale saves, provider actions and previews.
Theme switching must retire stale decorative tracks and pending visual
acknowledgements without replaying or undoing genuine native actions. The
open and minimized detached Notes/Todo surfaces must not retain a previous
palette on restore. Settings reads the effective active profile, and switching
preserves each profile's previous values. For every future visual change,
audit all consumers of the same style/pacing keys and compare the target
theme, a neutral theme, a custom theme, and reduced motion before shipping.

### Gamification and motion

- **Anticipation → reveal → settle.** A deliberate press gets immediate tactile
  feedback; a meaningful launch/restore may reveal cards in a short stagger;
  a confirmed outcome lands or settles. Minimize reverses the deck, and close
  folds/fades. Do not run the same celebration twice for one input.
- **Meaning before spectacle.** Use one primary local cue; optional secondary
  accents are small and low-opacity. No full-window tint, bright green/white
  flash, continuous motion, artificial window-size projection or unnecessary
  shake. Real windows open, restore, minimize and close natively.
- **Timing is intentional.** Follow the existing Settings speed and Windows
  animation preference. Input feedback starts on the next frame; begin with
  70–120 ms / 120–220 ms small-result cues. Existing expressive Deck flows
  may use verified Normal durations (720 ms cold deal, 750 ms warm reveal,
  530 ms reverse minimize, 440 ms gather) without delaying native actions.
  New motion must be interruptible, bounded and deterministic, with a static
  equivalent when motion is off.
- **Earned rewards, not fake engagement.** A completed Todo, successful
  conversion, app launch or other verified result can earn a small card tick
  or a rare celebration. Keep progress/pending/error honest. Do not invent
  scores, streaks, coins, gambling mechanics, addictive/unnecessary loops,
  rewards for failure, or hide productive functions behind animations.


### Visual impact and feedback contract (required for every feature)

The Balatro-inspired quality bar applies to **both visual impact and visual
feedback**, not just palette and card art.

- **Impact** is the felt weight of a deliberate action: a short compression
  and release, anchored reveal, controlled overshoot, a tiny stepped highlight
  or a decisive settle. Its intensity must match the importance of the action.
- **Feedback** communicates the authoritative state: pressed, pending,
  confirmed, failed, canceled, unavailable or unchanged. A beautiful cue must
  never imply a result that has not happened.

| Impact tier | Example | Visual treatment |
| --- | --- | --- |
| 0 - ongoing | Idle, timer updates, reading | Quiet stationary UI, no attention-seeking loop. |
| 1 - contact | Hover/press, slider scrubbing, keyboard focus | Short local compress/tint/tick; state is visible immediately, input never waits. |
| 2 - confirmed change | Toggle, selection, saved setting, dismissed notification, completed/reopened Todo | One card-like mark or settle at the item; update persistent state with the real result, keep failure/cancel distinct. |
| 3 - earned milestone | Successfully published conversion or confirmed timer finish | A short original card/diamond or print-spark accent at the actual result; one receipt per displayed confirmed event, never on click or unconfirmed/partial result. |
| 4 - native app transition | Cold launch, restore, minimize, close | Existing three-card local reveal/reverse motion tied to the exact app/launcher; actual HWND action remains native. |

For every interaction implement the smallest useful visual cue, and choose
one owner for the cue (input contact, pending feedback, result or window
motion). Repeated and overlapping requests must coalesce or retire stale
visuals without delaying other controls. A reward queued behind a different
popup is tied to its own presented result; old results cannot replay or grant
rewards for another event. Reduce Motion preserves state and static focus,
not an abbreviated unwanted animation. Use matte gold as ornamental ink;
system accent remains semantic, and error/destructive states never celebrate.
No flashes, intrusive screenshake, oversize glow, gambling mechanics or
artificial app-window deformation. Every meaningful visual must have a real
confirmed cause, stable target and a documented accessibility equivalent.

For new feedback implementations, demonstrate input → actual confirmation →
visual settle at normal pace, including keyboard or accessibility invocation,
rapid repeat, failure, cancellation and reduced motion. Inspect the actual
production rendering and native entry point, not merely a preview.

### Application-wide design map

| Surface | Target direction | Preserve |
| --- | --- | --- |
| Dock / taskbar | Original Ace deck, flip, fan, tuck, tactile icon mounts and chips | App icon identity, pinned/unpinned parity, exact window actions, fullscreen yield, size and work area. |
| Notch / quick controls | Quiet dark card stock, selected cherry tab, matte print edge and restrained local reveal | Existing sizes, hover/click, slider response, content viewport, app/notification routes, keyboard and accessibility. |
| Start / search | Deck-like selection and search result rows with concise feedback; propose preview before redesign | Keyboard search, filtering, actual app launching, independent colors and existing settings. |
| Notifications | Calm cards, app icon plus honest status, local dismiss/confirm | Exact notification identity and actions; don't invent chat targets or falsely report activation. |
| Notes / Todo | Clear paper/card hierarchy; completed tasks earn a shallow tick or settle | Long-form text readability, editing, draft persistence, filtering, dates and detached/native windows. |
| Converter / tools / Task Manager | Card-like task state and progress; only real success earns an accent | Actual supported capabilities, file integrity, error/cancel, destructive confirmations, process identity and responsiveness. |
| Settings / dialogs | Clear grouping, direct controls, visible focus and confirmed value changes | No theatrical delays, stable controls, existing user theme and accessibility options. |

These are target principles, not a claim that every surface already uses the
new design. Roll out incrementally: understand the feature and preview major
visual/motion changes before implementation. Keep approved functionality and
layout unless a separate UX change is requested. Validate real behavior before
adding features. Avoid public release until the chosen candidate is approved.

### Required implementation and review checklist

1. Identify the real user action, authoritative state, style gate and intended
   feedback. Compare current comparable surfaces before making changes.
2. Preserve hit geometry, focus/input ownership, exact OS actions, saved data,
   fullscreen/monitor behavior, and independent styles. Use cached/bounded
   rendering; do not block input or add polling/allocations on the hot path.
3. Check opening, closing, success, pending, failure/cancel/no-op, repeated
   gestures, stale callbacks, hover, keyboard, reduced motion and all speeds.
4. Check readable content and semantic colors at supported sizes, themes,
   100/125/150/200% DPI and relevant dock edges. Do not falsely claim every
   machine or hardware case from a screenshot.
5. Inspect frame sequence and timing at normal speed on the target build.
   Distinguish mockup, offscreen production renderer, isolated native fixture
   and actual installed desktop verification. Use synthetic fixtures to protect
   private content; report any live flow that could not safely be verified.
6. For major changes obtain independent review, run both Windows variants,
   check real data/installer safety, and record results and limitations.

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
