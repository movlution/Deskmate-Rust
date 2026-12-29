# Notch UX: a quiet, recognizable surface

The notch is peripheral until intentionally opened. Keep its existing silhouette, theme, panel order, size, and hover/click settings. In the open state, put the current panel’s name on the left, a stable row of icons in the center, and the optional update action at the far right. The selected icon has both a surface and a short marker. A divider keeps navigation separate from content without using another card.

## Arcade Ace direction

The product-wide [DESIGN.md](../DESIGN.md) defines the Balatro-inspired gamified productivity direction. In Casino with unmodified stock Balatro, the compact Notch derives cream text, navy card stock, wine selection and fine matte-gold detail; other theme choices stay literal. Stock Graphite resolves to Balatro for existing
configurations (custom Graphite is preserved). Functional accent and opacity follow Settings. Keep existing shape, target geometry, tab content and user data unchanged. The short local rail and acknowledgement cues follow existing speed and reduced-motion settings; never delay the real interaction.

## Evidence and design decisions

| Observation | Design decision | What it does not establish |
|---|---|---|
| Wiedenbeck’s icon/label study found better perceived ease of use for icon-plus-label in its test interface. [Study](https://doi.org/10.1080/014492999119129) | Always show the name of the selected panel alongside the persistent icon rail. | Labels on every icon would not necessarily fit or help in a compact notch. |
| Fitts showed that target width and distance affect pointing time. [Study](https://pubmed.ncbi.nlm.nih.gov/13174710/) | Keep icon positions fixed across switches. Dense layout targets are at least 24 × 28 DIP at the supported minimum width. | This does not replace user testing or assert WCAG compliance for a desktop app. |
| Bartram et al. found that motion can improve detection but also distract depending on the motion and task. [Study](https://scholars.unh.edu/ccom/979/) | Keep idle quiet and remove sideways travel when switching panel content; use a short fade after an intentional action. | No measured improvement in task time is claimed. |
| Fluent recommends motion that explains UI changes; Windows exposes the user’s client animation preference. [Fluent motion](https://learn.microsoft.com/en-us/windows/apps/design/motion/) · [Win32 preference](https://learn.microsoft.com/en-us/windows/win32/winauto/client-area-animation) | Respect the OS animation setting for shape transitions and panel switches. | The dock and unrelated apps keep their own animation behavior. |

## Interaction checks

- The content viewport height is unchanged. Dock settings and user configuration are untouched.
- Test hover open, click open, and pointer-leave close with existing settings.
- Switch Calendar → Search → Clipboard in quick succession. The displayed name and selected icon should match the final panel; content-scrolling should not unexpectedly change panels.
- With the notch focused, Ctrl+Page Up/Down switches panels; its text fields still receive other keys.
- Check 100%, 125%, 150%, and 200% scale. Check full tab order, a short order, and update availability.
- Turn off Windows animation effects and confirm the notch switches without sliding or fading.

## Keyboard

Press Ctrl+Alt+Space to open the notch and take keyboard focus deliberately. Hover still does not take focus. Use Tab or Shift+Tab to move among the visible tabs and controls, Enter or Space to activate the outlined item, and Escape or Ctrl+Alt+Space again to close. When editing text, Escape leaves the editor first. Use the arrow keys to adjust the selected volume, brightness, or playback position; Home and End go to the ends of those ranges.

Windows UI Automation exposes the visible tab selectors and named actions in Notes, Todo, Clipboard, Calendar, Notifications, Widgets, Search, and the supported audio/display controls. It can focus the editor without exposing note bodies, clipboard contents, or notification messages as accessible names or values. Other panels may have keyboard actions without corresponding UI Automation labels.

## Opening

The closed island opens on hover by default: the pointer rests on it for
`hover_delay_ms`. With `[island] open_on = "click"` (Settings, Behaviour, "Open
with") only a click opens it, so the pointer can cross it on the way to a tab
or a menu. Then the closed island takes clicks on its own shape only, and
every other click still reaches the window behind it. A notification's popup
still opens its app when clicked. Closing is the same in both: the pointer
leaves, or a click lands outside.

## Little celebrations

When the minute changes, the closed clock turns over like a split-flap
board (`app/flap.rs`): only the digits that change, the top half folding
down and the new bottom half unfolding, in 340 ms, with a faint seam between
them. A clock that hasn't been seen for over a minute comes back without
turning. A timer that runs out and fully successful file conversion may earn one
local celebration on the actual presented result (`render/island/confetti.rs`).
The Arcade Ace variant uses three tiny cards, two diamonds and two sparks in
the bottom popup belt, with a 680 ms Normal duration. Other themes retain the
existing festive confetti. A generation-bound receipt belongs to its own
popup; an intervening popup, redraw, expiry, hidden output or reduced motion
must not replay it. Errors, cancellations and partial conversions do not earn
success effects. Both are skipped with Windows' animation effects off.

A few more small motions make changes easy to see. In a volume or
brightness popup, only the digits that change roll like an odometer, up when
the value rises, and the bar glides to its new level (`popups/roll.rs`,
260 ms). Caps Lock and the microphone make the island nod: it stretches a
little and settles (`IslandVisual::nod`, 330 ms, by Windows). A new song's
cover turns over like a card, in the closed island and in the open Music tab
(`ui/turn.rs`, 420 ms): the old one narrows to its edge, the new one widens
a little past its size. The closed island's redrawn motions share one timer
(`app/frames.rs`) that runs only while one of them does.

## Confirmed impact

Completed or reopened Todo items receive a bounded, exact-item stamp only
after durable data is accepted. Notifications use the same confirmed dismissal
animation and stamp, never a speculative response. Converter progress and full,
partial, failed or stopped outcomes retain different visible states and real
output actions. Quick Controls indicates pending work without inventing a state.
These preserve the hit layout and follow the approved style, speed and
accessibility settings.

## Press feedback

A press on the open island shows at once. Tabs and the update button, lit by
hovering, darken and give way as on the dock. Any other button lights up while
held and fades when let go. That includes a notification's popup, which opens
its app. The light stays while the pointer stays on the part. Parts that are
dragged, such as sliders, and text being selected show their own
state instead. With Windows' animation effects off, only the shade changes.

## Music

With synced lyrics on, the words are the panel's centre: a short head (art,
title, one quiet line of artist, app and "Paused", the buttons and volume),
three lines of lyrics, and the seek line with its times beside it at the
bottom. The line being sung is big and bright, the next dimmer, the last
dimmer still; a long line gets smaller before it is cut. When the song moves
on by one line, the lines slide up a line's height in 300 ms; a seek or a new
track jumps, and with Windows' animation effects off nothing slides. While
LRCLIB is asked, it says "Looking for lyrics…"; when it has none, "No lyrics
for this track". With lyrics off, or a track without a title, the head is
bigger and centred as before. App ids that end in a made-up hash
("Browseros.4mmq…") are shown by their name only.

## Clipboard

Every action shows its result on the card it touched. A click copies the
item back and the card says "Copied" for a moment ("Pasted" when it was
pasted, "Couldn't copy" in red when Windows refused), and the strip goes back
to the start, where the item now is. Deleting or clearing takes items out at
once and shows a pill, "Deleted" or "3 cleared", with Undo for five seconds;
pictures are removed from disk only after that. "Clear unpinned?" asks again
and gives up by itself after a moment.

The filters show how many items each has, and empty ones are faint. Pinned
cards have an accent outline. Text starts at the top of its card. When there
is more to either side, a round arrow at that end moves by most of a page; the
wheel still scrolls. Paused copying shows as a pill that says so. In the
search field, Enter copies the first match.

## Notes

Opening a note or returning to the tab shows its first line. The selected
title comes into view in the list and has a short accent mark. The list and
the note scroll independently, and each shows a slim mark along its right
edge when more content is kept than fits. The editor gains an outline when
it takes the keyboard. Page Up and Page Down step through a note by the
visible height less a line, Ctrl+Home and Ctrl+End jump to the start or end,
and typing or keyboard navigation brings the caret into view again after
scrolling.

## Taking things off

What is taken off a list can be put back for five seconds, in every tab:
clipboard items, files on the shelf (only the shelf's list; the files
themselves are never touched), what Search remembers as recent, and a
reminder. A pill at the bottom says what happened, "Removed", "6 removed" or
"Reminder deleted", with Undo beside it (`ui/undo.rs`). The removal is saved at
once and Undo saves the list again, so nothing is half done if the app ends.
Closing the island ends the offer. Things that can't come back ask first
instead: a note, screen time's history, all notifications, ending a task.
