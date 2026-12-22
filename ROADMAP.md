# Honeycomb roadmap: November 2026 to April 2027

**Goal:** a native, fast, library-focused music player for macOS and Linux (Windows too) that people coming from other desktop players can switch to without losing anything they rely on.

**What makes it better:**
1. A real native app on Mac and Linux, not Wine.
2. Fast with huge libraries: measurably faster startup, search and scrolling at 100k tracks.
3. Painless migration: play counts, ratings and playlists come with you (done).

**The plan is built around two must-have features:** Last.fm scrobbling, and syncing music to players and flash drives.

This is a plan, not a promise. Each month has a "done when" line. Whatever slips moves into the next month, and the roadmap gets reviewed at the end of every month.

---

## Where things stand (reviewed 2026-11-30)

October went faster than planned: most of Months 1–4 is already built. Every item in this file carries one of these marks:

| Mark | Meaning |
| --- | --- |
| 🚀 | **Live:** in a published release (newest: 0.3.0, 2026-11-30), so people who download Honeycomb have it |
| 🔧 | **On dev:** done and pushed to `dev`, waiting for the next release (listed under "Unreleased" in `CHANGELOG.md`) |
| 🟡 | Partly done, or done but not tested yet (the note says which, and whether it's live) |
| (none) | Not started |

To check yourself: `git log --oneline v0.3.0..origin/dev` lists what's on dev but not released, and `git log --oneline origin/dev..dev` lists local commits that aren't pushed yet.

**Next up (picked 2026-10-31; 1 and 2 shipped in 0.2.0, the rest is aimed at 0.3)**

These come first, ahead of the month order below:

1. 🚀 **Remember unreadable files (#6, #2).** *Live in 0.2.0.* What's left for #2: look at Settings → Library → Unreadable files on the Windows library to see why those 64 files fail.
2. 🚀 **Show the loved flag.** *Live in 0.2.0.* Hearts in the track list, the track menu and Now Playing. Next step: loves sync with Last.fm (Month 2).
3. 🚀 **Linux on release tags.** *Since 0.3.0:* release tags now build the Linux packages too. The distro test was the AppImage's self-test on Debian 13 (debsrv, under xvfb): the UI loaded in WebKitGTK, scanning worked and all 5 formats decoded. Still open: scrolling feel and real audio on a Linux desktop.
4. 🚀 **ReplayGain.** *Since 0.3.0; no pre-amp for untagged files yet.* Read track and album gain and peak tags, apply them in Kaseki's gain stage (switching exactly at the gapless marker), with a setting (Off / Track / Album), clipping prevention from the peak, and a line in the signal path view.
5. 🚀 **Watch library folders.** *Since 0.3.0.* Use the `notify` crate to start the quick rescan a moment after files change, so new music lands in the Inbox without "Rescan now". If a scan is already running, run another one when it finishes.
6. 🚀 **Album art grid view.** *Since 0.3.0, as part of Listening mode:* a second interface made for playing music (album cover grid, artists, playlists, songs, album pages, a big Now Playing view), next to the current one, now called Advanced mode. Still open: cached cover thumbnails, so the grid loads small images instead of full-size covers.
7. 🚀 **Listening mode.** *Since 0.3.0.* A second, simpler interface built around album art, Now Playing and lyrics. Today's interface becomes Advanced mode, a switch moves between them, and Sync works in both.
8. 🟡 **Endless queue.** *Started 2026-12-03.* A bundled plugin that adds songs from the library when the queue runs low, chosen by genre, year, hearts, ratings and play counts. Sound measuring (the Sound analysis plugin: BPM, grit, punch and density, with columns and smart rules) is on dev too, along with hardness controls, live nudges and "More like this" (step 3, 2026-12-09). Step 4 (energy curves) is now started with "Build up" and "Wind down"; next is the rest of the curves, then the phone apps getting it as plain settings.

## October 2026: done ahead of plan

Everything finished so far, including items that were planned for later months and moved here when they were done.

**Live in 0.1.1**

- 🚀 Library, column browser, tag editor, smart playlists, gapless playback, play counts.
- 🚀 Kaseki, Honeycomb's own audio engine.
- 🚀 Importer for iTunes-format library XML and M3U files, tested on a real 4.5k-track export.
- 🚀 Half-star ratings and a loved flag (stored, not shown yet).
- 🚀 Resizable panels and columns, themes, accent color, custom background and secondary colors.
- 🚀 Plugins (moved up from "Later"), with scrobbling as the first bundled one.
- 🚀 Scrobbling to Last.fm and ListenBrainz (was Month 2): browser login with the session in the system keychain, "now playing" updates, Last.fm's rules (tracks over 30 seconds, after half the track or 4 minutes), and an offline queue sent later, in order, with no duplicates.
- 🚀 Sync to players and flash drives (was Month 3): pick a destination and playlists, smart playlists or the whole library; copy only what changed, remove only files Honeycomb put there, check free space first; M3U8 playlists with relative paths; FAT32/exFAT-safe names with long paths shortened; a progress bar, and safe to cancel or unplug.
- 🚀 Rockbox play counts read back from `playback.log` (was a Month 4 stretch goal).
- 🚀 Lyrics: embedded, `.lrc` files and online lookup, synced lines highlighted (was Month 5).
- 🚀 Media keys and the system Now Playing display.

**Live in 0.2.0** (published 2026-11-03)

- 🚀 In-app updates: signed releases install from the update bulb.
- 🚀 Quality badge and signal path view; bit depth column and smart rule.
- 🚀 Converting while syncing (was Month 4): lossless → MP3, AAC, Ogg Vorbis or 16-bit FLAC, re-syncs only convert what changed. Built-in encoders instead of ffmpeg, so there's no license question. AAC is macOS-only for now (`afconvert`).
- 🚀 Moving or renaming files keeps their play counts, ratings and playlist spots.
- 🚀 Inbox as a waiting room for new files, and ignored files.
- 🚀 Multi-pick and right-click in the column browser.
- 🚀 Listening history (what played, when, and how it ended), off until the user turns it on. The groundwork for sound-based playlists.
- 🚀 Setup screen for new users (and once for existing ones), smoother motion, clickable artist and album names, Shuffle in the track menu.
- Multi-device plan over OpenSubsonic (`docs/ARCHITECTURE.md`): approved. The desktop as a client of servers is built (🚀 since 0.3.0, see November); the rest is still a document. The phone page (honeycomb.n1ji.dev/mobile) now describes it: the phone works on its own, with the desktop or with a music server.

## Month 1 (November): ship something people can install

- 🚀 **Decide:** public repo (since 2026-10-22) and keeping the name are decided. When to buy the Apple Developer account moved to Later.
- 🚀 Change the app identifier to `dev.n1ji.honeycomb` and move the existing library database across automatically.
- 🚀 Linux: AppImage, .deb and .rpm are live in 0.2.0, release tags build them on their own, and the self-test passed on Debian 13. Trying it on a Linux desktop moved to Later.
- 🚀 Built-in auto-updater (Tauri updater with a signing key), live in 0.2.0. The first real test is updating 0.2.0 to the next release.
- 🚀 A download page (honeycomb.n1ji.dev).
- 🚀 Performance baseline: 100k-track library, see `docs/perf-baseline.md` (startup 0.95 s, search ~65 ms, sort ~70 ms).
- 🚀 Fix: removing the playing track stops playback (#4), and audio dies when headphones are unplugged (#5). Fixed in code (live since 0.1.1); the listening test moved to Later.

**Done in November** (including items moved up from later months):

- 🚀 Linux packages (AppImage, .deb, .rpm) in a release for the first time.
- 🚀 Hearts for loved songs: a ♥ column, Love / Unlove in the track menu, and a heart in Now Playing (from "Next up").
- 🚀 Unreadable files are remembered with the reason and skipped until they change; Settings → Library lists them (#6, was Month 5).
- 🚀 Drag to reorder playlists and the queue; the playing song keeps playing. Dragging onto sidebar playlists works on Mac now too (was Month 6).
- 🚀 Sync artists and albums to a device, not just playlists; later syncs pick up their new albums too (not on the plan, added along the way).
- 🚀 Music servers: Navidrome and other OpenSubsonic servers as a library source, streaming through Kaseki (gapless), Keep album offline, plays, hearts, ratings and playlists going back to the server, a Stream from servers quality setting, client certificates (.p12) for servers behind Cloudflare Access and similar, hiding a library (any music folder or server) from view, a reminder when adding a server with scrobbling on to let only one of them scrobble, and server songs syncing to devices and folders without keeping them offline first, with sync folders kept up to date after each server sync (was Later, part of the multi-device plan).
- 🚀 Folders that can't be reached during a scan (an unplugged drive, a sleeping network share) keep their songs, with their stats and playlist spots, instead of being dropped (not on the plan; known issues now listed in `docs/known-issues.md`).
- 🚀 Plugins run in their own sandbox (plugin API 2): each one gets only what Honeycomb gives it, and bundled scrobbling works as before. Plugin authors: see `docs/plugins.md` for the small API 2 update. Checked on macOS, Windows and Linux.
- 🚀 Listening mode: a second interface for playing music (album cover grid, artists, playlists, songs, album pages, a big Now Playing view); the old one is now Advanced mode. Covers the album art grid (was Month 5).
- 🚀 Library folders are watched: new and changed files are picked up on their own, no "Rescan now" needed (was Month 5).
- 🚀 Library health: finds split albums, gaps in track numbers, likely duplicates and missing tags (was Later).
- 🚀 ReplayGain: track and album gain applied in Kaseki per track, Off / Track / Album setting (was Month 5).

**Done when:** a stranger can download an alpha for Mac or Linux, install it, and receive the next update automatically.

## Month 2 (December): Last.fm

Sign-in, scrobbling and the offline queue were done in October.

- Sync loves both ways with the loved flag. (Hearts are in the UI now, on dev.)
- Optional: import play counts from Last.fm for tracks that have none locally.
- Loves on ListenBrainz too, synced both ways like Last.fm loves.
- 🔧 Don't scrobble some music: leave out audiobooks, podcasts, or a genre or folder the user picks.
- 🔧 Rockbox scrobbling (moved up from Month 4): a UTC offset setting, so plays read from `playback.log` can be scrobbled.
- 🔧 Skip-aware smart rules, from the listening history: "skipped more than 3 times", "skipped in the first 30 seconds", "not heard in 6 months".
- 🔧 Listening stats: top artists, albums and songs by week, month or year, skip rate and listening time, all worked out on the computer from the listening history. Could become a year-end recap.
- 🟡 Media keys and the system Now Playing controls (`media.rs`). Live in 0.1.1 and works on macOS, and now on Windows too (fixed on `dev` 2026-12-14: Windows was given the cover in a path format it refused). Pressing the real keys on a Windows keyboard hasn't been tried yet, Linux is still untested, and media keys sometimes going to a browser tab isn't confirmed fixed.

**Done when:** a week of daily listening shows up correctly on Last.fm, including songs played offline.

**Note:** Last.fm needs an API key and secret in the app. Scrobbling is a plugin that ships with Honeycomb, and CI writes the key into it from the repo's encrypted secrets at build time, so it's never in the repo. Builds without it ask users for their own key.

## Month 3 (January): sync to flash drives and USB players

Sync itself was done in October. What's left:

- Folder layout options (today it's always Artist/Album/NN Title).
- The car-stereo test from "Done when".
- Recognize a drive when it's plugged in (by its `.honeycomb-sync.json` manifest) and offer to sync it.
- Preview before syncing: what will be added, replaced and removed, and the total size.
- Fill the rest of the drive: top up the free space with favourites, by rating, play count or never heard.
- Small covers for players: a resized `cover.jpg` in each album folder, since older players and Rockbox struggle with large embedded art.

**Done when:** syncing 5 playlists to a USB stick plays correctly in a car stereo, and re-syncing after a change copies only the difference.

## Month 4 (February): sync, part 2

Converting and reading Rockbox play counts were done in October; Rockbox scrobbling moved to Month 2.

- Android phones over MTP. This is hard on Mac, so check what's realistic early. If it isn't, fall back to "sync to a folder" plus a phone sync app.
- Opus as a sync format: the best quality per megabyte for small players and phones.
- AAC on Windows through the system's own encoder (Media Foundation), so AAC isn't macOS-only there.
- Phone without MTP: a documented "sync to a folder" flow and a tested list of phone sync apps.

**Done when:** a lossless library syncs to a small player as lossy files, and a phone works or the documented fallback does.

## Month 5 (March): the rest of what blocks switching

Lyrics were done in October.

- An album art grid view (done on dev: a List / Covers switch in Advanced mode, in addition to Listening mode).
- A basic equalizer (done on dev: 10 bands, a preamp and presets).
- 🟡 Fix: changing the queue in the last 2 seconds of a track (#3) is fixed in code (live in 0.1.1) and needs a listening test. Unreadable files being re-read on every rescan (#6) is fixed on dev. Still open: why 64 files fail to read (#2); Settings → Library → Unreadable files now shows the reasons.

**Done when:** Honeycomb works as someone's only player for two weeks without them going back.

## Month 6 (April): polish toward 1.0

Kept to what 1.0 needs. Nice-to-haves moved to "Later"; drag to reorder was done in November.

- Performance pass against the Month 1 baseline: load the library lazily so startup stays fast at 100k tracks, a faster search index, and cached artwork thumbnails.
- Customization: choose, order and resize track list columns, and pick the column browser's fields.
- A signed and notarized Mac build (needs the Apple account), and Linux packages on Flathub and/or the AUR.
- Windows builds kept working, even though it isn't the main target.
- A user guide covering migration, sync and Last.fm setup.
- Launch on Product Hunt with 1.0 (not before: the first launch gets the most attention). Prepare the gallery, the demo video, a maker's first comment, and early users who'll be around on launch day. Update the AlternativeTo listing and post to r/MacApps at the same time.

**Done when:** a 1.0 beta is announced to Mac and Linux music library users.

## Showing it to people (decided 2026-12-14)

Small steps first, the big launch at 1.0. Nothing here before finals are over.

1. **Release what's on `dev`.** 0.3.0 can't save tags on Windows, and its Now Playing breaks there for songs with a cover; both are fixed on `dev`. Go through `docs/release-testing.md` on the Mac and the Windows PC.
2. **Check before inviting anyone:**
   - A week of daily use with a big, messy, real library. Back it up first, and test tag edits and sync deletes on a copy.
   - The real media keys on a Windows keyboard, and Now Playing on the Mac after the Windows fix.
   - Honeycomb didn't reopen on Windows after being force-closed (a WebView2 process was stuck). Find out if a crash does the same, and show a message instead of nothing.
   - The download page explains the security warning on the unsigned Mac build.
3. **Invite 10 to 20 people** who'd really use it, for example from the Navidrome and self-hosting communities (check their rules on self-promotion). Call it an early alpha and ask what stopped them from switching.
4. **Fix what they run into,** importing, tags and sync first, since those touch people's own music.
5. **The big launch stays with 1.0** (Month 6).

**Done when:** a few people who aren't us use Honeycomb as their main player.

---

## Later (not in these 6 months)

Online tag and artwork lookup, automatic file renaming and organizing, theme files and custom CSS, saved layout profiles, podcasts, internet radio, CD ripping.

Open questions and checks, moved here from Month 1:

- When to buy the Apple Developer account (needed for signed Mac builds).
- Linux on a real desktop: scrolling feel (WebKitGTK is the main risk) and real audio.
- Listening tests: #3, #4, #5, and ReplayGain on a full album.

Moved here from April to keep 1.0 manageable:

- Crossfade as an option, off by default so gapless stays the default.
- A mini player: a small window that stays on top.
- A command palette (Cmd-K / Ctrl-K) to jump to any artist, album, playlist or setting.
- Soft shadows and a little depth behind panels (no glass effects).
- A cleanup script for contributors (`scripts/clean.sh`, dry run by default). Small enough to do any time.

Multi-device over OpenSubsonic, planned in detail in `docs/ARCHITECTURE.md` (phases 1–6): the workspace split into shared crates, an OpenSubsonic server in the desktop app for paired phones, the desktop as a client of Navidrome and other Subsonic servers (🚀 since 0.3.0: streaming through Kaseki, pinning albums offline, ratings and play counts going back to the server), then the iOS app (separate, private repository) and cable sync. Phase 1 (the crate split) is small and could start early.

Sound-based playlists: score tracks by measured sound (grit, punch, density, BPM) with Honeycomb's own analysis code, learn from the listening history, and only then mix in Last.fm similarity. First step: BPM detection, filling a BPM column and smart rule.

## Ground rules

- **Original work:** Honeycomb may share familiar ideas with other players, but never their code, assets, skins or branding.
- **Never test tag editing or sync deletes on a real music collection.** Use generated test libraries.
