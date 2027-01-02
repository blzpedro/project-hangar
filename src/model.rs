//! The workspace file and what it describes: projects, their services and how
//! each project is pointed at an environment. Nothing here knows any project.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The workspace file (projects the app manages), found by walking up from the app.
pub const WORKSPACE_FILE: &str = "project-hangar.json";

/// Hidden folder next to the workspace file for the app's own state (pinned
/// checkouts, "not in stack" choices of projects that don't say where).
pub const STATE_DIR: &str = ".project-hangar";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workspace {
    #[serde(rename = "$comment", default)]
    _comment: Option<String>,
    /// The app's own settings (not any project's).
    #[serde(default)]
    pub settings: AppSettings,
    #[serde(default)]
    pub projects: Vec<ProjectSpec>,
}

/// Project Hangar's own settings: how it looks and behaves, whatever the project.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct AppSettings {
    /// "dark", "light" or "system".
    pub theme: String,
    /// Service order: "port" or "name".
    pub sort: String,
    /// Where ⌘-click on a file opens: "auto" (Cursor, else VS Code, else the
    /// default app), "cursor", "code", "zed", "webstorm", "idea", "finder" or "custom".
    pub editor: String,
    /// For "custom": a shell command with {file}, {line} and {col}.
    pub editor_command: String,
    /// Minutes between background `git fetch`es; 0 = never.
    pub fetch_every_min: u32,
    /// Master switch for macOS notifications (each project chooses which ones).
    pub notifications: bool,
    /// Accent the UI is painted in (gradients, buttons, "running"): one of
    /// ACCENTS, or "custom" with `accent_color`.
    pub accent: String,
    /// For "custom": "#rrggbb".
    pub accent_color: String,
    /// Look for a new version on launch and once a day. Written to the file only
    /// when off: older versions refuse settings they don't know.
    #[serde(skip_serializing_if = "is_true")]
    pub check_updates: bool,
}

fn is_true(on: &bool) -> bool { *on }

/// Accent presets (the UI holds their colours).
pub const ACCENTS: &[&str] = &["blue", "indigo", "violet", "rose", "orange", "graphite", "custom"];

impl Default for AppSettings {
    fn default() -> Self {
        AppSettings {
            theme: "dark".into(),
            sort: "port".into(),
            editor: "auto".into(),
            editor_command: String::new(),
            fetch_every_min: 10,
            notifications: true,
            accent: "blue".into(),
            accent_color: String::new(),
            check_updates: true,
        }
    }
}

impl AppSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !["dark", "light", "system"].contains(&self.theme.as_str()) { return Err(format!("unknown theme {}", self.theme)); }
        if !["port", "name"].contains(&self.sort.as_str()) { return Err(format!("unknown sort {}", self.sort)); }
        if !["auto", "cursor", "code", "zed", "webstorm", "idea", "finder", "custom"].contains(&self.editor.as_str()) {
            return Err(format!("unknown editor {}", self.editor));
        }
        if self.editor == "custom" && !self.editor_command.contains("{file}") {
            return Err("the custom editor command needs {file}".into());
        }
        if self.fetch_every_min > 24 * 60 { return Err("fetch at most once a day".into()); }
        if !ACCENTS.contains(&self.accent.as_str()) { return Err(format!("unknown accent {}", self.accent)); }
        let hex = |c: &str| c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit());
        if self.accent == "custom" && !hex(&self.accent_color) {
            return Err("the custom accent needs a colour like #2f6bff".into());
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectSpec {
    pub id: String,
    pub name: String,
    /// Relative to the workspace file (or absolute).
    pub root: String,
    /// Stack file relative to `root` (same format as tests/fixtures/stack.json)…
    #[serde(default)]
    pub stack_file: Option<String>,
    /// …or the services inline.
    #[serde(default)]
    pub services: Option<Vec<ServiceSpec>>,
    #[serde(default)]
    pub ready_timeout_sec: Option<u64>,
    /// Where "not in Start stack" choices live, relative to `root` (e.g. when a
    /// script of the project reads them). Default: outside the repo, in STATE_DIR.
    #[serde(default)]
    pub skip_file: Option<String>,
    /// Environments the local copy can point at. Optional: no env, no selector.
    #[serde(default)]
    pub env: EnvConfig,
    /// Sidebar colour, "#rrggbb".
    #[serde(default)]
    pub color: Option<String>,
    /// Sidebar group (e.g. the client: "Acme"). Projects without one sit on top.
    #[serde(default)]
    pub group: Option<String>,
    /// Env to switch to when the app opens (if nothing runs yet).
    #[serde(default)]
    pub default_env: Option<String>,
    /// Start stack when the app opens.
    #[serde(default)]
    pub auto_start: bool,
    /// Service whose page opens in the browser once it's ready after a start.
    #[serde(default)]
    pub open_browser: Option<String>,
    #[serde(default)]
    pub notify: NotifyPrefs,
}

/// Which macOS notifications a project sends.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotifyPrefs {
    #[serde(default = "yes")]
    pub build_failed: bool,
    #[serde(default = "yes")]
    pub build_fixed: bool,
    #[serde(default = "yes")]
    pub stack_ready: bool,
    /// Also while the app's window has focus.
    #[serde(default)]
    pub when_focused: bool,
}

fn yes() -> bool { true }

impl Default for NotifyPrefs {
    fn default() -> Self { NotifyPrefs { build_failed: true, build_fixed: true, stack_ready: true, when_focused: false } }
}

/// How the local copy is pointed at an environment.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvConfig {
    #[serde(default)]
    pub options: Vec<EnvOption>,
    /// `<root>/<script> <env id>` does the work.
    #[serde(default)]
    pub script: Option<String>,
    /// File holding the current env id (written by the script).
    #[serde(default)]
    pub profile_file: Option<String>,
    /// Name of the variable the script gets the "not in Start stack" services in
    /// (comma-separated), so it can point consumers at deployed builds.
    #[serde(default)]
    pub skip_env_var: Option<String>,
    /// Or: set these keys in a .env file; the current env is read back from it.
    #[serde(default)]
    pub dotenv: Option<DotEnv>,
    /// Why running servers need a restart after a switch (shown in the UI).
    #[serde(default)]
    pub restart_note: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvOption {
    pub id: String,
    pub label: String,
    /// Real data (production): the UI warns while it's selected.
    #[serde(default)]
    pub danger: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DotEnv {
    /// Relative to the project root.
    pub file: String,
    /// env id → KEY → value
    pub values: HashMap<String, HashMap<String, String>>,
}

impl EnvConfig {
    pub fn label(&self, id: &str) -> String {
        self.options.iter().find(|o| o.id == id).map(|o| o.label.clone()).unwrap_or_else(|| id.to_string())
    }
    pub fn has(&self, id: &str) -> bool { self.options.iter().any(|o| o.id == id) }
    pub fn enabled(&self) -> bool { !self.options.is_empty() }
}

/// Extra log patterns of a service (case-insensitive substrings), on top of the
/// built-in ones (Angular/webpack/esbuild, Vite, .NET, Python, Go, Java…).
#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogPatterns {
    /// A compile/startup error: the trace turns red, "Copy error", notifications.
    #[serde(default)]
    pub error: Vec<String>,
    /// A successful (re)build.
    #[serde(default)]
    pub ok: Vec<String>,
    /// Lines "Hide noise" hides.
    #[serde(default)]
    pub noise: Vec<String>,
}

/// A project resolved against the workspace: absolute root and its services.
pub struct Project {
    pub spec: ProjectSpec,
    pub root: PathBuf,
    pub stack: Stack,
    /// Folder holding the workspace file (STATE_DIR lives under it).
    pub workspace: PathBuf,
}

impl Workspace {
    pub fn load(dir: &Path) -> Result<Vec<Project>, String> {
        let path = dir.join(WORKSPACE_FILE);
        let raw = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Workspace::parse(dir, &raw).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// An empty list is fine: the app then only offers to import a project.
    /// The app settings of a workspace file (defaults when it has none).
    pub fn settings(dir: &Path) -> AppSettings {
        let raw = std::fs::read_to_string(dir.join(WORKSPACE_FILE)).unwrap_or_default();
        serde_json::from_str::<Workspace>(&raw).map(|w| w.settings).unwrap_or_default()
    }

    pub fn parse(dir: &Path, raw: &str) -> Result<Vec<Project>, String> {
        let ws: Workspace = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        ws.settings.validate().map_err(|e| format!("settings: {e}"))?;
        let mut ids = HashSet::new();
        let mut out = Vec::new();
        for spec in ws.projects {
            if !ids.insert(spec.id.clone()) { return Err(format!("duplicate project {}", spec.id)); }
            out.push(Project::resolve(dir, spec)?);
        }
        Ok(out)
    }
}

impl Project {
    pub fn resolve(dir: &Path, spec: ProjectSpec) -> Result<Project, String> {
        if spec.id.is_empty() || !spec.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("project id {:?}: use letters, digits, - or _", spec.id));
        }
        let root = dir.join(&spec.root);
        let stack = match (&spec.stack_file, &spec.services) {
            (Some(f), None) => Stack::load_file(&root.join(f)).map_err(|e| format!("{}: {e}", spec.id))?,
            (None, Some(services)) => Stack::from_services(services.clone(), spec.ready_timeout_sec.unwrap_or(180))
                .map_err(|e| format!("{}: {e}", spec.id))?,
            _ => return Err(format!("{}: give either stackFile or services", spec.id)),
        };
        let env = &spec.env;
        match (env.enabled(), &env.script, &env.dotenv) {
            (false, None, None) => {}
            (false, _, _) => return Err(format!("{}: env has a script/dotenv but no options", spec.id)),
            (true, Some(_), None) | (true, None, Some(_)) => {}
            (true, _, _) => return Err(format!("{}: env needs either script or dotenv", spec.id)),
        }
        if let Some(d) = &env.dotenv {
            for o in &env.options {
                if !d.values.contains_key(&o.id) { return Err(format!("{}: dotenv has no values for {}", spec.id, o.id)); }
            }
        }
        for s in &stack.services {
            if let Some(bad) = s.only_envs.iter().find(|e| !env.has(e)) {
                return Err(format!("{}: {} lists unknown env {bad}", spec.id, s.id));
            }
        }
        if let Some(e) = spec.default_env.as_deref().filter(|e| !env.has(e)) {
            return Err(format!("{}: defaultEnv {e} is not one of its envs", spec.id));
        }
        if let Some(id) = &spec.open_browser {
            match stack.services.iter().find(|s| &s.id == id) {
                None => return Err(format!("{}: openBrowser names unknown service {id}", spec.id)),
                Some(s) if s.port.is_none() => return Err(format!("{}: openBrowser service {id} has no port", spec.id)),
                _ => {}
            }
        }
        if let Some(c) = &spec.color {
            if !(c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit())) {
                return Err(format!("{}: color must look like #1f5fd6", spec.id));
            }
        }
        if spec.name.trim().is_empty() { return Err(format!("{}: empty name", spec.id)); }
        if let Some(g) = &spec.group {
            if g.trim().is_empty() || g.trim() != g || g.chars().count() > 40 {
                return Err(format!("{}: group must be 1–40 characters, no spaces around", spec.id));
            }
        }
        Ok(Project { spec, root, stack, workspace: dir.to_path_buf() })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum RunState {
    Stopped,
    /// Part of a stack start, spawned only after the services it depends on.
    Queued,
    Starting,
    Running,
    Failed(i32),
}

impl RunState {
    pub fn label(&self) -> String {
        match self {
            RunState::Stopped => "stopped".into(),
            RunState::Queued => "queued".into(),
            RunState::Starting => "starting".into(),
            RunState::Running => "running".into(),
            RunState::Failed(c) => format!("exit {c}"),
        }
    }
}

pub struct GitView {
    pub dir: String,
    pub branch: String,
    pub dirty: usize,
    pub ahead: i32,
    pub behind: i32,
    /// Porcelain code (` M`, `??`, `A `) and path.
    pub files: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stack {
    #[serde(rename = "$comment", default)]
    _comment: Option<String>,
    #[serde(default = "default_timeout")]
    pub ready_timeout_sec: u64,
    pub services: Vec<ServiceSpec>,
}

fn default_timeout() -> u64 { 180 }
fn default_phase() -> u8 { 1 }

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceSpec {
    pub id: String,
    /// Folder the command runs in, under the project root (may be nested, e.g.
    /// src/frontend); defaults to `id`.
    #[serde(default)]
    pub dir: String,
    /// Git working copy for branch / diff / pull, relative to the project root;
    /// defaults to `dir`.
    #[serde(default)]
    repo: Option<String>,
    /// TCP port it serves on. None for workers, watchers… (running = process alive).
    #[serde(default)]
    pub port: Option<u16>,
    /// Start order: a phase starts once every service of the previous ones is ready.
    #[serde(default = "default_phase")]
    pub phase: u8,
    /// Path that answers 200 once it's ready (e.g. /remoteEntry.js). None: the
    /// port being open is enough.
    #[serde(default)]
    pub ready: Option<String>,
    /// A log line containing this marks it ready (also works without a port).
    #[serde(default)]
    pub ready_log: Option<String>,
    /// Shell command run in `dir`; `{port}` is replaced by `port`.
    command: String,
    #[serde(default)]
    pub npm_ci_if_missing: bool,
    /// Left out (and hidden) when its folder doesn't exist.
    #[serde(default)]
    pub optional: bool,
    /// Run from a separate, read-only checkout of this git ref (e.g.
    /// "origin/development") instead of your working copy: code you don't work on
    /// stays exactly what the shared environment runs, whatever branch you're on.
    #[serde(default)]
    pub pinned: Option<String>,
    /// Only part of Start stack while the project is on one of these envs (e.g. a
    /// local backend only for "local"). Empty = always.
    #[serde(default)]
    pub only_envs: Vec<String>,
    /// Overrides the project's readyTimeoutSec (a cold .NET build is slow).
    #[serde(default)]
    pub ready_timeout_sec: Option<u64>,
    #[serde(default)]
    pub log: LogPatterns,
}

impl ServiceSpec {
    pub fn repo(&self) -> &str {
        self.repo.as_deref().unwrap_or(&self.dir)
    }

    pub fn command(&self) -> String {
        match self.port {
            Some(p) => self.command.replace("{port}", &p.to_string()),
            None => self.command.clone(),
        }
    }
}

impl Stack {
    pub fn load_file(path: &Path) -> Result<Stack, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Stack::parse(&raw).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn from_services(services: Vec<ServiceSpec>, ready_timeout_sec: u64) -> Result<Stack, String> {
        Stack::validate(Stack { _comment: None, ready_timeout_sec, services })
    }

    pub fn parse(raw: &str) -> Result<Stack, String> {
        Stack::validate(serde_json::from_str(raw).map_err(|e| e.to_string())?)
    }

    fn validate(mut stack: Stack) -> Result<Stack, String> {
        let (mut ids, mut ports) = (HashSet::new(), HashSet::new());
        for s in &mut stack.services {
            if s.dir.is_empty() { s.dir = s.id.clone(); }
            // Folders stay inside the project: relative, no "..".
            let bad_dir = |p: &str| p.is_empty() || p.starts_with('/') || p.split('/').any(|c| c == "..");
            if s.id.is_empty() || s.id.contains('/') || bad_dir(&s.dir) || s.repo.as_deref().is_some_and(bad_dir) {
                return Err(format!("bad id/dir/repo {:?}", s.id));
            }
            if !ids.insert(s.id.clone()) { return Err(format!("duplicate id {}", s.id)); }
            if let Some(p) = s.port {
                if !ports.insert(p) { return Err(format!("port {p} used twice")); }
            }
            if s.phase == 0 { return Err(format!("{}: phase starts at 1", s.id)); }
            match (&s.ready, s.port) {
                (Some(r), _) if !r.starts_with('/') => return Err(format!("{}: ready must be a path like /health", s.id)),
                (Some(_), None) => return Err(format!("{}: ready needs a port (use readyLog without one)", s.id)),
                _ => {}
            }
            if s.command.trim().is_empty() { return Err(format!("{}: empty command", s.id)); }
        }
        if stack.services.is_empty() { return Err("no services".into()); }
        Ok(stack)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_stack_file() {
        let stack = Stack::parse(include_str!("../tests/fixtures/stack.json")).expect("fixture is valid");
        let shell = stack.services.iter().find(|s| s.id == "portal-shell-ui").unwrap();
        assert_eq!((shell.port, shell.phase, shell.dir.as_str()), (Some(4200), 3, "portal-shell-ui"));
        let sf = stack.services.iter().find(|s| s.id == "Storefront-UI").unwrap();
        assert_eq!(sf.command(), "npm run start -- --port 4206 --public-host http://localhost:4206");
    }

    #[test]
    fn env_is_optional_and_services_can_have_no_port() {
        let raw = r#"{"projects":[{"id":"w","name":"Worker","root":".",
            "services":[{"id":"queue","command":"python worker.py","readyLog":"waiting for jobs"},
                        {"id":"api","port":8000,"command":"python -m http.server {port}"}]}]}"#;
        let p = &Workspace::parse(Path::new("/ws"), raw).unwrap()[0];
        assert!(!p.spec.env.enabled());
        let q = &p.stack.services[0];
        assert_eq!((q.port, q.phase, q.ready_log.as_deref()), (None, 1, Some("waiting for jobs")));
        assert_eq!(p.stack.services[1].command(), "python -m http.server 8000");
        assert!(Workspace::parse(Path::new("/ws"), r#"{"projects":[]}"#).unwrap().is_empty(), "empty is fine");
    }

    /// The workspace next to this crate, when there is one (skipped elsewhere).
    #[test]
    fn real_workspace_file_loads_if_present() {
        let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        if !ws.join(WORKSPACE_FILE).is_file() { return; }
        let projects = Workspace::load(&ws).expect("the workspace file is valid");
        for p in &projects {
            assert!(!p.stack.services.is_empty(), "{}", p.spec.id);
            for s in &p.stack.services {
                assert!(s.only_envs.iter().all(|e| p.spec.env.has(e)));
            }
        }
    }

    #[test]
    fn rejects_mistakes() {
        let one = |extra: &str| format!(
            r#"{{"readyTimeoutSec":1,"services":[{{"id":"a","port":1,"phase":1,"ready":"/","command":"x"{extra}}}]}}"#
        );
        assert!(Stack::parse(&one("")).is_ok());
        assert!(Stack::parse(&one(r#","typo":true"#)).is_err(), "unknown field");
        assert!(Stack::parse(&one(r#","dir":"../x""#)).is_err(), "path escape");
        assert!(Stack::parse(&one(r#","dir":"src/frontend","repo":".""#)).is_ok(), "nested dir, repo at the root");
        assert!(Stack::parse(&one(r#","dir":"/abs""#)).is_err(), "absolute dir");
        let dup = r#"{"readyTimeoutSec":1,"services":[
            {"id":"a","port":1,"phase":1,"ready":"/","command":"x"},
            {"id":"b","port":1,"phase":1,"ready":"/","command":"x"}]}"#;
        assert!(Stack::parse(dup).is_err(), "same port twice");
        let ready_no_port = r#"{"services":[{"id":"a","ready":"/","command":"x"}]}"#;
        assert!(Stack::parse(ready_no_port).is_err(), "ready path without a port");
        let half_env = r#"{"projects":[{"id":"p","name":"P","root":".","services":[{"id":"a","command":"x"}],
            "env":{"options":[{"id":"dev","label":"Dev"}]}}]}"#;
        assert!(Workspace::parse(Path::new("/ws"), half_env).is_err(), "options without script/dotenv");
    }
}
