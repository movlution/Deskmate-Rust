<div align="center">

<img src="package/content/Assets/logo.png" width="88" alt="Deskmate's logo">

# Deskmate

**A Dynamic Island and a glass dock for Windows 11 and 10. One small file, written in Rust.**

Based on [PixelPerch](https://github.com/Rover1218/PixelPerch) by Rover1218.

[![Latest release](https://img.shields.io/github/v/release/movlution/Deskmate-Rust)](https://github.com/movlution/Deskmate-Rust/releases/latest)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)
![Windows 11 and 10](https://img.shields.io/badge/Windows-11%20%7C%2010-0078D4)

### [⬇ Download Deskmate-Setup.exe](https://github.com/movlution/Deskmate-Rust/releases/latest/download/Deskmate-Setup.exe)

![The island opens with music, a reminder is typed, a file is dropped on the shelf, and the pointer goes along the dock](docs/pictures/film.webp)

</div>

Deskmate sits at the top of your screen as a small pill with the time. Point
at it and it opens: music, search, clipboard history, notes, reminders, quick
settings and more. If you like, it also replaces the taskbar with a glass dock.

- **Light.** The download is about 2 MB. It usually takes 25 to 45 MB of memory
  and next to no processor time.
- **Private.** No account and no tracking. What it keeps stays in one folder on
  your PC.
- **Out of the way.** It hides for games and fullscreen videos, and shrinks to
  a thin line over maximised windows.

![The closed island](docs/pictures/closed.png)

## Contents

[Install](#install) · [The island](#the-island) · [The dock](#the-dock) ·
[File preview](#file-preview) · [Updates](#updates) · [Uninstall](#uninstall) ·
[What goes online](#what-goes-online) · [Your data](#your-data) ·
[Questions](#questions) · [Build it yourself](#build-it-yourself) · [Licence](#licence)

## Install

You need Windows 11, or Windows 10 version 2004 or later. It is free.
Deskmate isn't in the Microsoft Store yet; install it with the setup file.

On Windows 10 the glass is a denser tint without blur, Settings and the
setup have a plain background, Live captions and Voice access aren't there,
and the dock's battery opens the Action Center. Windows 10 support is
new and hasn't been tried on many PCs yet: tell us what doesn't work.

### With the setup file

1. Download
   [Deskmate-Setup.exe](https://github.com/movlution/Deskmate-Rust/releases/latest/download/Deskmate-Setup.exe)
   and open it.
2. Windows may say "Windows protected your PC", because the file isn't signed
   with a paid certificate. Click **More info**, then **Run anyway**.
3. Choose a folder if you want another one, and click **Install**.
4. Windows asks for permission once. Say **Yes** if you want notifications in
   the island. With **No**, everything else still works, and you can allow it
   later in the Notifications tab.

That's all. Deskmate starts right away, and again each time you sign in. You
can switch that off in Settings.

<img src="docs/pictures/setup.png" width="520" alt="The setup window">

<details>
<summary><b>What is that one permission for?</b></summary>

Windows lets an app read notifications only if the app belongs to a *package*,
and takes a package only if it trusts the certificate that signed it.
Deskmate carries a tiny package with its own certificate. Adding the
certificate to this PC's "Trusted People" needs an administrator's Yes. The key
behind the certificate signed this one package and was then destroyed, so
nothing else can be signed with it. Uninstalling takes both away again.

</details>

On PCs with **Smart App Control** switched on, Windows may block the setup
altogether, as it does with most small unsigned apps.

## The island

Point at the pill to open it. Right-click Deskmate's icon near the clock for
Settings. Every tab can be switched on or off there, and moved up or down
under **Tabs** to change its place in the island.

| | |
|---|---|
| **Music**: whatever plays on your PC, with a seek bar, volume and, if you like, synced lyrics.<br>![Music](docs/pictures/music.png) | **Search** (Alt+Space): apps, settings and files. With nothing typed, the last 10 things you opened.<br>![Search](docs/pictures/search.png) |
| **AI**: ChatGPT, Claude, Gemini and others, one click away in your browser.<br>![AI](docs/pictures/ai.png) | **Calendar**: the month, and reminders. Write "call mum 6pm", and the island tells you then.<br>![Calendar](docs/pictures/calendar.png) |
| **Notes**: write something down. It is saved by itself.<br>![Notes](docs/pictures/notes.png) | **File shelf**: drop files on the island, go to another folder or app, and drag them out again.<br>![File shelf](docs/pictures/shelf.png) |
| **Widgets**: weather, your drives and a timer: 5 to 60 minutes, or click its title and type your own ("10", "1:30", "2h").<br>![Widgets](docs/pictures/widgets.png) | **Wallpapers**: sections such as Calm, Nature and Space, cut to your screen. "Daily" brings a new one every day.<br>![Wallpapers](docs/pictures/wallpapers.png) |
| **Tools**: screenshots, and files into other formats.<br>![Tools](docs/pictures/tools.png) | **Task Manager**: what your PC is doing, and an ✕ to end an app.<br>![Task Manager](docs/pictures/taskmgr.png) |
| **Screen time**: how long you used each app, today and in the last 7 days.<br>![Screen time](docs/pictures/screentime.png) | **Clipboard**: what you copied, to paste, pin, search or drag out.<br>![Clipboard](docs/pictures/clipboard.png) |
| **Notifications**: the same ones as in Windows' notification centre.<br>![Notifications](docs/pictures/notifications.png) | **Quick Controls**: volume, brightness, Wi-Fi, Bluetooth, night light and more.<br>![Quick Controls](docs/pictures/controls.png) |

**Popups**: volume, brightness, microphone, Caps Lock, Bluetooth devices,
reminders and new notifications show in the island for a moment.

**Colours**: in **Settings, Appearance** there are several sets. "Wallpaper"
takes its colour from your desktop picture and changes with it.

*The pictures are drawn by the app itself with made-up content.*

### Notes and Todo in Start

Search for **Deskmate Notes** or **Deskmate Todo** in Start. Each opens its own
window, even if you hide its island tab. Opening it again brings the same
window forward. Your notes and tasks stay in sync with the island.

- **Ctrl+F** searches. In Notes, search titles and text, use **↑** and **↓**
  to choose a result, then **Enter** to open it. **Esc** clears the search.
- **Ctrl+N** creates a blank note or focuses the new task field.
- In Todo, choose **Today**, **Tomorrow** or **No date** before adding or
  saving a task. A quick day defaults to 23:59 local time. Click the same
  choice again to go back to automatic date detection.
- **Undo** restores the last deleted task or group of cleared tasks until
  another change is saved or the window closes.

### Keys

| Key | What it does |
|---|---|
| Alt+Space | Search. Enter opens, Ctrl+Enter shows the file's folder, Esc closes |
| Ctrl+Print Screen | Screenshot: drag over an area or click a window; Enter takes the whole screen, Esc nothing |
| Space on a file in Explorer | Preview |
| Windows key | Opens the dock's Start menu while the dock is on; pressed again, closes it |
| Win+1 to Win+9 | The dock's apps, while the dock is on |

Search and screenshots can have other keys, or none, in Settings. Alt+Space
normally opens a window's menu; that comes back when you pick another key.

### Reminders

Type what and when into the box in the Calendar tab, and press Enter. While you
type, the line above says what was understood.

| You write | You are told |
|---|---|
| call mum 6pm | today at 18:00, or on the day you picked in the calendar |
| dentist tomorrow 9:30 | tomorrow at 9:30 |
| report friday 10am | next Friday at 10:00 |
| tea in 5 min | five minutes from now |

Days with a reminder have a dot. If the island is hidden at that time, for
example behind a game, you hear the sound and see the reminder afterwards. If
the PC was off, you see it at the next start.

### Your calendars

The Calendar tab and the dock's calendar flyout can show the events of Google
Calendar, Outlook or Todoist too, each calendar with a colour of its own. In
**Settings, Calendar**, pick where your calendar is, follow the three steps to
copy its secret link, and press **Paste link**: Deskmate checks it at once and
says how many events it found. There is no sign-in, and Deskmate only reads the
calendar, every half hour. You can also switch on built-in **Indonesian calendar
events** (national holidays, joint leave and commemorative days, updated from
public holiday APIs when online) and **International calendar
events** (UN international days and major global observances, updated from a
public UN ICS feed when online). Ten minutes
before a timed event, the island says so; that can be switched off on the same
page.

### The file shelf

Hold the files over the pill until it opens, and drop them on "Keep on the
shelf". They stay where they are; the shelf only remembers them. The switch at
the top says what dragging out does:

- **Copy**: like copy and paste. The original stays, and the file stays on the
  shelf for the next place.
- **Move**: like cut and paste. The file goes to the new folder and leaves the
  shelf.

### Convert files

Open the Tools tab and choose files, or drag files onto the island and drop them
on "Convert". The new file goes next
to the original, which is never changed or overwritten.

| From | Into |
| --- | --- |
| Pictures | PNG, JPG, TIFF, BMP, or one PDF of several |
| Sound | MP3, M4A, WAV, FLAC |
| Video | MP4, a smaller MP4, or just the sound |
| PDF | Word, text, a picture of each page |
| Word, RTF, ODT, text | PDF, Word, text, RTF, pictures |
| Excel, ODS, CSV | PDF, Excel, CSV (a file for each sheet) |
| PowerPoint, ODP | PDF, PowerPoint, pictures |

Documents need Microsoft Office or LibreOffice (free) on the PC. Pictures,
sound, video and PDF pages need nothing. Everything happens on your PC. Files
with a password, and videos Windows can't play, can't be converted.

### Quick Controls

A click on a tile switches it. The **›** opens a page inside the island: Wi-Fi
networks, Bluetooth devices, accessibility, projecting and casting. Scroll over
the tiles for the second page. What your PC doesn't have, such as Wi-Fi on a
desktop with a cable, is grey and comes last.

## The dock

![The dock](docs/pictures/dock.png)

Off at first. Switch it on in **Settings, Taskbar**, and it takes the place of
Windows' taskbar:

- a Start menu of its own: one box searches apps, settings and files, your
  recent apps come first, then every app from A to Z, and lock, sleep, restart
  and shut down are a click away
- your pinned apps, running apps, and live previews of their windows
- tray icons, battery, microphone, and a clock if you want one
- unread notifications counted on the apps
- at the bottom, top, left or right, on one screen or all
- hanging from the edge like the island, floating, or along the whole edge
  like Windows' own taskbar
- hidden while a window is maximised, always, or never
- optional window effects: Casino deals an ace on open, sends it to the visible
  dock on minimize, traces gold corners on maximize or restore, and discards
  it in place on close; Glide uses a line of light
- casino icons if you like: they lift and fan out like cards under the
  pointer, turn over when clicked, run on poker chips, count unread
  notifications in gold coins and are dealt in when pinned; the Start menu
  then lies on green felt and shows your recent apps, your pins or every
  app as a row of cards that turn over and slide, with gold marks and a
  coin for power; or plain ones

Drag apps to reorder them, pinned or not, in any mix: dragging never pins
or unpins. Drop a file on an app to open it there. The Windows
key opens the dock's Start menu too unless another app already claims it;
switch off **Own Start menu** in **Settings, Taskbar** for Windows' own. To get Windows' own taskbar back,
right-click Deskmate's tray icon. If Deskmate
ever stops unexpectedly, Windows' taskbar comes back by itself.

## File preview

Select a file in Explorer or on the desktop and press **Space**. The arrow keys
go on to the next file; Space or Esc closes it.

## Updates

**With the setup file:** Deskmate looks for a new version here on GitHub
every ten minutes. When there is one, an **Update** button shows in the island.
One click puts it in place, and your settings stay. Nothing is installed without that click, and only
updates signed with this project's own key are accepted.

To look right now: **Settings, Data & about**. To switch it off: **Settings,
General**.

## Uninstall

**Windows Settings, Apps, Installed apps, Deskmate, Uninstall**, or
**Uninstall** in Deskmate's own Settings, under Data & about. Nothing goes
before you confirm, and Windows' own taskbar comes back. You can keep
your settings and history, or delete them too. The copy from the Store always
takes them with it, screenshots too, so copy the ones you want to keep first.

## What goes online

Only this. There is no account and no tracking, and nothing about you or your
files is sent.

| Service | When | What it gets |
|---|---|---|
| GitHub | only with the setup file's copy: every ten minutes, with "Look for updates" on | a request for the newest version |
| Open-Meteo | in the Widgets tab, once you typed a place | that place |
| Wallhaven, Picsum, Bing | in the Wallpapers tab, and once a day with "Daily" on | the section you look at |
| LRCLIB | while music plays, with "Synced lyrics" on (off at first) | the song's title and artist |
| NetEase Cloud Music | when LRCLIB has no lyrics for a song, with "Synced lyrics" and "Backup lyrics source" on | the song's title and artist |
| Your calendar's service (Google Calendar, Outlook, Todoist) | every half hour, once you pasted its link in Settings, Calendar | a request for that calendar, by its link |
| Gliana Labs, Nager.Date & Google Calendar (public Indonesian holidays) | every half hour, once "Indonesian calendar events" is on in Settings, Calendar (off at first) | requests to public holiday APIs/feeds (no API key) for Indonesia |
| UN International Days (public GitHub ICS) | every half hour, once "International calendar events" is on in Settings, Calendar (off at first) | a request for the public UN International Days ICS feed |
| Google | only when you pick "Search the web for …" | the words you typed |

As with any website, these services see your internet address. The whole
[privacy page](PRIVACY.md) is short, too.

## Your data

Everything is in the `data` folder next to `deskmate.exe`. Unless you chose
another folder, that is `%LOCALAPPDATA%\Programs\Deskmate\data`. The copy from
the Store has a folder of its own, which **Settings, Data & about** opens.

| What | Where |
|---|---|
| Settings | `config.toml` |
| Clipboard history (at most 200 items; pictures at most 200 MB) | `clipboard\` |
| Screenshots, until you delete them | `screenshots\` |
| Wallpapers you picked, and a copy of your own one | `wallpapers\` |
| The last things opened from Search | `search.json` |
| The apps last opened from the dock's Start menu | `start.json` |
| Notes | `notes.json` |
| Reminders, until a week after their time | `reminders.json` |
| The links of the calendars you follow, always encrypted (their events are not kept) | `calendars.json` |
| Where the files on the shelf are, not the files themselves | `shelf.json` |
| How long each app was in front and in the background, for at most 14 days | `screentime.json` |

Copies from password managers are left out at first. If you keep them (in
Settings), they are encrypted, so only your Windows account can read them. The
copy from the Store encrypts everything in this table except settings and
pictures.

**Screen time** never leaves your PC. It counts only names of apps and minutes,
not what you do in them. "Background" is how long an app ran behind another one,
also in the tray, while you were at the PC; it counts for apps you have opened in
the last days, and isn't part of the total. To stop it, switch the tab off in **Settings, Tabs**; the
bin in the tab deletes what was counted.

## Questions

**I see every notification twice.** Windows still shows its own banner. Turn
off "Show notification banners" in Windows Settings, System, Notifications.

**A song doesn't show up.** The app that plays it must appear in Windows' own
media controls. Browsers, Spotify and most players do.

**Something is wrong.**
[Open an issue](https://github.com/movlution/Deskmate-Rust/issues) and say what
you did, what happened, and your Windows version.

## Build it yourself

You need [Rust](https://rustup.rs) with the Visual Studio C++ build tools.

```powershell
git clone https://github.com/movlution/Deskmate-Rust
cd Deskmate
cargo test
cargo build --release
```

`target\release\deskmate.exe` is the app. Renamed to `Deskmate-Setup.exe`
it is the setup. How the code is put together and how releases are made is in
[CLAUDE.md](CLAUDE.md), for people as well as for coding agents.

## Licence

[MIT](LICENSE). The logos in `res/brands` belong to their owners and are only
used to point to their services; see
[res/brands/LICENSE.txt](res/brands/LICENSE.txt). Deskmate has nothing to do
with Microsoft, Apple or any of the services it links to.
