# Privacy

Last changed: 11 December 2026. This is for Deskmate from the Microsoft Store
and from GitHub.

**In short:** Deskmate has no account, no advertising and no tracking. Its
maker, movlution, receives nothing about you. What the app keeps stays on your
PC.

## What the app uses on your PC

| What | What for | Kept |
|---|---|---|
| What you copy | the clipboard history | at most 200 items unless you choose another number, until you delete them |
| Your notifications, if Windows gives it access | to show them in the island | not saved |
| Which app is in front and which run behind it | screen time: names of apps and minutes | at most 14 days |
| Wi-Fi networks nearby, when you open their list | to show and join them. Windows counts this as your location and asks you first | not saved |
| What plays on your PC | the music tab | not saved |
| Notes and reminders you write | to show them and remind you | until you delete them; reminders until a week after their time |
| The link of each calendar you follow | to show its events | until you remove it, always encrypted for your Windows account; the events are not saved |
| Files you put on the shelf | to drag them out again | only where they are, not the files |
| Screenshots you take, wallpapers you pick | to show and use them | until you delete them |
| The last things you opened from Search | to offer them again | the last 10 |
| The apps you opened from the dock's Start menu | to offer them again | the last 10 |

All of it is in the app's own data folder on your PC, and so are your settings,
with the place you typed for the weather.

Copies from password managers are left out unless you switch them on; then
they are encrypted for your Windows account. In the copy from the Microsoft
Store, all text that is kept (clipboard, notes, reminders, screen time, the
shelf, Search and the Start menu) is encrypted for your Windows account. Pictures and settings
are ordinary files in both.

## What goes online

| Service | When | What it gets |
|---|---|---|
| [Open-Meteo](https://open-meteo.com) | in the Widgets tab, once you typed a place | that place |
| [Wallhaven](https://wallhaven.cc), [Picsum](https://picsum.photos), [Bing](https://www.bing.com) | in the Wallpapers tab, and once a day with "Daily" on | the section you look at |
| [LRCLIB](https://lrclib.net) | while music plays, with "Synced lyrics" on (off at first) | the song's title and artist |
| [NetEase Cloud Music](https://music.163.com) | when LRCLIB has no lyrics for a song, with "Synced lyrics" and "Backup lyrics source" on | the song's title and artist |
| Your calendar's service (Google Calendar, Outlook, Todoist) | every half hour, once you pasted a calendar's link in Settings | a request for that calendar, by its link |
| [Gliana Labs](https://api.glianalabs.com), [Nager.Date](https://date.nager.at), and Google Calendar (public Indonesian holidays) | every half hour, once "Indonesian calendar events" is on in Settings, Calendar (off at first) | requests to public holiday APIs/feeds (no API key) for Indonesia |
| [UN International Days](https://github.com/civilianEU/un-international-days) | every half hour, once "International calendar events" is on in Settings, Calendar (off at first) | a request for the public UN International Days ICS feed |
| Google | only when you pick "Search the web for …", in your browser | the words you typed |
| GitHub | only the copy from GitHub: every ten minutes, with "Look for updates" on | a request for the newest version |

As with any website, these services see your internet address, and their own
privacy rules apply. Nothing is sold or given to anyone else.

Microsoft runs the Store and has
[its own privacy statement](https://privacy.microsoft.com/privacystatement). It
shows the maker of an app totals, such as how often it was installed or crashed,
but not who you are.

## What you can do

- Switch off any tab in **Settings, Tabs**. Screen time and notifications stop
  with theirs; the clipboard history has its own switch in Settings.
- Take back the access to notifications in Windows' Settings, under Privacy &
  security, Notifications.
- Delete single entries or everything in each tab, the Start menu's recent apps
  with **Clear**, or delete the data folder.
- Uninstalling the copy from the Store deletes its data, screenshots too: copy
  the ones you want to keep first. The one from GitHub asks whether to.

## Questions

[Open an issue](https://github.com/movlution/Deskmate-Rust/issues). Don't put
anything private in it: everyone can read it.
