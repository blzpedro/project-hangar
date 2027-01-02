//! Looks at a folder and proposes a project: which dev servers it has, how to
//! start them and on which port. A proposal, not a guess to trust blindly — the
//! import dialog shows it for review before anything is saved.
//!
//! Knows: npm/pnpm/yarn apps (Vite, Angular, Next, CRA, plain), ASP.NET projects
//! (launchSettings.json), Django (manage.py).

use std::path::{Path, PathBuf};

/// Folders never worth descending into.
const SKIP_DIRS: &[&str] = &[
    "node_modules", ".git", "dist", "build", "out", "bin", "obj", "target", ".angular",
    ".next", ".nuxt", "vendor", "coverage", ".venv", "venv", "__pycache__", ".idea", ".vscode",
    "copilot-worktrees",
];
const MAX_DEPTH: usize = 7; // .NET solutions nest deep (src/backend/api/src/Presentation/X)

#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub id: String,
    pub name: String,
    /// As it goes in the workspace file: relative to it when inside, else absolute.
    pub root: String,
    pub services: Vec<ProposedService>,
    /// What the detector noticed and the user may want to know.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProposedService {
    pub id: String,
    /// Relative to the project root ("" = the root itself).
    pub dir: String,
    /// Git repo relative to the project root, when not the service dir itself.
    pub repo: Option<String>,
    pub command: String,
    pub port: Option<u16>,
    pub ready: Option<String>,
    /// "vite", "angular", "next", "react", "node", "dotnet", "django".
    pub kind: String,
    pub npm_ci_if_missing: bool,
}

pub fn detect(folder: &Path, workspace: &Path) -> Result<Proposal, String> {
    let folder = folder.canonicalize().map_err(|_| format!("no such folder {}", folder.display()))?;
    if !folder.is_dir() { return Err(format!("{} is not a folder", folder.display())); }
    let name = folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "project".into());
    let root = match workspace.canonicalize().ok().and_then(|w| folder.strip_prefix(&w).ok().map(Path::to_path_buf)) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().to_string(),
        _ => folder.to_string_lossy().to_string(),
    };
    let mut services = Vec::new();
    let mut notes = Vec::new();
    walk(&folder, &folder, 0, &mut services);

    // Git repos: where each service's branch/diff/pull come from.
    let repo_of = |dir: &str| -> Option<String> {
        let mut cur = folder.join(dir);
        loop {
            if cur.join(".git").exists() {
                return cur.strip_prefix(&folder).ok().map(|r| { let r = r.to_string_lossy().to_string(); if r.is_empty() { ".".into() } else { r } });
            }
            if cur == folder || !cur.pop() { return None; }
        }
    };
    for s in &mut services {
        let repo = repo_of(&s.dir);
        s.repo = repo.filter(|r| *r != s.dir);
    }
    if services.iter().all(|s| repo_of(&s.dir).is_none()) && !services.is_empty() {
        notes.push("Not a git repository: branch, changes and pull won't show.".into());
    }

    // Unique ids and ports.
    let mut seen_ids: Vec<String> = Vec::new();
    for s in &mut services {
        let mut id = s.id.clone();
        let mut n = 2;
        while seen_ids.contains(&id) { id = format!("{}-{n}", s.id); n += 1; }
        seen_ids.push(id.clone());
        s.id = id;
    }
    let mut seen_ports: Vec<u16> = Vec::new();
    for s in &mut services {
        if let Some(p) = s.port {
            if seen_ports.contains(&p) {
                notes.push(format!("{} and another service both use port {p}: change one.", s.id));
            }
            seen_ports.push(p);
        }
    }
    if services.is_empty() {
        notes.push("No dev server found (package.json with dev/start/serve, ASP.NET launchSettings.json or manage.py). You can still add one by hand.".into());
    }
    services.sort_by(|a, b| a.dir.cmp(&b.dir));
    Ok(Proposal { id: slug(&name), name, root, services, notes })
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<ProposedService>) {
    let rel = dir.strip_prefix(root).map(|r| r.to_string_lossy().to_string()).unwrap_or_default();
    let rel = if rel.is_empty() { ".".to_string() } else { rel }; // the project root itself
    if let Some(s) = node_service(dir, &rel) { out.push(s); }
    if let Some(s) = django_service(dir, &rel) { out.push(s); }
    out.extend(dotnet_services(dir, &rel));
    if depth >= MAX_DEPTH { return; }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut subdirs: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| p.file_name().is_some_and(|n| {
            let n = n.to_string_lossy();
            !n.starts_with('.') && !SKIP_DIRS.contains(&n.as_ref())
        }))
        .filter(|p| !is_linked_worktree(p))
        .collect();
    subdirs.sort();
    for sub in subdirs { walk(root, &sub, depth + 1, out); }
}

/// A linked git worktree: a second checkout of a repo, so its services are
/// duplicates. Its `.git` is a file pointing at `<repo>/.git/worktrees/<name>`;
/// a submodule's points under `.git/modules/`.
fn is_linked_worktree(dir: &Path) -> bool {
    let Some(text) = read(&dir.join(".git")) else { return false }; // a folder: a plain repo
    let Some(target) = text.strip_prefix("gitdir:") else { return false };
    let mut up = Path::new(target.trim()).ancestors().skip(1).map(|p| p.file_name());
    matches!((up.next(), up.next()), (Some(Some(a)), Some(Some(b))) if a == "worktrees" && b == ".git")
}

/// File text without a UTF-8 BOM (Visual Studio writes one; JSON parsers refuse it).
fn read(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(text))
}

/// npm / pnpm / yarn app with a dev-ish script.
fn node_service(dir: &Path, rel: &str) -> Option<ProposedService> {
    let pkg: serde_json::Value = serde_json::from_str(&read(&dir.join("package.json"))?).ok()?;
    let scripts = pkg.get("scripts")?.as_object()?;
    let script = ["dev", "start", "serve"].into_iter().find(|s| scripts.contains_key(*s))?;
    let script_text = scripts.get(script).and_then(|v| v.as_str()).unwrap_or("");
    let has_dep = |name: &str| ["dependencies", "devDependencies"].iter()
        .any(|k| pkg.get(k).and_then(|d| d.get(name)).is_some());
    // The project's own choice first; several lockfiles may coexist.
    let declared = pkg.get("packageManager").and_then(|v| v.as_str()).unwrap_or("");
    let runner = if declared.starts_with("pnpm") { "pnpm" }
        else if declared.starts_with("yarn") { "yarn" }
        else if declared.starts_with("npm") || dir.join("package-lock.json").exists() { "npm run" }
        else if dir.join("pnpm-lock.yaml").exists() { "pnpm" }
        else if dir.join("yarn.lock").exists() { "yarn" }
        else { "npm run" };
    let (kind, default_port) = if has_dep("vite") || script_text.contains("vite") { ("vite", 5173) }
        else if has_dep("@angular/core") { ("angular", 4200) }
        else if has_dep("next") { ("next", 3000) }
        else if has_dep("react-scripts") { ("react", 3000) }
        else { ("node", 3000) };
    let port = port_in_script(script_text)
        .or_else(|| next_short_port(script_text))
        .or_else(|| vite_port(dir))
        .or_else(|| angular_port(dir))
        .unwrap_or(default_port);
    // The folder says more than package names like "app" or "frontend-app"; at the
    // project root (no folder of its own) the package name is all there is.
    let name = if rel == "." {
        pkg.get("name").and_then(|n| n.as_str()).map(slug).filter(|s| !s.is_empty()).unwrap_or_else(|| dir_id(dir))
    } else {
        dir_id(dir)
    };
    Some(ProposedService {
        id: name,
        dir: rel.to_string(),
        repo: None,
        command: format!("{runner} {script}"),
        port: Some(port),
        ready: Some("/".into()),
        kind: kind.into(),
        npm_ci_if_missing: runner == "npm run",
    })
}

fn port_in_script(script: &str) -> Option<u16> {
    let i = script.find("--port")?;
    script[i + 6..].trim_start_matches(['=', ' ']).chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
}

/// `next dev -p 3001` or `-p3001`. Only what follows `next` in its own command:
/// `-p` means other things to other tools. Next refuses `-p=3001`.
fn next_short_port(script: &str) -> Option<u16> {
    const QUOTES: [char; 2] = ['"', '\''];
    let bare = |w: &'_ str| w.trim_matches(QUOTES).to_string();
    // An odd number of quotes: a quoted command (concurrently's) starts or ends here.
    let edge = |w: &str| w.matches(QUOTES).count() % 2 == 1;
    let closes = |w: &str| edge(w) && w.ends_with(QUOTES);
    script.split(['&', '|', ';']).find_map(|command| {
        let mut words = command.split_whitespace();
        let next = words.find(|w| { let w = bare(w); w == "next" || w.ends_with("/next") })?;
        if closes(next) { return None; }
        while let Some(word) = words.next() {
            if edge(word) && !closes(word) { break; }
            if let Some(attached) = bare(word).strip_prefix("-p") {
                if !attached.is_empty() { return attached.parse().ok(); }
                if closes(word) { break; }
                return bare(words.next()?).parse().ok();
            }
            if closes(word) { break; }
        }
        None
    })
}

/// The number after `key` used as a whole word ("port: 3001", "\"port\": 4200"),
/// not inside another one ("export default …").
fn number_after(text: &str, key: &str) -> Option<u16> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(key).find_map(|(i, _)| {
        let before = text[..i].chars().next_back();
        if before.is_some_and(word) { return None; }
        let rest = text[i + key.len()..].trim_start_matches([' ', ':', '"', '=', '\t']);
        if rest.len() == text.len() - i - key.len() { return None; } // no separator: "portal…"
        rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
    })
}

fn vite_port(dir: &Path) -> Option<u16> {
    ["vite.config.ts", "vite.config.js", "vite.config.mts", "vite.config.mjs"].iter()
        .find_map(|f| read(&dir.join(f)))
        .and_then(|t| number_after(&t, "port"))
}

fn angular_port(dir: &Path) -> Option<u16> {
    number_after(&read(&dir.join("angular.json"))?, "\"port\"")
}

/// ASP.NET project: a .csproj with Properties/launchSettings.json (http profile).
fn dotnet_services(dir: &Path, rel: &str) -> Vec<ProposedService> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let projects: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "csproj")).collect();
    let Some(csproj) = projects.first() else { return Vec::new() };
    let Some(settings) = read(&dir.join("Properties/launchSettings.json")) else { return Vec::new() };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&settings) else { return Vec::new() };
    let Some(profiles) = json.get("profiles").and_then(|p| p.as_object()) else { return Vec::new() };
    // Prefer a "Project" profile with an http:// URL.
    let pick = profiles.iter()
        .filter(|(_, v)| v.get("commandName").and_then(|c| c.as_str()) == Some("Project"))
        .find_map(|(name, v)| {
            let urls = v.get("applicationUrl")?.as_str()?;
            let http = urls.split(';').find(|u| u.starts_with("http://"))?;
            let port: u16 = http.rsplit(':').next()?.trim_end_matches('/').parse().ok()?;
            Some((name.clone(), port))
        });
    let Some((profile, port)) = pick else { return Vec::new() };
    let id = csproj.file_stem().map(|s| slug(&s.to_string_lossy())).unwrap_or_else(|| dir_id(dir));
    // dotnet often lives in ~/.dotnet, which a Finder-launched app's PATH lacks.
    let prefix = if std::env::var_os("HOME").is_some_and(|h| Path::new(&h).join(".dotnet/dotnet").exists()) {
        "export DOTNET_ROOT=\"$HOME/.dotnet\" PATH=\"$HOME/.dotnet:$PATH\" DOTNET_CLI_UI_LANGUAGE=en; "
    } else {
        "export DOTNET_CLI_UI_LANGUAGE=en; "
    };
    vec![ProposedService {
        id,
        dir: rel.to_string(),
        repo: None,
        command: format!("{prefix}dotnet run --launch-profile {profile}"),
        port: Some(port),
        ready: None, // an API's "/" is often 404: the port opening is enough
        kind: "dotnet".into(),
        npm_ci_if_missing: false,
    }]
}

fn django_service(dir: &Path, rel: &str) -> Option<ProposedService> {
    let manage = read(&dir.join("manage.py"))?;
    if !manage.contains("django") { return None; }
    Some(ProposedService {
        id: dir_id(dir),
        dir: rel.to_string(),
        repo: None,
        command: "python manage.py runserver {port}".into(),
        port: Some(8000),
        ready: None,
        kind: "django".into(),
        npm_ci_if_missing: false,
    })
}

fn dir_id(dir: &Path) -> String {
    dir.file_name().map(|n| slug(&n.to_string_lossy())).filter(|s| !s.is_empty()).unwrap_or_else(|| "app".into())
}

/// "@acme/My App" → "acme-my-app"
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() { out.push(c.to_ascii_lowercase()); }
        else if !out.ends_with('-') && !out.is_empty() { out.push('-'); }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn finds_vite_angular_and_dotnet_services() {
        let ws = std::env::temp_dir().join(format!("devpanel-detect-{}", std::process::id()));
        let root = ws.join("shop");
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        write(&root, "web/package.json", r#"{"name":"@shop/web","scripts":{"dev":"vite"},"devDependencies":{"vite":"7"}}"#);
        write(&root, "web/vite.config.ts", "export default { server: { port: 3001 } }");
        write(&root, "admin/package.json", r#"{"name":"admin","scripts":{"start":"ng serve"},"dependencies":{"@angular/core":"21"}}"#);
        write(&root, "admin/node_modules/x/package.json", r#"{"scripts":{"dev":"x"}}"#);
        write(&root, "api/Shop.Api/Shop.Api.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\"/>");
        write(&root, "api/Shop.Api/Properties/launchSettings.json",
            // Visual Studio writes a BOM: the detector must cope.
            &format!("\u{feff}{}", r#"{"profiles":{"http":{"commandName":"Project","applicationUrl":"http://localhost:5133"},"IIS":{"commandName":"IISExpress"}}}"#));

        let p = detect(&root, &ws).unwrap();
        assert_eq!((p.id.as_str(), p.name.as_str(), p.root.as_str()), ("shop", "shop", "shop"));
        let by = |id: &str| p.services.iter().find(|s| s.id == id).unwrap_or_else(|| panic!("{id}: {:?}", p.services));
        let web = by("web");
        assert_eq!((web.dir.as_str(), web.command.as_str(), web.port, web.kind.as_str()), ("web", "npm run dev", Some(3001), "vite"));
        assert_eq!(web.repo.as_deref(), Some("."), "git repo at the project root");
        assert_eq!(by("admin").port, Some(4200));
        let api = by("shop-api");
        assert_eq!((api.port, api.ready.as_deref()), (Some(5133), None));
        assert!(api.command.ends_with("dotnet run --launch-profile http"));
        assert_eq!(p.services.len(), 3, "node_modules is not scanned: {:?}", p.services);
        std::fs::remove_dir_all(&ws).ok();
    }

    #[test]
    fn skips_worktrees_but_keeps_submodules() {
        let ws = std::env::temp_dir().join(format!("devpanel-detect-wt-{}", std::process::id()));
        let root = ws.join("shop");
        let _ = std::fs::remove_dir_all(&ws);
        let app = r#"{"scripts":{"dev":"vite"}}"#;
        for dir in ["web", "copilot-worktrees/fix/web", "linked/web", "lib", "nested"] {
            write(&root, &format!("{dir}/package.json"), app);
        }
        write(&root, "linked/.git", "gitdir: /repos/shop/.git/worktrees/linked\n");
        write(&root, "lib/.git", "gitdir: ../.git/modules/lib\n");
        // A submodule checked out inside a worktree is still a submodule.
        write(&root, "nested/.git", "gitdir: /repos/shop/.git/worktrees/x/modules/nested\n");

        let dirs = |folder: &Path| detect(folder, &ws).unwrap().services.into_iter().map(|s| s.dir).collect::<Vec<_>>();
        assert_eq!(dirs(&root), ["lib", "nested", "web"]);
        // Importing a worktree itself still finds its services.
        assert_eq!(dirs(&root.join("linked")), ["web"]);
        std::fs::remove_dir_all(&ws).ok();
    }

    #[test]
    fn outside_the_workspace_root_is_absolute() {
        let dir = std::env::temp_dir().join(format!("devpanel-detect-out-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = detect(&dir, Path::new("/nonexistent-ws")).unwrap();
        assert!(Path::new(&p.root).is_absolute());
        assert!(p.services.is_empty() && !p.notes.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn port_is_a_whole_word() {
        assert_eq!(number_after("export default { server: { port: 3001 } }", "port"), Some(3001));
        assert_eq!(number_after("const reportPort = 1; port = 8080", "port"), Some(8080));
        assert_eq!(number_after(r#""options": { "port": 4300 }"#, "\"port\""), Some(4300));
        assert_eq!(number_after("portal: 1", "port"), None);
    }

    #[test]
    fn reads_the_short_port_flag_of_next_only() {
        for script in ["next dev -p 3001", "next dev -p3001", "next start -H 0.0.0.0 -p 3001",
            "mkdir -p tmp && next dev -p 3001", r#"concurrently "next dev -p 3001" "tsc -w""#,
            "./node_modules/.bin/next dev -p 3001", r#"next dev -H "0.0.0.0" -p "3001""#,
            "concurrently 'next dev -p3001' 'serve -p 5000'"]
        {
            assert_eq!(next_short_port(script), Some(3001), "{script}");
        }
        for script in ["next dev", "next dev -p=3001", "mkdir -p 2024 && next dev",
            "next build && serve -p 5000", "tsc -p tsconfig.json",
            r#"concurrently "next dev" "storybook dev -p 6006""#, r#"concurrently "next dev" "serve -p 5000""#,
            "concurrently 'next dev' 'serve -p 5000'", r#"concurrently "next" "serve -p 5000""#,
            r#"concurrently "npx next" "serve -p 5000""#, r#"concurrently "next dev " "serve -p 5000""#]
        {
            assert_eq!(next_short_port(script), None, "{script}");
        }

        let dir = std::env::temp_dir().join(format!("devpanel-detect-next-{}", std::process::id()));
        write(&dir, "package.json", r#"{"scripts":{"dev":"next dev -p 3001"},"dependencies":{"next":"16"}}"#);
        let p = detect(&dir, Path::new("/nonexistent-ws")).unwrap();
        assert_eq!(p.services[0].port, Some(3001));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("@acme/My App"), "acme-my-app");
        assert_eq!(slug("Storefront-UI"), "storefront-ui");
    }
}
