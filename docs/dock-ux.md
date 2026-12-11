# Dock & Start UX

This follows the notch rather than reskinning Windows itself. The Windows mark, app icons, pins, order, appbar geometry and keyboard routes stay recognizable. The dock draws the current app as a wider accent mark with a quiet selected surface; a two-part mark means the app has several windows. The Start surface remains selected while Start is open. Quick Settings retains its existing hit regions and separate panel.

- **Stable targets:** the dock’s optional zoom is gentler and limited to Start and app icons. Scrolling Start is scoped to the list, not the search/header or footer. Pressing one Start item and releasing on a different one cannot launch it, even if a background search updates the list.
- **Clear hierarchy:** Start has a compact title, a search field that is ready to type into, recent apps with their names, an All apps jump above the fold, and persistent Settings, File Explorer and Power. An unobtrusive scroll marker appears only when the list overflows. Explicit keyboard selection stays on the same search result as other results arrive, if the selected result is still present.
- **Motion:** Start fades at a fixed size so its visible and clickable geometry match. It and the dock’s hover zoom honor the Windows animation setting; no change to Quick Settings motion or its previous fixes.

References: [Fluent content transitions](https://learn.microsoft.com/en-us/windows/apps/design/motion/content-transition-animations), [Windows client animation preference](https://learn.microsoft.com/en-us/windows/win32/winauto/client-area-animation), [Fitts's pointing study](https://pubmed.ncbi.nlm.nih.gov/13174710/). These are design inputs, not a claim of time savings without a user test.

## Start app context actions

Right-click an app in Recent, All apps or search, or use the keyboard context-menu key on a selected app. The menu comes from the Windows AppsFolder item; commands vary by app and Windows version. The dock has its own pins, separate from the Windows Start pin list. Existing dock pins are recognized by app identity or a matching desktop program. If the Shell cannot supply commands, the fallback has Open and the dock pin action. File results and Settings results do not get app-only commands.
