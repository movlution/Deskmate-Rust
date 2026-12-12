# Dock & Start UX

This follows the notch rather than reskinning Windows itself. The Windows mark, app icons, pins, order, appbar geometry and keyboard routes stay recognizable. The dock draws the current app as a wider accent mark with a quiet selected surface; a two-part mark means the app has several windows. The Start surface remains selected while Start is open. Quick Settings retains its existing hit regions and separate panel.

- **Stable targets:** the dock’s optional zoom is gentler and limited to Start and app icons. Scrolling Start is scoped to the list, not the search/header or footer. Pressing one Start item and releasing on a different one cannot launch it, even if a background search updates the list.
- **Clear hierarchy:** Start has a compact title, a search field that is ready to type into, recent apps with their names, an All apps jump above the fold, and persistent Settings, File Explorer and Power. An unobtrusive scroll marker appears only when the list overflows. Explicit keyboard selection stays on the same search result as other results arrive, if the selected result is still present.
- **Motion:** Start fades at a fixed size so its visible and clickable geometry match. It and the dock’s hover zoom honor the Windows animation setting; no change to Quick Settings motion or its previous fixes.

References: [Fluent content transitions](https://learn.microsoft.com/en-us/windows/apps/design/motion/content-transition-animations), [Windows client animation preference](https://learn.microsoft.com/en-us/windows/win32/winauto/client-area-animation), [Fitts's pointing study](https://pubmed.ncbi.nlm.nih.gov/13174710/). These are design inputs, not a claim of time savings without a user test.

## Start app context actions

Right-click an app in Recent, All apps or search, or use the keyboard context-menu key on a selected app. The menu comes from the Windows AppsFolder item; commands vary by app and Windows version. The dock has its own pins, separate from the Windows Start pin list. Existing dock pins are recognized by app identity or a matching desktop program. If the Shell cannot supply commands, the fallback has Open and the dock pin action. File results and Settings results do not get app-only commands.

## Window card feedback

Four charcoal corner marks trace the confirmed window. They settle into its
corners on open (320 ms) and draw inward toward the dock on close (280 ms).
The center stays completely clear; no accent-colored fill, glow, or bright
rim covers the window. The outline is click-through and survives the dock
tucking away. Windows still owns focus and close-to-tray behavior.
The dock acknowledges the request at the app icon first, by its press and
the deck; no outline waits on the icon, as one that stayed until the app
answered looked stuck. It then animates the window outline only after it
observes the native result. A timeout is
unconfirmed, not a successful close, so the native running marker stays
truthful. With Windows animation effects disabled, the dock uses static cues.

The icon also gets its own three-card deck, based on the separate
`DockWindowMotion` effect in Deskmate .NET. On launch or restore, the cards
rise as a face-down stack, then spin out like a dealer's flourish: each
card turns over three times in a small arc, the middle one first, and lands
face up in a fan with a slight pop.
After a confirmed close or minimize, the cards turn face down in reverse order
and return to the icon. The fronts show ace ranks and suits, not app logos.
The deck is independent of the window outline, works on all four dock edges,
and respects the Windows animation setting. Nothing waits: a deal takes
720 ms and a gather 440 ms, both start at the click or answer, and different
icons play at once (up to four decks). A new animation on an icon whose deck
is still playing turns the cards round from where they are, without jumping
back. A click on another app never drops an earlier app's answer.

## Full width

`[taskbar] shape = "full"` lays the dock along the whole edge, square and
flush, like Windows' own taskbar (`DockParts::stretched`): Start and the apps
in the middle, moved back only as far as the tray needs, and the tray, clock
and Show desktop at the far end. It keeps the same length, so it never
springs; the zoom, presses and icon motions work as on the other shapes.

## Press feedback

Every part the dock, its menus, Start, Quick Settings and the window
previews light on hover also answers a press, with either button: its light
darkens to about twice its hover shade and gives way to 94% around its middle
in 70 ms, then springs back with a small overshoot when let go, or fades if
the pointer leaves. It is one effect of the shared glass highlight
(`IslandVisual::press`), so every surface looks the same. With Windows'
animation effects off, only the shade changes. A tucked dock shows no press.
Keyboard activation keeps its selection highlight and has no press of its own.

A click on Start or an app icon also bounces the icon (`taskbar/motion.rs`):
it gives to 86%, grows to 114% and settles, in 380 ms. The same few redraws
on a 15 ms timer show what changed by itself: an app that starts asking for
attention wiggles its icon (640 ms), a badge whose count rises drops onto the
icon like a coin and hops once (520 ms), and a freshly pinned app pops in
with a gleam (460 ms). The dock compares what it drew last with what it
draws now (`motion::news`), so nothing is polled. None of it plays with
animations off or while the dock is tucked.
