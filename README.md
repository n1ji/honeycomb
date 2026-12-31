<p align="center">
  <img src="app-icon.svg" alt="" width="96">
</p>

<h1 align="center">Honeycomb</h1>

<p align="center">
  A free music player for people with a lot of music.<br>
  Quick with 100,000 songs, truly gapless, and it brings your ratings, play counts and playlists along.
</p>

<p align="center">
  <a href="https://github.com/n1ji/honeycomb/releases"><b>Download for Mac, Windows and Linux</b></a> ·
  <a href="https://honeycomb.n1ji.dev">Website</a> ·
  <a href="ROADMAP.md">Roadmap</a> ·
  <a href="CHANGELOG.md">What's new</a>
</p>

![Honeycomb's Advanced mode: a column browser above the song list, with the cover, synced lyrics and Next Up on the right](docs/images/window.jpg)

> **Early alpha.** It works, but expect rough edges and keep a backup of anything you care about. Something broken or missing? [Tell me](https://github.com/n1ji/honeycomb/issues), it really helps.

## Why Honeycomb

- **Made for big libraries.** Searching 100,000 songs takes about 65 ms per keystroke ([how that was measured](docs/perf-baseline.md)).
- **Switching doesn't cost you anything.** Import ratings, play counts, loved songs and playlists from an iTunes-format library XML or M3U files.
- **Careful with sound.** Its own audio engine, [Kaseki](#kaseki-the-audio-engine), plays gapless and uses the file's own sample rate when your device allows it.
- **Your files stay yours.** Honeycomb never moves or deletes your music, and only writes to a file when you save in the tag editor.

## Features

**Play**
- Gapless MP3, FLAC, AAC, ALAC, Ogg Vorbis, WAV and AIFF, with ReplayGain by track or album.
- Synced lyrics from the file, a `.lrc` next to it, your music server or [LRCLIB](https://lrclib.net) (the online lookup can be turned off).
- **Endless queue**: when your queue runs out, it adds songs from your library that fit. It's a plugin, so turn it on in Settings → Plugins.
- A 10-band equalizer with presets, and a quality badge that shows the whole path from the file to your speakers.
- **Listening mode** for enjoying music with big covers, and **Advanced mode** for looking after a library. Ctrl/⌘ + L switches without stopping the song.

**Organize**
- A Genre → Artist → Album browser, a grid of album covers, smart playlists, half-star ratings and hearts.
- Edit tags and covers for one song or many at once.
- Watched folders, an Inbox for new music, and Library health, which finds split albums, duplicates and missing tags.
- Listening stats with your top artists, albums and songs, and a Sound analysis plugin that measures tempo and how hard a song hits. Both are worked out on your computer.

**Connect**
- Play from Navidrome and other OpenSubsonic servers, keep albums offline, and continue your queue on another device.
- Scrobble to Last.fm and ListenBrainz, also for songs you played offline.
- Sync to music players and flash drives, converting on the way if you like. Rockbox play counts come back.
- [Plugins](docs/plugins.md), each in its own sandbox.

**Make it yours**
- Dark, Light, Midnight and New Year themes, your own colors, and panels, columns and buttons you can move or hide.

What's coming next is on the [roadmap](ROADMAP.md).

## Download

Get it from the [Releases page](https://github.com/n1ji/honeycomb/releases). After that, Honeycomb can update itself.

| System | File |
| --- | --- |
| macOS (Apple Silicon and Intel) | `Honeycomb_<version>_universal.dmg` |
| Windows | `Honeycomb_<version>_x64-setup.exe` |
| Linux (x86_64) | `.AppImage`, `.deb` (Debian, Ubuntu) or `.rpm` (Fedora, openSUSE) |

Honeycomb is only published here and on [honeycomb.n1ji.dev](https://honeycomb.n1ji.dev). If you find it anywhere else, it isn't from me, so don't install it. Each release lists SHA-256 checksums in `SHA256SUMS.txt`.

<details>
<summary><b>Your system warns you the first time? Here is what to do</b></summary>

The Mac and Windows builds aren't code-signed yet, so your system will warn you the first time:

- **macOS:** open Honeycomb once and dismiss the warning. Then go to **System Settings → Privacy & Security**, scroll down to the message about Honeycomb, click **Open Anyway** and confirm. You only need to do this once. (Right-click → Open no longer skips the warning on macOS 15 and later.) If you'd rather use Terminal, `xattr -cr /Applications/Honeycomb.app` does the same.
- **Windows:** if SmartScreen says it protected your PC, click **More info**, then **Run anyway**.
- **Linux:** the AppImage needs `chmod +x` and libfuse2 (`libfuse2t64` on newer Debian and Ubuntu). The .deb and .rpm bring in WebKitGTK themselves.

</details>

## Help shape it

Ideas, bug reports and pull requests are all welcome, small ones included.

- **Got an idea or found a bug?** [Open an issue](https://github.com/n1ji/honeycomb/issues/new).
- **Want to code?** Start with [CONTRIBUTING.md](CONTRIBUTING.md). Changes to Kaseki and the shared library code need a one-time [contributor agreement](CLA.md); the rest doesn't.
- **Use Linux?** Tell me how it runs on your distro.

## How it's made

I build Honeycomb with help from AI tools (Claude and Google's Antigravity), and they write a good part of the code. What it should be is up to me: I decide what goes in, how it should look and feel and where it's headed, and I check every commit. So it's not a "Claude, make me an app that blows up, make no mistakes" kind of project. It's the music player I want to use myself, and if something in it is broken, that's on me, so please [tell me](https://github.com/n1ji/honeycomb/issues).

Yeah, I know a lot of people don't like AI-made projects, but I'm using it carefully and with tests behind it, and I'm doing everything I can with my limited time to test each new build before I release it. The `dev` branch might contain SOME bugs, but `main` is really carefully inspected, and I only push to it when the new features are confirmed to have as few bugs as possible. I can't find everything on my own though, so if you run into a bug, please [report it](https://github.com/n1ji/honeycomb/issues/new), even a small one, so we can catch as many of them as we possibly can.

## Kaseki, the audio engine

Kaseki is written in Rust for Honeycomb ([how it works](https://honeycomb.n1ji.dev/kaseki/)):

- **Bit-perfect when it can be.** The output opens at the file's own sample rate whenever the device supports it, so the samples go out unchanged. A test checks this bit for bit.
- **Careful when it can't.** Otherwise it picks the best rate the device offers (a 192 kHz file plays at 96 kHz on a MacBook's headphone jack) and converts with a band-limited sinc resampler.
- **Truly gapless.** The next track decodes into the same buffer, with encoder delay and padding trimmed.
- **Decodes ahead.** Decoding runs on its own thread, about 5 seconds ahead. The real-time audio callback never touches files, so a slow drive can't cause dropouts.
- **Surround folds down** to stereo with proper channel weights.
- **A perceptual volume curve** with 10 ms ramps, so volume changes and pauses don't click.

## For the curious

<details>
<summary><b>Performance numbers</b></summary>

Measured on a generated 100,000-track library on an M1 Pro (Low Power Mode on), release build:

| | Time |
| --- | --- |
| Startup to the first list | 0.95 s |
| Sort by title | 68–76 ms |
| Search, per keystroke | 62–65 ms |

These are one machine's numbers, not a guarantee. Method, the full results and how to reproduce them: [docs/perf-baseline.md](docs/perf-baseline.md).

</details>

<details>
<summary><b>Keyboard shortcuts</b></summary>

| Key | Action |
| --- | --- |
| Space | Play / pause |
| Ctrl/⌘ + → / ← | Next / previous track |
| Ctrl/⌘ + F | Search |
| Ctrl/⌘ + , | Settings |
| Ctrl/⌘ + L | Switch between Listening and Advanced mode |
| Esc | Listening mode: close Now Playing, or go back |
| Enter | Play selected track |
| Delete | Remove from playlist / queue |
| Ctrl/⌘ + A | Select all |

</details>

<details>
<summary><b>Building from source</b></summary>

Prerequisites: [Node.js](https://nodejs.org) 20+, [Rust](https://rustup.rs), and the [Tauri prerequisites](https://tauri.app/start/prerequisites/) for your OS (Xcode Command Line Tools on macOS, the MSVC build tools on Windows).

```bash
npm install
npm run tauri dev      # run in development
npm run tauri build    # build an installer (.dmg / .msi / .exe) into src-tauri/target/release/bundle
```

Tests: `cd src-tauri && cargo test` (smart playlists, the importer and the Kaseki engine; some engine tests use ffmpeg).

</details>

<details>
<summary><b>Release builds</b></summary>

Pushing a tag made by `scripts/release.sh` (like `v0.2.0`) builds a universal macOS `.dmg`, the Windows installers and the Linux packages (AppImage, .deb, .rpm), and attaches them to a draft pre-release. The **Build** workflow can also be run by hand from the Actions tab, picking the platforms. Run on a tag, it adds them to that tag's release.

</details>

<details>
<summary><b>Project layout</b></summary>

```
src/                 TypeScript UI (no framework)
  ui/                sidebar, column browser, track list, player bar, lyrics, dialogs
  ui/listen*.ts      Listening mode: cover grid, album pages, Now Playing view (vgrid.ts virtualizes it)
  store.ts           app state and view filtering/sorting
  api.ts             typed wrappers around the Rust commands
src-tauri/src/
  lib.rs             Tauri commands and the album-art protocol
  player.rs          player thread: queue, shuffle/repeat, device handling
  kaseki.rs          Kaseki audio engine: decoder thread, ring buffer, resampling, output (symphonia + rubato + cpal)
  scanner.rs         background library scanning
  meta.rs            tag and artwork reading/writing (lofty)
  lyrics.rs          lyrics from tags, .lrc files, music servers and LRCLIB
  importer.rs        import from iTunes-format library XML and M3U
  media.rs           media keys and the system Now Playing controls
  version.rs         the update check
  smart.rs           smart playlist rules → SQL
  db.rs              SQLite library database
```

</details>

## License

Copyright (C) 2026 n1ji

Honeycomb is free software under the GNU General Public License, version 3 or
any later version. See [LICENSE](LICENSE).

Honeycomb is an independent project. It is not affiliated with or derived from any other music player.
