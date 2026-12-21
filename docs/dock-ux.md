# Dock & Start UX

This follows the notch rather than reskinning Windows itself. The Windows mark, app icons, pins, order, appbar geometry and keyboard routes stay recognizable. The dock draws the current app as a wider accent mark with a quiet selected surface; a two-part mark means the app has several windows. The Start surface remains selected while Start is open. Quick Settings retains its existing hit regions and separate panel.

- **Stable targets:** the dock’s optional zoom is limited to Start and app icons; how much the icon under the pointer grows is `[taskbar] zoom_size` (110–200 %, 125 by default; Settings: Zoom size). Icons grow from their foot into the screen; while they grow they are drawn in a click-through window over the dock (`bar/pop.rs`), so a large zoom stands out of the glass. The former `icons` size key is read and ignored. Scrolling Start is scoped to the list, not the search/header or footer. Pressing one Start item and releasing on a different one cannot launch it, even if a background search updates the list.
- **Clear hierarchy:** Start has a compact title, a search field that is ready to type into, recent apps with their names, an All apps jump above the fold, and persistent Settings, File Explorer and Power. An unobtrusive scroll marker appears only when the list overflows. Explicit keyboard selection stays on the same search result as other results arrive, if the selected result is still present.
- **Motion:** Start fades at a fixed size so its visible and clickable geometry match. It and the dock’s hover zoom honor the Windows animation setting; no change to Quick Settings motion or its previous fixes.

References: [Fluent content transitions](https://learn.microsoft.com/en-us/windows/apps/design/motion/content-transition-animations), [Windows client animation preference](https://learn.microsoft.com/en-us/windows/win32/winauto/client-area-animation), [Fitts's pointing study](https://pubmed.ncbi.nlm.nih.gov/13174710/). These are design inputs, not a claim of time savings without a user test.

## Start app context actions

Right-click an app in Recent, All apps or search, or use the keyboard context-menu key on a selected app. The menu comes from the Windows AppsFolder item; commands vary by app and Windows version. The dock has its own pins, separate from the Windows Start pin list. Existing dock pins are recognized by app identity or a matching desktop program. If the Shell cannot supply commands, the fallback has Open and the dock pin action. File results and Settings results do not get app-only commands.

## Window card feedback

`[taskbar] window_effect` (Settings: Window effect) chooses `casino` (the
default), `glide`, or `off`. Casino also gives feedback for native window
controls, without taking over the action from Windows.

**Casino**: a click-through overlay adds feedback after Windows confirms the
action (`taskbar/card/title_motion.rs` and `title_motion/window_morph.rs`). The
overlay draws an ace and gold outlines, not a capture or thumbnail of the
app. It never delays activation or launch, moves or hides the real window,
takes focus, overrides Windows' own minimize/restore animation, or catches
input.

- **Minimize:** The window's outline contracts into a face-up ace, then the
  ace travels to its actual dock icon. The window stays open and its
  running indicator remains. If the icon isn't visible, Windows minimizes
  normally without the extra effect.
- **Open / reopen from the dock:** The ace travels from the clicked icon and
  expands into the confirmed, visible window bounds. The card-to-window
  morph reverses the same shape, corner and opacity progression used by
  minimize. Reopening a minimized window requires the same window identity.
  A launch requires a successful shell request and a newly observed foreground
  window in the clicked app's group. The overlay starts only after the
  destination settles and plays once. A failed or late launch, a different
  foreground app, a missing icon, opening outside the dock, and switching
  to an already-visible window leave the action to Windows alone.
- **Maximize / Restore:** Gold corners move between the actual window bounds.
  The dock follows its existing hide setting. Ordinary moves, true
  fullscreen and reopening a minimized window are not caption restores.
- **Close:** After the window is gone, the card turns face down and fades
  inside the former window bounds. Hiding to tray or cancelling a save
  prompt is not a close. Other grouped windows keep their running indicator.

When Windows animation effects are off, Casino skips these extra cues.

**Glide**:
When Windows confirms that a window opened or came back, a thin line of
light in the app's own colour (taken from its icon, lightened; the accent
colour for grey icons) flies out of the dock icon onto the window
(`taskbar/card/glide.rs`). It moves on a damped spring that lands in about
135 ms, with Windows' own opening, overshoots a little, and settles; in the
middle it is lifted off the dock, so it reads as thrown. A soft ripple leaves
the edge as it lands, and it is gone by 400 ms. Nothing tints or shines over
the window: people open windows all day, and that tired them. An open within
400 ms of the last one is left to Windows alone, so quick clicks don't flash.

When a window is confirmed closed or minimised, the light starts faint on
the window and is drawn back into the icon in 320 ms, faster and faster,
narrower in the middle, brighter and denser only as it nears the icon. The
icon swallows it: it swells, gives and lights up (`motion::Kind::Gulp`), and
a fan of sparks leaves it.

Why this shape: the eye follows one object from its source to where it goes,
so the window seems to come from the icon; a spring that overshoots feels
physical where a curve feels mechanical; a ripple marks the
moment it is done; open and close differ, so each is read at once; and the
end of the close is the strongest beat, as the end is what people remember.

Everything is compositor key frames on a click-through overlay, timed by the
dock's speed; nothing runs per frame. The dock acknowledges the click at the
icon first, by its press; no outline waits on the icon. A timeout is
unconfirmed, not a successful close, so the native running marker stays
truthful. With Windows animation effects off, the dock uses static cues.

With Glide or Off selected, while an app is starting, the dock can still deal
its three-card deck at the icon. This separate press feedback is based on
the `DockWindowMotion` effect in Deskmate .NET: the cards rise as a face-down
stack, then spin out like a dealer's
flourish, each turning over three times in a small arc, the middle one
first, and land face up in a fan with a slight pop. A close or minimise
whose window can't be measured gathers the cards back instead of the light.
The fronts show ace ranks and suits, not app logos. The deck works on all
four dock edges, a deal takes 720 ms and a gather 440 ms, and different
icons play at once (up to four decks). A click on another app never drops
an earlier app's answer.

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

### The casino's icons

`[taskbar] icon_style = "casino"` (the default; `"plain"` gives what is
described above) plays the casino's motions instead: a clicked app icon turns
over like a card and back (`Kind::Flip`, 460 ms; Start still bounces), an app
asking for attention gets a gold highlight and ring while it asks and a glint
of gold runs over it twice (`Kind::Glint`, 1.3 s), a badge is a gold coin
that spins as it falls, a pinned app is dealt in face down and turned up
(`Kind::Deal`, 720 ms), and an unpinned app without windows leaves as a card
turned face down and taken off the table (`Kind::Leave`, 640 ms; `Bar::leave`
keeps a picture of it, as its button is already gone). `[taskbar] hover =
"cards"` (or `"zoom"`) lifts the icons under the pointer a little higher with
a white card edge and fans them out about their feet. `[taskbar] marks =
"chips"` (or `"lines"`) marks running apps with poker chips, three stacked
for several windows and a glowing gold one for the app in front. While
anything moves the icons are drawn in the click-through window over the dock
(`bar/pop.rs`), so dealt and leaving cards can go past its glass. With
animations off only the still parts show: chips, coins and gold.

The Start menu follows the same key (`StartMenu::casino`, `start/hand.rs`,
`start/draw.rs`). It lies on green felt in a thin gold edge, and its top is a
row of upright cards. Above it, one bar holds three sets, each with how many
cards it has: **Recent** (what was opened from Start; while that is empty
the pins stand in, and the line below says so), **Pinned** (the dock's pins)
and **All apps**. A click on a set, or Tab, turns the shown cards face down
in a wave from the left and the new set face up the same way (`flip_ms`,
about a quarter second each); the menu's cards turn up as it opens too. Five
whole cards show, names below their pictures; ← →, the wheel over the row,
the ‹ › beside the page dots, or the selection coming up from the list slides
the row a card at a time to keep the picked one near the middle and never
past an end (`first_shown`, `SLIDE_MS`). The card under the pointer or the
keys stands up; the selected one is edged in gold, and the line below names
it with "Enter to open". Only while cards turn or the row slides does
`TIMER_FLIP` redraw the menu; with animations off they are simply there.
Letters, lines, the focus and the selected row's chip are gold
(`gold::on_glass`, deeper on light glass), and power is a gold coin that
brightens while its choices show. The colours live in `taskbar/gold.rs`.
