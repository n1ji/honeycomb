//! System media controls: media keys, headphone buttons and the OS
//! "Now Playing" display (macOS Now Playing, MPRIS on Linux, SMTC on Windows).
//!
//! The controls live on the main thread. The audio thread reports changes
//! with `update`, which hops over to the main thread to apply them.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection};
use tauri::{AppHandle, Manager, Runtime};

use crate::player::{Cmd, PlayerHandle};

/// How far the seek buttons (where an OS has them) jump.
const SEEK_STEP: f64 = 10.0;

thread_local! {
    static CONTROLS: RefCell<Option<MediaControls>> = const { RefCell::new(None) };
}

/// What the OS should show. `None` from `update` means nothing is playing.
#[derive(Debug, Clone, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
    /// A file:// URL to the cover image, if the track has one.
    pub cover_url: Option<String>,
    pub playing: bool,
    pub position: f64,
}

/// Register with the OS. Call once from the main thread (Tauri's `setup`).
pub fn init(app: &AppHandle, player: PlayerHandle) {
    #[cfg(windows)]
    let hwnd = app
        .get_webview_window("main")
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as *mut std::ffi::c_void);
    #[cfg(not(windows))]
    let hwnd = {
        let _ = app;
        None
    };
    let config = PlatformConfig { display_name: "Honeycomb", dbus_name: "honeycomb", hwnd };
    let mut controls = match MediaControls::new(config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("media controls unavailable: {e:?}");
            return;
        }
    };
    let attached = controls.attach(move |event| {
        eprintln!("media key: {event:?}");
        let cmd = match event {
            MediaControlEvent::Play => Cmd::Play,
            MediaControlEvent::Pause | MediaControlEvent::Stop => Cmd::Pause,
            MediaControlEvent::Toggle => Cmd::Toggle,
            MediaControlEvent::Next => Cmd::Next,
            MediaControlEvent::Previous => Cmd::Prev,
            MediaControlEvent::SetPosition(MediaPosition(p)) => Cmd::Seek(p.as_secs_f64()),
            MediaControlEvent::Seek(dir) => Cmd::SeekBy(step(dir, SEEK_STEP)),
            MediaControlEvent::SeekBy(dir, d) => Cmd::SeekBy(step(dir, d.as_secs_f64())),
            _ => return,
        };
        player.send(cmd);
    });
    if let Err(e) = attached {
        eprintln!("media controls unavailable: {e:?}");
        return;
    }
    CONTROLS.with(|c| *c.borrow_mut() = Some(controls));
}

fn step(dir: SeekDirection, secs: f64) -> f64 {
    match dir {
        SeekDirection::Forward => secs,
        SeekDirection::Backward => -secs,
    }
}

/// Show `np` in the OS controls (or clear them). Safe to call from any thread.
pub fn update<R: Runtime>(app: &AppHandle<R>, np: Option<NowPlaying>) {
    match &np {
        Some(n) => eprintln!("media state: {} \"{}\"", if n.playing { "playing" } else { "paused" }, n.title),
        None => eprintln!("media state: stopped"),
    }
    #[cfg(windows)]
    let np = np.map(|n| NowPlaying { cover_url: n.cover_url.or_else(|| icon_url(app)), ..n });
    let _ = app.run_on_main_thread(move || {
        CONTROLS.with(|c| {
            let mut c = c.borrow_mut();
            let Some(controls) = c.as_mut() else { return };
            let result = match &np {
                Some(np) => {
                    let metadata = |cover_url| MediaMetadata {
                        title: Some(&np.title),
                        artist: Some(&np.artist),
                        album: Some(&np.album),
                        cover_url,
                        duration: Some(Duration::from_secs_f64(np.duration.max(0.0))),
                    };
                    let mut shown = controls.set_metadata(metadata(np.cover_url.as_deref()));
                    if let (Err(e), Some(url)) = (&shown, &np.cover_url) {
                        // A cover the OS can't load mustn't hide the song.
                        eprintln!("media controls can't show the cover {url}: {e:?}");
                        shown = controls.set_metadata(metadata(None));
                    }
                    // The media keys need the right state even if the song can't be shown.
                    let progress = Some(MediaPosition(Duration::from_secs_f64(np.position.max(0.0))));
                    let state = controls.set_playback(if np.playing {
                        MediaPlayback::Playing { progress }
                    } else {
                        MediaPlayback::Paused { progress }
                    });
                    shown.and(state)
                }
                None => controls.set_playback(MediaPlayback::Stopped),
            };
            if let Err(e) = result {
                eprintln!("media controls update failed: {e:?}");
            }
        });
    });
}

/// Write a track's cover to the cache folder and return a file:// URL for it.
pub fn cover_url<R: Runtime>(app: &AppHandle<R>, track_id: i64, audio_path: &str) -> Option<String> {
    if crate::mirror::is_remote(audio_path) {
        return crate::mirror::cover_file(track_id).map(|f| file_url(&f));
    }
    let dir: PathBuf = app.path().app_cache_dir().ok()?.join("now-playing");
    std::fs::create_dir_all(&dir).ok()?;
    // The file's mtime is in the name, so editing a cover gets a fresh image.
    let mtime = crate::meta::file_mtime(std::path::Path::new(audio_path));
    let file = dir.join(format!("{track_id}-{mtime}.img"));
    if !file.is_file() {
        let (data, _mime) = crate::meta::artwork(std::path::Path::new(audio_path))?;
        std::fs::write(&file, data).ok()?;
        prune_covers(&dir, COVERS_KEPT);
    }
    Some(file_url(&file))
}

/// Covers kept in the cache folder. The OS only ever shows the current one;
/// a few more save writing the same image again when skipping back and forth.
const COVERS_KEPT: usize = 20;

/// Delete all but the `keep` newest covers, so the folder doesn't grow by one
/// image for every song ever played.
fn prune_covers(dir: &std::path::Path, keep: usize) {
    let mut covers: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "img"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    covers.sort_by(|a, b| b.cmp(a));
    for (_, old) in covers.into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

/// Honeycomb's icon, for songs without a cover: on Windows souvlaki leaves the
/// last song's cover up when there's no new one.
#[cfg(windows)]
fn icon_url<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let dir = app.path().app_cache_dir().ok()?.join("now-playing");
    let file = dir.join("no-cover.png");
    if !file.is_file() {
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::write(&file, include_bytes!("../icons/128x128@2x.png")).ok()?;
    }
    Some(file_url(&file))
}

/// souvlaki hands everything after `file://` to Windows as a path, so it has to
/// be a plain one: backslashes, no extra slash in front, nothing escaped.
#[cfg(windows)]
fn file_url(path: &std::path::Path) -> String {
    format!("file://{}", path.to_string_lossy().replace('/', "\\"))
}

#[cfg(not(windows))]
fn file_url(path: &std::path::Path) -> String {
    let p = path.to_string_lossy();
    let mut url = String::from("file://");
    for b in p.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => url.push(b as char),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_newest_covers_are_kept() {
        let dir = std::env::temp_dir().join(format!("hc-covers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = std::time::SystemTime::now() - std::time::Duration::from_secs(100);
        for i in 0..5u64 {
            let f = dir.join(format!("{i}-0.img"));
            std::fs::write(&f, b"x").unwrap();
            let when = t0 + std::time::Duration::from_secs(i * 10);
            std::fs::File::options().write(true).open(&f).unwrap().set_modified(when).unwrap();
        }
        std::fs::write(dir.join("notes.txt"), b"not a cover").unwrap();
        super::prune_covers(&dir, 2);
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["3-0.img", "4-0.img", "notes.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn covers_are_plain_windows_paths() {
        assert_eq!(
            super::file_url(std::path::Path::new(r"C:\Users\a b\now-playing/7.img")),
            r"file://C:\Users\a b\now-playing\7.img"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn file_urls_are_escaped() {
        assert_eq!(
            super::file_url(std::path::Path::new("/Users/a b/Caches/now-playing/7.img")),
            "file:///Users/a%20b/Caches/now-playing/7.img"
        );
    }
}
