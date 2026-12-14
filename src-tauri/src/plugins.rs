//! Plugins: folders under `<data dir>/plugins/<id>/` holding a `plugin.json`
//! manifest and an ES module. Plugins that ship with Honeycomb sit in the
//! app's resources (`plugins/` in the repo); one of the same id in the user's
//! folder takes its place.
//!
//! Each plugin runs in its own sandboxed frame (see `src/plugins.ts`), which
//! can't call commands: Tauri only takes them from the app's own page. The
//! page passes a plugin's requests on with the plugin's id attached, and the
//! limits (hosts, ports, its own secrets) are checked here. The page reads a
//! plugin's script files with `files` and hands them to its frame, which
//! fetches nothing itself.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};


pub const MANIFEST: &str = "plugin.json";
/// Bumped when the UI's plugin API changes in a way that breaks plugins.
pub const API_VERSION: u32 = 2;
/// Largest HTTP response body handed to a plugin.
const MAX_BODY: u64 = 32 * 1024 * 1024;
/// Most script bytes one plugin may have.
const MAX_SCRIPTS: u64 = 8 * 1024 * 1024;
/// Largest browser request the OAuth redirect listener reads.
const MAX_REDIRECT_REQUEST: u64 = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// The module the UI imports, relative to the plugin's folder.
    #[serde(default = "default_main")]
    pub main: String,
    #[serde(default = "default_api")]
    pub api_version: u32,
    /// Hosts `http` may reach: exact names for HTTPS (e.g. "api.spotify.com"),
    /// or `host:port` for loopback (`localhost`, `127.0.0.1`, `[::1]`, HTTP or HTTPS).
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Ports on 127.0.0.1 the plugin may listen on for an OAuth redirect.
    #[serde(default)]
    pub loopback_ports: Vec<u16>,
}

fn default_main() -> String {
    "main.js".into()
}

fn default_api() -> u32 {
    API_VERSION
}

/// A folder in the plugins directory, with its manifest or why it couldn't be read.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listed {
    pub folder: String,
    pub manifest: Option<Manifest>,
    pub error: Option<String>,
    /// Ships with Honeycomb.
    pub bundled: bool,
}

/// Where plugins are looked for: the user's folder first, then the ones that
/// ship with the app.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub user: PathBuf,
    pub bundled: Option<PathBuf>,
}

impl Dirs {
    /// The folder holding plugin `id`'s folder.
    pub fn dir_of(&self, id: &str) -> &Path {
        match &self.bundled {
            Some(b) if !self.user.join(id).is_dir() && b.join(id).is_dir() => b,
            _ => &self.user,
        }
    }

    pub fn manifest(&self, id: &str) -> Result<Manifest> {
        read_manifest(self.dir_of(id), id)
    }

    pub fn list(&self) -> Vec<Listed> {
        let mut out = list(&self.user);
        if let Some(b) = &self.bundled {
            for mut p in list(b) {
                if !out.iter().any(|u| u.folder == p.folder) {
                    p.bundled = true;
                    out.push(p);
                }
            }
        }
        out.sort_by(|a, b| a.folder.cmp(&b.folder));
        out
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub fn read_manifest(dir: &Path, id: &str) -> Result<Manifest> {
    if !valid_id(id) {
        bail!("plugin ids are lowercase letters, digits, - and _");
    }
    let raw = std::fs::read(dir.join(id).join(MANIFEST)).with_context(|| format!("no {MANIFEST}"))?;
    let m: Manifest = serde_json::from_slice(&raw).with_context(|| format!("{MANIFEST} is not valid"))?;
    if m.id != id {
        bail!("{MANIFEST} says its id is \"{}\", but the folder is named \"{id}\"", m.id);
    }
    if m.api_version > API_VERSION {
        bail!("needs a newer Honeycomb (plugin API {}, this build has {API_VERSION})", m.api_version);
    }
    if m.api_version < API_VERSION {
        bail!("was written for plugin API {}; this Honeycomb has {API_VERSION}, so the plugin needs updating", m.api_version);
    }
    Ok(m)
}

pub fn list(dir: &Path) -> Vec<Listed> {
    let mut out: Vec<Listed> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .map(|folder| match read_manifest(dir, &folder) {
            Ok(m) => Listed { folder, manifest: Some(m), error: None, bundled: false },
            Err(e) => Listed { folder, manifest: None, error: Some(format!("{e:#}")), bundled: false },
        })
        .collect();
    out.sort_by(|a, b| a.folder.cmp(&b.folder));
    out
}

// ---------- a plugin's files ----------

/// A plugin's script files (`.js`, `.mjs`) by path inside its folder, with
/// `/` between folders. Links that lead outside the folder are skipped.
pub fn files(dirs: &Dirs, id: &str) -> Result<HashMap<String, String>> {
    if !valid_id(id) {
        bail!("{id:?} isn't a plugin id");
    }
    let root = dirs.dir_of(id).join(id).canonicalize()?;
    let (mut out, mut total) = (HashMap::new(), 0u64);
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![root.clone()];
    while let Some(dir) = todo.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        for entry in std::fs::read_dir(&dir)?.flatten() {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(path) = entry.path().canonicalize() else { continue };
            if !path.starts_with(&root) {
                continue;
            }
            if path.is_dir() {
                todo.push(path);
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
            if !matches!(ext.as_deref(), Some("js" | "mjs")) {
                continue;
            }
            let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            total += text.len() as u64;
            if total > MAX_SCRIPTS {
                bail!("{id} has more than {} MB of scripts", MAX_SCRIPTS >> 20);
            }
            let rel: Vec<_> = path.strip_prefix(&root)?.components().map(|c| c.as_os_str().to_string_lossy()).collect();
            out.insert(rel.join("/"), text);
        }
    }
    Ok(out)
}

/// Ids in the `plugins.enabled` setting (a JSON list).
pub fn enabled_ids(conn: &Connection) -> Vec<String> {
    conn.query_row("SELECT value FROM settings WHERE key = 'plugins.enabled'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default()
}

// ---------- HTTP for plugins ----------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpRequest {
    pub url: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
}

fn split_authority(authority: &str) -> Option<(&str, Option<&str>)> {
    if authority.contains('@') {
        return None;
    }
    if authority.starts_with('[') {
        let end = authority.find(']')?;
        if end <= 1 {
            return None;
        }
        let host = &authority[..=end];
        let port = match &authority[end + 1..] {
            "" => None,
            rest => Some(rest.strip_prefix(':')?),
        };
        return Some((host, port));
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    (!host.is_empty()).then_some((host, port))
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = s.parse().ok()?;
    (port != 0).then_some(port)
}

/// The host of an https:// URL, without a port.
fn https_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, _) = split_authority(authority)?;
    Some(host.to_ascii_lowercase())
}

/// The manifest `hosts` entry a URL needs: `"host:port"` for loopback
/// (`localhost`, `127.0.0.1` or `[::1]`, over http:// or https://), or the
/// lowercase host name for any other https:// URL.
fn allowed_host(url: &str) -> Option<String> {
    let (rest, default_port) = if let Some(rest) = url.strip_prefix("https://") {
        (rest, 443u16)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (rest, 80u16)
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = split_authority(authority)?;
    let host = host.to_ascii_lowercase();
    if is_loopback(&host) {
        let port = match port {
            Some(p) => parse_port(p)?,
            None => default_port,
        };
        Some(format!("{host}:{port}"))
    } else {
        https_host(url)
    }
}

pub fn check_host(m: &Manifest, url: &str) -> Result<()> {
    let host = allowed_host(url).ok_or_else(|| {
        anyhow!("plugins can only make https:// requests (or http:// to localhost, 127.0.0.1 or [::1] with a port, e.g. \"localhost:8080\")")
    })?;
    if m.hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
        return Ok(());
    }
    if host.rsplit_once(':').is_some_and(|(h, _)| is_loopback(h)) {
        bail!(
            "{host} isn't in the hosts {MANIFEST} lists for {} (loopback hosts need their port in hosts, e.g. \"localhost:8080\")",
            m.id
        );
    }
    bail!("{host} isn't in the hosts {MANIFEST} lists for {}", m.id)
}

pub fn http(m: &Manifest, req: &HttpRequest) -> Result<HttpResponse> {
    check_host(m, &req.url)?;
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .redirects(0)
        .user_agent(concat!("Honeycomb/", env!("CARGO_PKG_VERSION"), " (desktop music player)"))
        .build();
    let method = req.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    let mut r = agent.request(&method, &req.url);
    for (k, v) in &req.headers {
        r = r.set(k, v);
    }
    let resp = match match &req.body {
        Some(b) => r.send_string(b),
        None => r.call(),
    } {
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => resp,
        Err(e) => return Err(anyhow!("{}: {e}", req.url)),
    };
    let headers = resp
        .headers_names()
        .into_iter()
        .filter_map(|k| resp.header(&k).map(|v| (k.to_ascii_lowercase(), v.to_string())))
        .collect();
    let status = resp.status();
    let mut body = String::new();
    resp.into_reader().take(MAX_BODY).read_to_string(&mut body).context("reading the response")?;
    Ok(HttpResponse { status, headers, body })
}

// ---------- OAuth redirect on a loopback port ----------

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Honeycomb</title>\
<body style=\"font:16px system-ui;margin:4em;text-align:center\">\
<p>Signed in. You can close this tab and go back to Honeycomb.</p>";

/// The running wait on each port, so a new sign-in can take the port over.
static WAITING: Mutex<Vec<(u16, Arc<AtomicBool>)>> = Mutex::new(Vec::new());

/// Wait for one browser request to `http://127.0.0.1:<port><path>` and return
/// its query string (without the "?"). Other paths get a 404 and are ignored.
pub fn wait_for_redirect(m: &Manifest, port: u16, path: &str, timeout: Duration) -> Result<String> {
    if !m.loopback_ports.contains(&port) {
        bail!("port {port} isn't in the loopbackPorts {MANIFEST} lists for {}", m.id);
    }
    // Stop an earlier sign-in still waiting on this port, then take it over.
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut waiting = WAITING.lock().unwrap_or_else(|p| p.into_inner());
        for (_, old) in waiting.iter().filter(|(p, _)| *p == port) {
            old.store(true, Ordering::SeqCst);
        }
        waiting.retain(|(p, _)| *p != port);
        waiting.push((port, cancel.clone()));
    }
    let bind_until = Instant::now() + Duration::from_secs(2);
    let listener = loop {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => break l,
            Err(_) if Instant::now() < bind_until => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e).with_context(|| format!("port {port} is in use")),
        }
    };
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    loop {
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if cancel.load(Ordering::SeqCst) {
                    bail!("replaced by a newer sign-in");
                }
                if Instant::now() >= deadline {
                    bail!("timed out waiting for the browser");
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut line = String::new();
        let mut reader = BufReader::new((&stream).take(MAX_REDIRECT_REQUEST));
        if reader.read_line(&mut line).is_err() {
            continue;
        }
        // Drain the headers so the browser sees a clean response.
        let mut h = String::new();
        while reader.read_line(&mut h).is_ok_and(|n| n > 2) {
            h.clear();
        }
        let target = line.split_whitespace().nth(1).unwrap_or("");
        let (p, query) = target.split_once('?').unwrap_or((target, ""));
        let mut stream = &stream;
        if line.starts_with("GET ") && p == path {
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{DONE_PAGE}",
                DONE_PAGE.len()
            );
            return Ok(query.to_string());
        }
        let _ = write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
}

// ---------- secrets ----------

/// Plugin secrets are named `secret.plugin.<id>.<key>` in the system keychain (see `secrets`).
fn secret_key(id: &str, key: &str) -> String {
    format!("secret.plugin.{id}.{key}")
}

pub fn secret_get(conn: &Connection, id: &str, key: &str) -> Option<String> {
    crate::secrets::get(conn, &secret_key(id, key))
}

pub fn secret_set(conn: &Connection, id: &str, key: &str, value: Option<&str>) -> Result<(), String> {
    match value {
        Some(v) => crate::secrets::set(conn, &secret_key(id, key), v),
        None => crate::secrets::delete(conn, &secret_key(id, key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_hosts() {
        assert_eq!(https_host("https://api.spotify.com/v1/me").as_deref(), Some("api.spotify.com"));
        assert_eq!(https_host("https://API.spotify.com:443?x").as_deref(), Some("api.spotify.com"));
        assert_eq!(https_host("http://api.spotify.com/"), None);
        assert_eq!(https_host("https://evil.com@api.spotify.com/"), None);
        assert_eq!(allowed_host("http://127.0.0.1:8080/status").as_deref(), Some("127.0.0.1:8080"));
        assert_eq!(allowed_host("http://localhost:8080/api").as_deref(), Some("localhost:8080"));
        assert_eq!(allowed_host("http://evil.com/"), None);
    }

    fn manifest_with_hosts(hosts: &str) -> Manifest {
        serde_json::from_str(&format!(r#"{{"id":"t","name":"T","hosts":{hosts}}}"#)).unwrap()
    }

    #[test]
    fn loopback_hosts_require_matching_port() {
        let m = manifest_with_hosts(r#"["localhost:8080"]"#);
        assert!(check_host(&m, "http://localhost:8080/api").is_ok());
        assert!(check_host(&m, "http://LOCALHOST:8080/api").is_ok());
        assert!(check_host(&m, "https://localhost:8080/api").is_ok());
        let err = check_host(&m, "http://localhost:9090/api").unwrap_err().to_string();
        assert!(err.contains("port") && err.contains("hosts") && err.contains("localhost:8080"), "{err}");
        // localhost and 127.0.0.1 are not interchangeable.
        assert!(check_host(&m, "http://127.0.0.1:8080/api").is_err());
        assert!(check_host(&m, "http://[::1]:8080/api").is_err());

        let ip = manifest_with_hosts(r#"["127.0.0.1:8080"]"#);
        assert!(check_host(&ip, "http://127.0.0.1:8080/status").is_ok());
        assert!(check_host(&ip, "https://127.0.0.1:8080/status").is_ok());
        assert!(check_host(&ip, "http://127.0.0.1:9090/status").is_err());
        assert!(check_host(&ip, "http://localhost:8080/status").is_err());

        let upper = manifest_with_hosts(r#"["LOCALHOST:8080"]"#);
        assert!(check_host(&upper, "http://localhost:8080/api").is_ok());
    }

    #[test]
    fn bare_loopback_entries_allow_nothing() {
        let bare = manifest_with_hosts(r#"["localhost","127.0.0.1","[::1]"]"#);
        for url in [
            "http://localhost:8080/api",
            "http://localhost/",
            "https://localhost/",
            "https://localhost:8443/",
            "http://127.0.0.1:8080/",
            "http://127.0.0.1/",
            "http://[::1]:8080/",
            "http://[::1]/",
        ] {
            let err = check_host(&bare, url).unwrap_err().to_string();
            assert!(err.contains("port") && err.contains("hosts") && err.contains("localhost:8080"), "{url}: {err}");
        }
    }

    #[test]
    fn loopback_default_ports_and_ipv6() {
        let http_default = manifest_with_hosts(r#"["localhost:80","127.0.0.1:80","[::1]:80"]"#);
        assert!(check_host(&http_default, "http://localhost/").is_ok());
        assert!(check_host(&http_default, "http://localhost?x=1").is_ok());
        assert!(check_host(&http_default, "http://127.0.0.1/").is_ok());
        assert!(check_host(&http_default, "http://[::1]/").is_ok());
        assert!(check_host(&http_default, "https://localhost/").is_err());
        assert!(check_host(&http_default, "https://127.0.0.1/").is_err());
        assert!(check_host(&http_default, "https://[::1]/").is_err());

        let https_default = manifest_with_hosts(r#"["localhost:443","127.0.0.1:443","[::1]:443"]"#);
        assert!(check_host(&https_default, "https://localhost/").is_ok());
        assert!(check_host(&https_default, "https://127.0.0.1/").is_ok());
        assert!(check_host(&https_default, "https://[::1]/").is_ok());
        assert!(check_host(&https_default, "http://localhost/").is_err());

        let v6 = manifest_with_hosts(r#"["[::1]:8080"]"#);
        assert!(check_host(&v6, "http://[::1]:8080/api").is_ok());
        assert!(check_host(&v6, "https://[::1]:8080/api").is_ok());
        assert!(check_host(&v6, "http://[::1]:9090/api").is_err());
        assert!(check_host(&v6, "http://[::1]/").is_err());
        assert!(check_host(&v6, "http://localhost:8080/").is_err());
        assert!(check_host(&v6, "http://127.0.0.1:8080/").is_err());
    }

    #[test]
    fn invalid_ports_at_signs_and_normal_hosts() {
        let m = manifest_with_hosts(r#"["localhost:80","localhost:443","localhost:8080","127.0.0.1:8080","[::1]:8080","api.spotify.com"]"#);
        for bad in [
            "http://localhost:/",
            "https://localhost:/",
            "http://localhost:",
            "http://localhost:0/",
            "https://localhost:0/",
            "http://localhost:65536/",
            "http://localhost:99999/",
            "http://localhost:abc/",
            "http://localhost:+8080/",
            "http://127.0.0.1:/",
            "http://127.0.0.1:0/",
            "http://127.0.0.1:65536/",
            "http://127.0.0.1:abc/",
            "http://[::1]:/",
            "http://[::1]:0/",
            "http://[::1]:65536/",
            "http://[::1]:abc/",
            "http://evil.com@localhost:8080/",
            "http://localhost:8080@evil.com/",
            "https://user@localhost:8080/",
            "https://evil.com@api.spotify.com/",
            "http://api.spotify.com/v1/me",
            "http://api.spotify.com:80/v1/me",
            "https://other.example.com/",
        ] {
            assert!(check_host(&m, bad).is_err(), "{bad} should be refused");
        }
        assert!(check_host(&m, "https://api.spotify.com/v1/me").is_ok());
        assert!(check_host(&m, "https://API.spotify.com/v1/me").is_ok());
        assert!(check_host(&m, "https://api.spotify.com:443/v1/me").is_ok());
        assert!(check_host(&m, "https://api.spotify.com:8443/v1/me").is_ok());
    }

    #[test]
    fn new_sign_in_takes_over_the_port() {
        let m: Manifest = serde_json::from_str(r#"{"id":"t","name":"T","loopbackPorts":[47399]}"#).unwrap();
        let m2 = m.clone();
        let first = std::thread::spawn(move || wait_for_redirect(&m2, 47399, "/cb", Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(300));
        let m3 = m.clone();
        let second = std::thread::spawn(move || wait_for_redirect(&m3, 47399, "/cb", Duration::from_secs(10)));
        assert!(first.join().unwrap().is_err());
        std::thread::sleep(Duration::from_millis(300));
        let mut s = std::net::TcpStream::connect(("127.0.0.1", 47399)).unwrap();
        write!(s, "GET /cb?code=x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        assert_eq!(second.join().unwrap().unwrap(), "code=x");
    }

    #[test]
    fn oversized_requests_dont_stall_the_redirect() {
        let m: Manifest = serde_json::from_str(r#"{"id":"t","name":"T","loopbackPorts":[47398]}"#).unwrap();
        let waiter = std::thread::spawn(move || wait_for_redirect(&m, 47398, "/cb", Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(300));
        // An endless header line is cut off at the cap and answered with a 404.
        let mut junk = std::net::TcpStream::connect(("127.0.0.1", 47398)).unwrap();
        let _ = write!(junk, "GET /x HTTP/1.1\r\nX: {}", "a".repeat(64 * 1024));
        let mut answer = String::new();
        let _ = junk.read_to_string(&mut answer);
        assert!(answer.starts_with("HTTP/1.1 404"));
        let mut s = std::net::TcpStream::connect(("127.0.0.1", 47398)).unwrap();
        write!(s, "GET /cb?code=y HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(waiter.join().unwrap().unwrap(), "code=y");
    }

    #[test]
    fn hands_over_only_the_plugins_own_scripts() {
        let dir = std::env::temp_dir().join(format!("honeycomb-plugins-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("demo/lib")).unwrap();
        std::fs::create_dir_all(dir.join("other")).unwrap();
        std::fs::write(dir.join("demo/main.js"), "export {}").unwrap();
        std::fs::write(dir.join("demo/lib/x.mjs"), "x").unwrap();
        std::fs::write(dir.join("demo/plugin.json"), "{}").unwrap();
        std::fs::write(dir.join("demo/.hidden.js"), "").unwrap();
        std::fs::write(dir.join("other/main.js"), "other").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("other"), dir.join("demo/linked")).unwrap();
            std::os::unix::fs::symlink(dir.join("demo"), dir.join("demo/loop")).unwrap();
        }
        let dirs = Dirs { user: dir.clone(), bundled: None };
        let got = files(&dirs, "demo").unwrap();
        let mut names: Vec<_> = got.keys().map(String::as_str).collect();
        names.sort();
        assert_eq!(names, ["lib/x.mjs", "main.js"]);
        assert!(files(&dirs, "../other").is_err());
        assert!(files(&dirs, "Demo").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn old_api_versions_are_refused() {
        let dir = std::env::temp_dir().join(format!("honeycomb-plugins-api-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("old")).unwrap();
        std::fs::write(dir.join("old").join(MANIFEST), r#"{"id":"old","name":"Old","apiVersion":1}"#).unwrap();
        assert!(read_manifest(&dir, "old").unwrap_err().to_string().contains("needs updating"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_plugins_take_the_place_of_bundled_ones() {
        let root = std::env::temp_dir().join(format!("honeycomb-plugins-dirs-{}", std::process::id()));
        let write = |dir: &str, id: &str, name: &str| {
            std::fs::create_dir_all(root.join(dir).join(id)).unwrap();
            let m = format!(r#"{{"id":"{id}","name":"{name}"}}"#);
            std::fs::write(root.join(dir).join(id).join(MANIFEST), m).unwrap();
            std::fs::write(root.join(dir).join(id).join("main.js"), name).unwrap();
        };
        write("bundled", "scrobbling", "Built in");
        write("bundled", "other", "Other");
        write("user", "scrobbling", "Mine");
        let dirs = Dirs { user: root.join("user"), bundled: Some(root.join("bundled")) };
        let listed = dirs.list();
        let names: Vec<(&str, bool)> =
            listed.iter().map(|p| (p.manifest.as_ref().unwrap().name.as_str(), p.bundled)).collect();
        assert_eq!(names, [("Other", true), ("Mine", false)]);
        assert_eq!(dirs.manifest("other").unwrap().name, "Other");
        assert_eq!(files(&dirs, "scrobbling").unwrap()["main.js"], "Mine");
        assert_eq!(files(&dirs, "other").unwrap()["main.js"], "Other");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
