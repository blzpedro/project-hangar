//! Installing an update on macOS: download, verify (sha256 and signature),
//! mount, check the bundle inside, then swap it for the running one. Nothing
//! the user has changes until `swap`, and a failed swap puts the old app back.

use crate::update::{self, Fetch, Release};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const APP: &str = "Project Hangar.app";
const BUNDLE_ID: &str = "dev.projecthangar.app";
const EXECUTABLE: &str = "project-hangar";
const IDENTITY: &str = "project-hangar";
const NAMESPACE: &str = "project-hangar-release";
/// Folders this updater makes next to the app and in the temp folder.
const STAGE: &str = ".hangar-update-";
const WORK: &str = "hangar-download-";

/// A verified new app, copied next to the one it replaces.
#[derive(Debug)]
pub struct Staged {
    pub bundle: PathBuf,
    pub dir: PathBuf,
}

impl Staged {
    fn app(&self) -> PathBuf { self.dir.join(APP) }
    pub fn discard(self) { let _ = std::fs::remove_dir_all(&self.dir); }
}

/// The .app that `exe` runs from, if it can be replaced.
pub fn bundle_of(exe: &Path) -> Result<PathBuf, String> {
    let bundle = exe.parent()
        .filter(|d| d.ends_with("Contents/MacOS"))
        .and_then(|d| d.parent()?.parent())
        .filter(|b| b.extension().is_some_and(|e| e == "app"))
        .ok_or("The app is not running from a .app bundle.")?;
    if bundle.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return Err("macOS is running the app from a temporary copy. Move it to another folder and reopen it.".into());
    }
    let parent = bundle.parent().ok_or("The app has no folder.")?;
    let probe = update::private_dir(parent, STAGE).map_err(|_| "The folder holding the app is read only.")?;
    let _ = std::fs::remove_dir(probe);
    Ok(bundle.to_path_buf())
}

pub fn running_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).map_err(|e| e.to_string())?;
    bundle_of(&exe)
}

/// Runs a system tool; its stdout, or what it complained about.
fn run(cmd: &mut Command) -> Result<String, String> {
    let name = Path::new(cmd.get_program()).file_name().unwrap_or_default().to_string_lossy().into_owned();
    let out = cmd.output().map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() { return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()); }
    Err(format!("{name}: {}", String::from_utf8_lossy(&out.stderr).trim()))
}

pub fn check_digest(file: &Path, digest: Option<&str>) -> Result<(), String> {
    let want = digest.and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("The release has no usable sha256 digest, so the download was refused.")?;
    let out = run(Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(file))?;
    match out.split_whitespace().next() {
        Some(got) if got.eq_ignore_ascii_case(want) => Ok(()),
        _ => Err("The download does not match its sha256 digest, so it was refused.".into()),
    }
}

/// `sig` must be the release key's signature of `file`.
pub fn check_signature(file: &Path, sig: &Path, key: &str, work: &Path) -> Result<(), String> {
    let key = update::public_key(key).ok_or("This build has no release key, so updates are refused.")?;
    let allowed = work.join("allowed_signers");
    std::fs::write(&allowed, format!("{IDENTITY} namespaces=\"{NAMESPACE}\" {key}\n")).map_err(|e| e.to_string())?;
    let data = File::open(file).map_err(|e| e.to_string())?;
    run(Command::new("/usr/bin/ssh-keygen")
        .args(["-Y", "verify", "-I", IDENTITY, "-n", NAMESPACE, "-f"]).arg(&allowed)
        .arg("-s").arg(sig)
        .stdin(Stdio::from(data)))
        .map(drop)
        .map_err(|_| "The signature does not match the release key, so the download was refused.".into())
}

/// A mounted image, unmounted again however we leave.
struct Mounted(PathBuf);

impl Mounted {
    fn attach(dmg: &Path, at: &Path) -> Result<Mounted, String> {
        std::fs::create_dir(at).map_err(|e| e.to_string())?;
        run(Command::new("/usr/bin/hdiutil")
            .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"]).arg(at).arg(dmg)
            .stdin(Stdio::null()))?;
        Ok(Mounted(at.to_path_buf()))
    }
}

impl Drop for Mounted {
    fn drop(&mut self) { detach(&self.0); }
}

fn detach(at: &Path) {
    let detach = |force: &[&str]| run(Command::new("/usr/bin/hdiutil").arg("detach").arg(at).args(force));
    if detach(&[]).is_err() { let _ = detach(&["-force"]); }
}

/// Is `app` a sound Project Hangar of exactly `version`?
pub fn check_bundle(app: &Path, version: &str) -> Result<(), String> {
    if !std::fs::symlink_metadata(app).is_ok_and(|m| m.is_dir()) { return Err("The image has no Project Hangar.app.".into()); }
    run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(app))?;
    let plist = app.join("Contents/Info.plist");
    let read = |key: &str| run(Command::new("/usr/libexec/PlistBuddy").arg("-c").arg(format!("Print :{key}")).arg(&plist));
    if read("CFBundleIdentifier")? != BUNDLE_ID { return Err("The image holds a different app.".into()); }
    let found = read("CFBundleShortVersionString")?;
    if found != version { return Err(format!("The image holds version {found}, not {version}.")); }
    if !app.join("Contents/MacOS").join(EXECUTABLE).is_file() { return Err("The new app has no executable.".into()); }
    Ok(())
}

/// Removes what an interrupted update of a process now gone left in `parent`.
fn sweep(parent: &Path, prefix: &str) {
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = name.strip_prefix(prefix).and_then(|r| r.split('-').next()?.parse::<i32>().ok());
        // SAFETY: signal 0 only asks whether the process exists.
        let gone = pid.is_some_and(|p| p > 0 && unsafe { libc::kill(p, 0) } != 0);
        if !gone { continue; }
        let path = entry.path();
        if path.join("mnt").is_dir() { detach(&path.join("mnt")); }
        // A saved old app with no app in its place is the only copy: keep it.
        if path.join("previous.app").exists() && !parent.join(APP).exists() { continue; }
        let _ = std::fs::remove_dir_all(path);
    }
}

/// Downloads and verifies `release`, and copies its app next to `bundle`.
pub fn stage(release: &Release, bundle: &Path, current: &str, key: &str, fetch: &Fetch) -> Result<Staged, String> {
    if !update::newer(current, &release.version) { return Err("That version is not newer.".into()); }
    if update::public_key(key).is_none() { return Err("This build has no release key, so updates are refused.".into()); }
    let sig_url = release.sig.as_deref().ok_or("This release is not signed yet.")?;
    let parent = bundle.parent().ok_or("The app has no folder.")?;
    let temp = std::env::temp_dir();
    sweep(parent, STAGE);
    sweep(&temp, WORK);
    let work = update::private_dir(&temp, WORK)?;
    let staged = (|| {
        let (dmg, sig) = (work.join("update.dmg"), work.join("update.dmg.sig"));
        fetch(&release.dmg, &dmg, 200 << 20)?;
        fetch(sig_url, &sig, 16 << 10)?;
        // Both, before the image is ever mounted.
        check_digest(&dmg, release.digest.as_deref())?;
        check_signature(&dmg, &sig, key, &work)?;
        let mounted = Mounted::attach(&dmg, &work.join("mnt"))?;
        let staged = Staged { bundle: bundle.to_path_buf(), dir: update::private_dir(parent, STAGE)? };
        let inside = mounted.0.join(APP);
        let copied = check_bundle(&inside, &release.version)
            .and_then(|()| run(Command::new("/usr/bin/ditto").arg(&inside).arg(staged.app())).map(drop))
            .and_then(|()| check_bundle(&staged.app(), &release.version));
        match copied {
            Ok(()) => Ok(staged),
            Err(e) => { staged.discard(); Err(e) }
        }
    })();
    let _ = std::fs::remove_dir_all(&work);
    staged
}

/// Puts the new app where the old one is, keeping the old one in the staging folder.
pub fn swap(staged: &Staged) -> Result<(), String> {
    let old = staged.dir.join("previous.app");
    std::fs::rename(&staged.bundle, &old).map_err(|e| format!("Could not move the current app: {e}"))?;
    std::fs::rename(staged.app(), &staged.bundle).map_err(|e| {
        match std::fs::rename(&old, &staged.bundle) {
            Ok(()) => format!("Could not put the new app in place: {e}"),
            Err(_) => format!("Could not put the new app in place: {e}. The old one is at {}", old.display()),
        }
    })
}

/// Undoes `swap`.
pub fn restore(staged: &Staged) -> Result<(), String> {
    std::fs::rename(&staged.bundle, staged.app()).map_err(|e| e.to_string())?;
    std::fs::rename(staged.dir.join("previous.app"), &staged.bundle).map_err(|e| e.to_string())
}

/// Waits for this process to exit (it holds the one-instance lock), opens the
/// new app, and only then deletes the old one; if it won't open, the old one
/// comes back. Args: pid, app, staging folder, workspace, the `open` command.
const REOPEN: &str = r#"
pid=$1 app=$2 stage=$3 workspace=$4 opener=$5
n=0
while kill -0 "$pid" 2>/dev/null; do
  n=$((n+1)); [ "$n" -gt 600 ] && exit 0
  sleep 0.2
done
if "$opener" -n --env "HANGAR_WORKSPACE=$workspace" "$app" || "$opener" -n "$app"; then
  rm -rf "$stage"
else
  mv "$app" "$stage/failed.app" && mv "$stage/previous.app" "$app" && "$opener" -n "$app" && rm -rf "$stage"
fi
"#;

fn reopen_command(pid: u32, staged: &Staged, workspace: &Path, opener: &str) -> Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", REOPEN, "reopen"]).arg(pid.to_string()).arg(&staged.bundle).arg(&staged.dir).arg(workspace).arg(opener)
        .current_dir("/")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .process_group(0);
    cmd
}

/// Leaves a helper behind that reopens the app once this process is gone.
pub fn reopen_after_exit(staged: &Staged, workspace: &Path) -> Result<(), String> {
    reopen_command(std::process::id(), staged, workspace, "/usr/bin/open").spawn().map(drop).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Temp { Temp(update::private_dir(&std::env::temp_dir(), "hangar-test-").unwrap().canonicalize().unwrap()) }
    }
    impl Drop for Temp {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    /// An ad-hoc signed stand-in for the app.
    fn fake_app(dir: &Path, version: &str, id: &str) -> PathBuf {
        let app = dir.join(APP);
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleIdentifier</key><string>{id}</string>
            <key>CFBundleExecutable</key><string>{EXECUTABLE}</string>
            <key>CFBundlePackageType</key><string>APPL</string>
            <key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"#)).unwrap();
        std::fs::copy("/usr/bin/true", app.join("Contents/MacOS").join(EXECUTABLE)).unwrap();
        run(Command::new("/usr/bin/codesign").args(["--force", "--deep", "--sign", "-"]).arg(&app)).unwrap();
        app
    }

    /// A throwaway key pair; never the owner's.
    fn key(dir: &Path, name: &str) -> (PathBuf, String) {
        let key = dir.join(name);
        run(Command::new("/usr/bin/ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f"]).arg(&key)).unwrap();
        let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        (key, public)
    }

    fn sign(key: &Path, namespace: &str, file: &Path) -> PathBuf {
        run(Command::new("/usr/bin/ssh-keygen").args(["-q", "-Y", "sign", "-n", namespace, "-f"]).arg(key).arg(file)).unwrap();
        PathBuf::from(format!("{}.sig", file.display()))
    }

    fn release(version: &str, dmg: &Path) -> Release {
        let sum = run(Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(dmg)).unwrap();
        Release {
            version: version.into(), notes: String::new(), page: String::new(), dmg: "dmg".into(),
            digest: Some(format!("sha256:{}", &sum[..64])), sig: Some("sig".into()),
        }
    }

    #[test]
    fn signature_must_be_the_release_key_and_namespace() {
        let t = Temp::new();
        let (mine, public) = key(&t.0, "mine");
        let (_, other) = key(&t.0, "other");
        let file = t.0.join("file");
        std::fs::write(&file, "payload").unwrap();
        let sig = sign(&mine, NAMESPACE, &file);
        check_signature(&file, &sig, &public, &t.0).unwrap();
        assert!(check_signature(&file, &sig, &other, &t.0).is_err(), "another key");
        assert!(check_signature(&file, &sig, "PLACEHOLDER-NOT-A-KEY", &t.0).unwrap_err().contains("no release key"));
        std::fs::write(&file, "tampered").unwrap();
        assert!(check_signature(&file, &sig, &public, &t.0).is_err(), "changed file");
        std::fs::remove_file(&sig).unwrap();
        let sig = sign(&mine, "something-else", &file);
        assert!(check_signature(&file, &sig, &public, &t.0).is_err(), "another namespace");
        std::fs::write(&sig, "").unwrap();
        assert!(check_signature(&file, &sig, &public, &t.0).is_err(), "empty signature");

        assert!(check_digest(&file, None).is_err());
        assert!(check_digest(&file, Some("sha256:12")).is_err());
        assert!(check_digest(&file, Some(&format!("sha256:{}", "0".repeat(64)))).is_err());
        check_digest(&file, release("1.0.0", &file).digest.as_deref()).unwrap();
    }

    // Ignored by default: mounting an image can set off installer prompts from
    // other apps on a developer's Mac. CI runs it (see ci.yml).
    #[test]
    #[ignore = "mounts a disk image; run in CI"]
    fn installs_a_signed_image_and_refuses_the_rest() {
        let t = Temp::new();
        let (secret, public) = key(&t.0, "release");
        let installed = t.0.join("installed");
        std::fs::create_dir(&installed).unwrap();
        let bundle = fake_app(&installed, "1.0.0", BUNDLE_ID);
        assert_eq!(bundle_of(&bundle.join("Contents/MacOS").join(EXECUTABLE)).unwrap(), bundle);

        let image = |name: &str, version: &str, id: &str| {
            let src = t.0.join(name);
            fake_app(&src, version, id);
            let dmg = t.0.join(format!("{name}.dmg"));
            run(Command::new("/usr/bin/hdiutil").args(["create", "-volname", "Test", "-fs", "HFS+", "-srcfolder"]).arg(&src).arg(&dmg)).unwrap();
            let sig = sign(&secret, NAMESPACE, &dmg);
            (dmg, sig)
        };
        let attempt = |(dmg, sig): &(PathBuf, PathBuf), r: &Release| {
            stage(r, &bundle, "1.0.0", &public, &|url, dest, _| {
                std::fs::copy(if url == "sig" { sig } else { dmg }, dest).map(drop).map_err(|e| e.to_string())
            })
        };
        let leftovers = || std::fs::read_dir(&installed).unwrap().count() - 1;

        let good = image("good", "2.0.0", BUNDLE_ID);
        let stranger = image("stranger", "2.0.0", "com.example.other");
        assert!(attempt(&stranger, &release("2.0.0", &stranger.0)).unwrap_err().contains("different app"));
        assert!(attempt(&good, &release("3.0.0", &good.0)).unwrap_err().contains("not 3.0.0"), "version must match the tag");
        let bad_digest = Release { digest: Some(format!("sha256:{}", "0".repeat(64))), ..release("2.0.0", &good.0) };
        assert!(attempt(&good, &bad_digest).unwrap_err().contains("digest"));
        let wrong_sig = (good.0.clone(), stranger.1.clone());
        assert!(attempt(&wrong_sig, &release("2.0.0", &good.0)).unwrap_err().contains("signature"));
        assert_eq!(leftovers(), 0, "a refused update leaves nothing behind");
        check_bundle(&bundle, "1.0.0").unwrap();

        let staged = attempt(&good, &release("2.0.0", &good.0)).unwrap();
        check_bundle(&bundle, "1.0.0").unwrap();
        swap(&staged).unwrap();
        check_bundle(&bundle, "2.0.0").unwrap();
        check_bundle(&staged.dir.join("previous.app"), "1.0.0").unwrap();
        restore(&staged).unwrap();
        check_bundle(&bundle, "1.0.0").unwrap();

        // A swap that fails half way puts the old app back.
        std::fs::remove_dir_all(staged.app()).unwrap();
        assert!(swap(&staged).is_err());
        check_bundle(&bundle, "1.0.0").unwrap();

        // A broken code signature.
        std::fs::write(bundle.join("Contents/MacOS").join(EXECUTABLE), "broken").unwrap();
        assert!(check_bundle(&bundle, "1.0.0").is_err());
    }

    #[test]
    fn refuses_places_it_cannot_replace() {
        use std::os::unix::fs::PermissionsExt;
        let t = Temp::new();
        assert!(bundle_of(&t.0.join("target/release/devpanel")).unwrap_err().contains(".app"));
        let moved = t.0.join("AppTranslocation/x/d").join(APP).join("Contents/MacOS/project-hangar");
        assert!(bundle_of(&moved).unwrap_err().contains("temporary copy"));
        let locked = t.0.join("locked");
        std::fs::create_dir_all(locked.join(APP)).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(bundle_of(&locked.join(APP).join("Contents/MacOS/project-hangar")).unwrap_err().contains("read only"));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn sign_release_uploads_only_a_signature_that_verifies() {
        use std::os::unix::fs::PermissionsExt;
        let t = Temp::new();
        let home = t.0.join("home");
        let (repo, bin) = (t.0.join("repo"), t.0.join("bin"));
        for dir in [home.join(".config/project-hangar"), repo.join("packaging"), repo.join("assets"), bin.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // The script only ever sees this temporary HOME.
        let (_, public) = key(&home.join(".config/project-hangar"), "release-key");
        let (_, other) = key(&t.0, "other");
        std::fs::write(repo.join("packaging/sign-release.sh"), include_str!("../packaging/sign-release.sh")).unwrap();
        let uploaded = t.0.join("uploaded.sig");
        std::fs::write(bin.join("gh"), format!(
            "#!/bin/sh\nif [ \"$2\" = download ]; then shift 3; while [ \"$1\" != --dir ]; do [ \"$1\" = --pattern ] && name=$2; shift; done; echo image > \"$2/$name\"; else cp \"$4\" '{}'; fi\n",
            uploaded.display())).unwrap();
        std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let script = |tag: &str, pubkey: &str| {
            std::fs::write(repo.join("assets/release-key.pub"), pubkey).unwrap();
            Command::new("/bin/bash").arg(repo.join("packaging/sign-release.sh")).arg(tag)
                .env("HOME", &home)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env_remove("SSH_AUTH_SOCK")
                .output().unwrap().status.success()
        };
        assert!(!script("v1.2", &public), "bad tag");
        assert!(!script("v1.2.3", "PLACEHOLDER-NOT-A-KEY"), "placeholder");
        assert!(!script("v1.2.3", &other), "key that does not match");
        assert!(!uploaded.exists(), "nothing uploaded");
        assert!(script("v1.2.3", &public));
        let image = t.0.join("image");
        std::fs::write(&image, "image\n").unwrap();
        check_signature(&image, &uploaded, &public, &t.0).unwrap();
    }

    #[test]
    fn reopening_keeps_the_new_app_or_brings_the_old_one_back() {
        for (opener, expected) in [("/usr/bin/true", "new"), ("/usr/bin/false", "old")] {
            let t = Temp::new();
            let staged = Staged { bundle: t.0.join(APP), dir: t.0.join("stage") };
            for (dir, text) in [(staged.bundle.clone(), "new"), (staged.dir.join("previous.app"), "old")] {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("which"), text).unwrap();
            }
            // A pid that has already exited.
            let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
            let pid = gone.id();
            gone.wait().unwrap();
            reopen_command(pid, &staged, &t.0, opener).status().unwrap();
            assert_eq!(std::fs::read_to_string(staged.bundle.join("which")).unwrap(), expected);
        }
    }
}
