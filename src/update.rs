//! In-app updates: ask GitHub for the latest release and say when a newer,
//! signed one exists. On macOS `update_mac.rs` downloads and installs it; on
//! Windows the page only links to it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "https://github.com/blzpedro/project-hangar";
const LATEST: &str = "https://api.github.com/repos/blzpedro/project-hangar/releases/latest";
/// The owner's release key, or a placeholder (then every update is refused).
pub const PUBLIC_KEY: &str = include_str!("../assets/release-key.pub");

const DAY: Duration = Duration::from_secs(24 * 3600);
const NO_KEY: &str = "This build has no release key, so it cannot check that an update is genuine.";

/// Downloads `url` into a file, refusing more than `max` bytes. Tests pass their own.
pub type Fetch<'a> = dyn Fn(&str, &Path, u64) -> Result<(), String> + 'a;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// "1.2.3", the tag without its "v".
    pub version: String,
    /// Release notes: remote text, only ever shown as text.
    pub notes: String,
    /// The release page.
    pub page: String,
    pub dmg: String,
    /// The `digest` field of the dmg asset, as the API sent it.
    pub digest: Option<String>,
    /// Where the detached signature is; None = not signed.
    pub sig: Option<String>,
}

pub fn parse_version(v: &str) -> Option<[u64; 3]> {
    let mut parts = v.split('.').map(|p| {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) { return None; }
        p.parse::<u64>().ok()
    });
    let out = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(out)
}

pub fn newer(than: &str, version: &str) -> bool {
    matches!((parse_version(version), parse_version(than)), (Some(a), Some(b)) if a > b)
}

/// The public key, if `raw` really is one Ed25519 key (not the placeholder).
pub fn public_key(raw: &str) -> Option<String> {
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let (line, rest) = (lines.next()?, lines.next());
    let mut words = line.split_whitespace();
    let (kind, key) = (words.next()?, words.next()?);
    let base64 = key.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b));
    (rest.is_none() && kind == "ssh-ed25519" && key.len() == 68 && key.starts_with("AAAAC3NzaC1lZDI1NTE5") && base64)
        .then(|| format!("{kind} {key}"))
}

/// Reads the API's answer. Only this project's own release addresses are taken.
pub fn parse_release(json: &str) -> Result<Release, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| "GitHub sent something unexpected.")?;
    let tag = v["tag_name"].as_str().ok_or_else(|| match v["message"].as_str() {
        Some(m) => format!("GitHub said: {m}"),
        None => "GitHub sent something unexpected.".to_string(),
    })?;
    if v["draft"].as_bool() != Some(false) || v["prerelease"].as_bool() != Some(false) {
        return Err("The latest release is not a final one.".into());
    }
    let version = tag.strip_prefix('v').unwrap_or(tag);
    if parse_version(version).is_none() { return Err(format!("Unknown version tag {tag}.")); }
    let name = format!("Project-Hangar-{version}-macOS.dmg");
    let asset = |name: &str| v["assets"].as_array().and_then(|list| {
        let url = format!("{REPO}/releases/download/{tag}/{name}");
        list.iter().find(|a| a["name"].as_str() == Some(name) && a["browser_download_url"].as_str() == Some(url.as_str()))
    });
    let url = |a: &serde_json::Value| a["browser_download_url"].as_str().unwrap_or_default().to_string();
    let dmg = asset(&name).ok_or("The latest release has no macOS image.")?;
    Ok(Release {
        version: version.to_string(),
        notes: v["body"].as_str().unwrap_or_default().chars().take(20_000).collect(),
        page: format!("{REPO}/releases/tag/{tag}"),
        dmg: url(dmg),
        digest: dmg["digest"].as_str().map(str::to_string),
        sig: asset(&format!("{name}.sig")).map(url),
    })
}

/// What a check found.
#[derive(Debug, PartialEq)]
pub enum Found {
    UpToDate,
    /// Newer and signed: offered to the user.
    Offer(Release),
    /// Newer, but nothing to offer; only a manual check says why.
    Withheld(String),
}

pub fn judge(release: Release, current: &str, key: &str) -> Found {
    if !newer(current, &release.version) { return Found::UpToDate; }
    let v = &release.version;
    if public_key(key).is_none() { return Found::Withheld(format!("Version {v} exists. {NO_KEY}")); }
    if release.sig.is_none() { return Found::Withheld(format!("Version {v} exists but is not signed yet.")); }
    Found::Offer(release)
}

/// The pids of the curls running now, so quitting can stop them.
static CURLS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static QUITTING: AtomicBool = AtomicBool::new(false);

/// HTTPS only, with the system curl.
pub fn curl(url: &str, dest: &Path, max: u64) -> Result<(), String> {
    if !url.starts_with("https://") { return Err("Only HTTPS downloads are allowed.".into()); }
    if QUITTING.load(Ordering::SeqCst) { return Err("The app is quitting.".into()); }
    let mut child = crate::proc::command("curl")
        .args(["--silent", "--show-error", "--fail", "--location", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "15", "--max-time", "600", "--user-agent", "ProjectHangar"])
        .arg("--max-filesize").arg(max.to_string())
        .arg("--output").arg(dest)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    let pid = child.id();
    CURLS.lock().unwrap().push(pid);
    let deadline = Instant::now() + Duration::from_secs(620);
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? { break status; }
        if QUITTING.load(Ordering::SeqCst) || Instant::now() > deadline {
            let _ = child.kill();
        }
        thread::sleep(Duration::from_millis(50));
    };
    CURLS.lock().unwrap().retain(|&p| p != pid);
    let mut why = String::new();
    if let Some(mut e) = child.stderr.take() { let _ = std::io::Read::read_to_string(&mut e, &mut why); }
    // --max-filesize only works when the server announces the size.
    let size = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    if !status.success() { return Err(format!("Download failed. {}", why.trim())); }
    if size > max { return Err("The download is larger than expected.".into()); }
    Ok(())
}

/// Called as the app exits: no download outlives it.
pub fn quitting() {
    QUITTING.store(true, Ordering::SeqCst);
    #[cfg(unix)]
    for &pid in CURLS.lock().unwrap().iter() {
        // SAFETY: signals our own curl child.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    }
}

/// A fresh folder only this user can read.
pub fn private_dir(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = parent.join(format!("{prefix}{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        let mut builder = builder;
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
    };
    builder.create(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

fn latest(fetch: &Fetch) -> Result<Release, String> {
    let dir = private_dir(&std::env::temp_dir(), "hangar-check-")?;
    let file = dir.join("latest.json");
    let out = fetch(LATEST, &file, 2 << 20)
        .and_then(|()| std::fs::read_to_string(&file).map_err(|e| e.to_string()))
        .and_then(|json| parse_release(&json));
    let _ = std::fs::remove_dir_all(&dir);
    out
}

// ── What the page shows ─────────────────────────────────────────────────

#[derive(Default)]
pub struct State {
    pub offer: Option<Release>,
    /// Answer to the last manual action ("" after an automatic check).
    pub message: String,
    /// A download or install is going on; only one at a time.
    pub busy: bool,
    /// Downloaded, verified and copied next to the app: waiting for the go-ahead.
    #[cfg(target_os = "macos")]
    pub staged: Option<crate::update_mac::Staged>,
}

pub fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Records a check. Automatic ones (`manual` false) never say anything.
pub fn record(st: &mut State, result: Result<Found, String>, manual: bool) {
    st.message.clear();
    let message = match result {
        Ok(Found::UpToDate) => { st.offer = None; format!("Version {CURRENT} is the latest.") }
        Ok(Found::Offer(r)) => { st.offer = Some(r); String::new() }
        Ok(Found::Withheld(why)) => { st.offer = None; why }
        // Offline, rate limited…: what was already known stays.
        Err(e) => format!("Could not check for updates. {e}"),
    };
    if manual { st.message = message; }
}

pub fn check(manual: bool) {
    let found = latest(&curl).map(|r| judge(r, CURRENT, PUBLIC_KEY));
    let mut st = state();
    if !st.busy { record(&mut st, found, manual); }
}

/// Checks on launch and then once a day, while `enabled` says so. The wall
/// clock is looked at hourly, so time asleep counts.
pub fn schedule(enabled: fn() -> bool) {
    thread::spawn(move || {
        let mut last: Option<std::time::SystemTime> = None;
        loop {
            if enabled() && last.is_none_or(|t| t.elapsed().is_ok_and(|e| e >= DAY)) {
                last = Some(std::time::SystemTime::now());
                check(false);
            }
            thread::sleep(Duration::from_secs(3600));
        }
    });
}

/// Where the running app could be replaced, or why it can't (None on Windows:
/// there is nothing to install there, only the release page).
fn blocked() -> Option<String> {
    // Looked at once: it writes a probe folder, and the page asks often.
    #[cfg(target_os = "macos")]
    {
        static WHY: OnceLock<Option<String>> = OnceLock::new();
        WHY.get_or_init(|| crate::update_mac::running_bundle().err()).clone()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub fn status() -> serde_json::Value {
    // Looked at before taking the lock: it touches the disk.
    let why = if state().offer.is_some() { blocked() } else { None };
    let st = state();
    let offer = st.offer.as_ref().map(|r| {
        let mac = cfg!(target_os = "macos");
        serde_json::json!({
            "version": r.version, "notes": r.notes,
            "canInstall": mac && why.is_none(),
            "why": why,
            // The download by hand, when the app can't replace itself.
            "link": if mac { &r.dmg } else { &r.page },
        })
    });
    serde_json::json!({ "ok": true, "current": CURRENT, "offer": offer, "message": st.message, "busy": st.busy })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA comment";
    const FIXTURE: &str = include_str!("../tests/fixtures/release.json");

    fn edited(f: impl Fn(&mut serde_json::Value)) -> Result<Release, String> {
        let mut v: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        f(&mut v);
        parse_release(&v.to_string())
    }

    #[test]
    fn compares_versions_as_numbers() {
        assert!(newer("0.2.0", "0.10.0") && newer("0.2.0", "1.0.0"));
        for not in ["0.2.0", "0.1.9", "0.3", "0.3.0-rc1", "", "a.b.c", "+1.0.0"] {
            assert!(!newer("0.2.0", not), "{not}");
        }
    }

    #[test]
    fn reads_a_release_and_takes_only_its_own_addresses() {
        let r = parse_release(FIXTURE).unwrap();
        assert_eq!(r.version, "9.0.0");
        assert!(r.dmg.ends_with("/v9.0.0/Project-Hangar-9.0.0-macOS.dmg"));
        assert!(r.sig.as_deref().unwrap().ends_with(".dmg.sig"));
        assert!(r.digest.as_deref().unwrap().starts_with("sha256:"));
        assert!(edited(|v| v["draft"] = true.into()).is_err());
        assert!(edited(|v| v["prerelease"] = true.into()).is_err());
        assert!(edited(|v| v["tag_name"] = "nightly".into()).is_err());
        for url in ["http://github.com/x.dmg", "https://example.com/Project-Hangar-9.0.0-macOS.dmg"] {
            assert!(edited(|v| v["assets"][0]["browser_download_url"] = url.into()).is_err(), "{url}");
        }
        assert_eq!(edited(|v| v["assets"][1]["browser_download_url"] = "https://example.com/s".into()).unwrap().sig, None);
        assert!(parse_release("<html>").is_err());
        assert!(parse_release(r#"{"message":"API rate limit exceeded"}"#).unwrap_err().contains("rate limit"));
    }

    #[test]
    fn offers_only_signed_newer_releases_and_only_manual_checks_speak() {
        let r = parse_release(FIXTURE).unwrap();
        assert_eq!(judge(r.clone(), "0.2.0", KEY), Found::Offer(r.clone()));
        assert_eq!(judge(r.clone(), "9.0.0", KEY), Found::UpToDate);
        let unsigned = Release { sig: None, ..r.clone() };
        assert!(matches!(judge(unsigned, "0.2.0", KEY), Found::Withheld(w) if w.contains("not signed yet")));
        // The shipped placeholder refuses everything.
        let placeholder = "PLACEHOLDER-NOT-A-KEY: replace this";
        assert_eq!(public_key(placeholder), None);
        assert!(matches!(judge(r.clone(), "0.2.0", placeholder), Found::Withheld(w) if w.contains("no release key")));

        let mut st = State::default();
        record(&mut st, Ok(Found::Withheld("not signed".into())), false);
        assert_eq!((st.offer.is_none(), st.message.as_str()), (true, ""));
        record(&mut st, Ok(Found::Offer(r)), false);
        record(&mut st, Err("offline".into()), false);
        assert!(st.offer.is_some() && st.message.is_empty(), "a failed check is silent and forgets nothing");
        record(&mut st, Err("offline".into()), true);
        assert!(st.message.contains("offline"));
    }

    #[test]
    fn a_failed_fetch_is_an_error_not_a_release() {
        assert!(latest(&|_, _, _| Err("no network".into())).is_err());
        let ok = latest(&|url, dest, _| {
            assert_eq!(url, LATEST);
            std::fs::write(dest, FIXTURE).map_err(|e| e.to_string())
        });
        assert_eq!(ok.unwrap().version, "9.0.0");
        assert!(curl("http://example.com", Path::new("unused"), 1).unwrap_err().contains("HTTPS"));
    }
}
