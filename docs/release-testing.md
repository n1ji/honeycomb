# Testing a release

Every release is installed and run on real machines before it's published.
Building it isn't enough.

## 1. Cut the release

First read README.md, SECURITY.md and the website's privacy page once more: do
they still match what the app does, and what it sends to whom?

Work happens on `dev`; `main` always matches the newest release, so anyone
building from source gets what was released. To release, bring `dev` into
`main` first:

```bash
git switch main
git merge --ff-only dev
scripts/release.sh 0.1.1
```

If the merge is refused, `main` has a commit `dev` doesn't, like an edit made on
GitHub. Merge `main` into `dev` first.

`release.sh` bumps the version everywhere, turns CHANGELOG.md's **Unreleased** section
into the version's notes, commits and tags. Nothing is pushed yet. After
publishing (step 4), carry the release commit back to `dev`:

```bash
git switch dev
git merge --ff-only main
```

## 2. Self-test each build

On every machine you have (Mac on Apple Silicon, Mac on Intel if possible,
a Linux PC, a Windows PC):

```bash
scripts/smoke-test.sh path/to/Honeycomb.dmg   # or .app, .AppImage, .exe
```

The app starts on a throwaway library and checks that the window's UI
loads, that a scan finds and reads every test file (MP3, FLAC at 96 kHz, M4A,
Ogg Vorbis, WAV), that each one decodes and plays through the real sound
output, and that a track played to its end counts as played. It exits non-zero
if anything failed. With no argument the script tests the newest local build.

## 3. By hand, 10 minutes

The self-test can't hear anything, so these need a person:

- [ ] Install the way a user would (open the .dmg / install the .deb or .exe) and start it from the dock or menu.
- [ ] The library from the previous version is still there, with play counts, ratings and playlists.
- [ ] Play an album that's meant to be gapless (a live album). No clicks or gaps between tracks.
- [ ] Seek, skip, pause for over 30 s and resume.
- [ ] Unplug headphones while playing: playback pauses, and doesn't jump to the speakers.
- [ ] Media keys and the system's Now Playing controls work, and show the cover.
- [ ] Whatever this release changed (read its CHANGELOG section) works.
- [ ] If scrobbling changed: with the Scrobbling plugin on (Settings → Plugins), a song shows as "now playing" on Last.fm, then as a scrobble. On a CI build, Settings shows "Sign in…" rather than "this build has no Last.fm API key".
- [ ] If sync changed: sync to a USB stick (never to a real music collection), then play it in another device.

## 4. Publish

```bash
git push origin main v0.1.1
```

CI builds every platform into a draft pre-release with the CHANGELOG section
as its notes. Download one artifact per platform from the draft, run the
self-test on it once more, then publish the draft.

- [ ] The draft has `latest.json` and a `.sig` next to each update file (`Honeycomb_universal.app.tar.gz`, the Windows setup .exe). Without them the "Update signing" step found no key, and the app can only offer a download link.
- [ ] 0.4.0 and 0.4.1 stop reading GitHub's comparison at 1 MB, and then they don't offer the update. So `curl -s https://api.github.com/repos/n1ji/honeycomb/compare/v0.4.0...vX.Y.Z | wc -c` has to stay under 1,000,000. Versions after 0.4.1 don't have this limit.
- [ ] After publishing: `cargo test every_release -- --ignored` in `src-tauri` finds the new version from every older one (add the previous release to its list).
- [ ] After publishing: in the previous version, the bulb lights up and **Install and restart** brings it to this version, with the library intact.
