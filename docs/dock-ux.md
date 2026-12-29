# Dock & Start UX

This follows the notch rather than reskinning Windows itself. The Windows mark, app icons, pins, order, appbar geometry and keyboard routes stay recognizable. The dock draws the current app as a wider accent mark with a quiet selected surface; a two-part mark means the app has several windows. The Start surface remains selected while Start is open. Quick Settings retains its existing hit regions and separate panel.

- **Stable targets:** the dock’s optional zoom is limited to Start and app icons; how much the icon under the pointer grows is `[taskbar] zoom_size` (110–200 %, 125 by default; Settings: Zoom size). Icons grow from their foot into the screen; while they grow they are drawn in a click-through window over the dock (`bar/pop.rs`), so a large zoom stands out of the glass. The former `icons` size key is read and ignored. Scrolling Start is scoped to the list, not the search/header or footer. Pressing one Start item and releasing on a different one cannot launch it, even if a background search updates the list.
- **Clear hierarchy:** Start has a compact title, a search field that is ready to type into, recent apps with their names, an All apps jump above the fold, and persistent Settings, File Explorer and Power. An unobtrusive scroll marker appears only when the list overflows. Explicit keyboard selection stays on the same search result as other results arrive, if the selected result is still present.
- **Motion:** Start fades at a fixed size so its visible and clickable geometry match. It and the dock’s hover zoom honor the Windows animation setting; no change to Quick Settings motion or its previous fixes.

References: [Fluent content transitions](https://learn.microsoft.com/en-us/windows/apps/design/motion/content-transition-animations), [Windows client animation preference](https://learn.microsoft.com/en-us/windows/win32/winauto/client-area-animation), [Fitts's pointing study](https://pubmed.ncbi.nlm.nih.gov/13174710/). These are design inputs, not a claim of time savings without a user test.

## Start app context actions

Right-click an app in Recent, All apps or search, or use the keyboard context-menu key on a selected app. The menu comes from the Windows AppsFolder item; commands vary by app and Windows version. The dock has its own pins, separate from the Windows Start pin list. Existing dock pins are recognized by app identity or a matching desktop program. If the Shell cannot supply commands, the fallback has Open and the dock pin action. File results and Settings results do not get app-only commands.

## Balatro Alt+Tab

Hold Alt and tap Tab to cycle through all eligible windows on one screen.
Cards share a balanced grid on the foreground monitor. Shift+Tab reverses
direction. Left and Right cycle, Up and Down move to the nearest column
in the adjacent row. The heading includes the window title in dense grids.
Release Alt, press Enter or click a card to switch. Escape, a right click
or a click outside the cards cancels. A quick tap skips drawing the cards.
Ctrl+Alt+Tab stays with Windows. Pausing Deskmate or leaving stock Balatro
returns Alt+Tab to Windows. Custom palettes retain the native switcher.

At Normal speed the deck deals over 520 ms and gathers over 390 ms, including
the stagger. The selected card rises and straightens over 245 ms. The spiral flows at
Normal speed while the switcher is visible, independently of the card
speed setting. Turning off Windows animation effects keeps it still. Reopening
the same set on the same monitor reverses the gather where it left off.
Focus switches on confirmation. The closing cards no longer take input.
Windows thumbnails remain upright and fade out before the card flips.
With Windows animations disabled the same grid appears and closes instantly
after the quick-tap threshold, with a visible gold border on the selection.

## Animation speed
The existing Animation speed setting applies to visual motion in the Dock and
Notch, and to Balatro Alt+Tab. Normal is the reference timing (1.0x duration), Calm uses 1.5x and Quick
uses 0.6x. Animation clocks and completion timers use the same duration; do
not scale actual click/hover intent, popup visibility deadlines, native state
confirmation windows, or timer sampling intervals. The Windows animation
accessibility setting still suppresses decorative motion. A change affects
new visual gestures; ongoing transitions retain their captured timing or settle
safely, rather than jumping to a different point in the animation.

## Window card feedback

The active theme owns its default effect: `casino` for stock Balatro and
`glide` for neutral themes. Settings writes `window_effect = "theme"` to
`[theme_profiles.<id>.taskbar]` for following that design or `"off"` for
native-only motion. Fixed `"casino"` and `"glide"` remain readable as legacy
advanced overrides; historical `[taskbar]` choices are only the baseline.
The Settings control shows a fixed legacy effect as custom instead of falsely
claiming it follows the theme. Casino adds feedback for native window controls
without taking over the action from Windows.

**Casino**: a click-through overlay adds feedback to actual native window
actions (`taskbar/card/title_motion.rs`). It never moves, hides, resizes or
takes focus from the real window. Restore and minimize dispatch natively,
without a window-sized projection or a custom resize animation. The overlay
never catches input.

- **Minimize (Snap Reveal reverse):** Windows minimizes the actual window once.
  After iconic state is confirmed, three small face-up suited cards reverse
  flip right to left, fold into a face-down stack, and tuck into the exact
  visible Dock cell (530 ms at Normal pace). It does not replay a window flight.
  The running indicator remains; a hidden or invalid anchor has no extra cue.
- **Open a new window from the dock:** The Arcade Ace three-card dealer fan
  acknowledges the exact visible app icon, including a new Notes or Todo
  window. Windows receives the launch normally; no destination is invented.
- **Bring a background window forward or reopen a minimized window (Snap Reveal):**
  Dispatch native activation immediately, restoring only minimized windows.
  Selecting the already foreground window adds no reveal.
  At the exact visible launcher, a small face-down stack opens
  into a fan, each Ace flips with squash, staggered reveal pop and restrained wobble, then the stack closes
  and tucks into the icon (750 ms at Normal pace). A local overlay is optional
  and never delays or changes the actual native window. Windows controls its
  own animation and focus. Non-Dock native restore does not replay a cue.
  Reduced motion, hidden or invalid anchor, or renderer failure leave native
  window behavior unchanged.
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

While an app is starting, the dock can deal
its three-card deck at the icon. This separate press feedback is based on
the `DockWindowMotion` effect in Deskmate .NET: the cards rise as a face-down
stack, then fan out like a dealer's
flourish, each turning once from face down to face up, the middle one
first, and land face up in a fan with a slight pop. A close or minimise
whose window can't be measured gathers the cards back instead of the light.
Original cream pixel-print fronts show ace ranks and wine or indigo suits, not app logos; matte gold and geometric deck backs avoid a bright full-screen flash. The deck works on all
four dock edges; at Normal speed, a deal takes 720 ms and a gather 440 ms. Different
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

### The casino's icons: Arcade Ace

`[taskbar] icon_style = "casino"` (the default; `"plain"` gives what is
described above) plays the Arcade Ace casino motions instead: a clicked app icon turns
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

The Start menu follows the effective style (`StartMenu::casino`, `start/hand.rs`,
`start/draw.rs`). Stock Balatro with Casino uses the Arcade Ace print theme:
navy card stock, restrained matte-gold selection, a local pressed cue, and
back-to-edge-to-face card reveal. Other Casino theme choices retain their
existing felt treatment; Plain stays Plain. Theme/style reloads preserve the
menu HWND, selected app identity, list/search state and input semantics.
Its top is a row of upright cards. Above it, one bar holds three sets, each with how many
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

### Arcade Ace on the Notch

When Casino icon style is selected alongside stock Balatro,
the compact Notch derives its original cream, indigo and wine print look,
with restrained matte-gold detail. Other themes retain their independently saved visual configuration. Plain, Light, other coloured and custom
themes retain their original Notch palette. The selected system accent, shell
opacity and music tint remain respected. The same hit targets and controls work
as before, including Quick Controls, notifications and Todo. The native Notch
geometry and its existing Settings speed and reduced-motion behavior are kept;
its chrome is only a small local cue. Full Notes and Todo windows, Start,
Settings and Dock flyouts keep their own themes.

## Balatro desktop

The optional desktop launcher puts dock pins first and fills the remaining
pages from Windows Applications. Work and Entertainment are name-based
filters. Search spans the catalog regardless of the current category. The
launcher owns keyboard input only while focused. The existing dock and
notch remain separate interactive surfaces.

Only the first catalog load deals cards from patterned backs. Paging and
category changes crossfade names and icons in place over 150 ms at Normal
speed. Selection keeps its slot when available, including on the last page.
Search, Refresh and restoring the folded launcher skip the deal. With motion
disabled the new entries appear immediately. Cards lift on selection,
compress on press and emit a short local burst on dispatch. Back faces cannot
launch apps. The opening notice resolves to a check when Windows accepts the
request or a failure message when it rejects it. Static highlights and status
text remain when animation is disabled. The minus button folds the deck to
a restore button, leaving desktop shortcuts accessible.
