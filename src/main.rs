#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod detect;
mod factory;
mod model;
#[cfg(target_os = "macos")]
mod notify;
#[cfg(windows)]
#[path = "notify_windows.rs"]
mod notify;
mod platform;
mod proc;
#[cfg(target_os = "macos")]
mod quit_hook;
#[cfg(target_os = "macos")]
mod titlebar;
mod update;
#[cfg(target_os = "macos")]
mod update_mac;

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use model::{AppSettings, EnvConfig, GitView, LogPatterns, Project, ProjectSpec, RunState, ServiceSpec, Workspace, STATE_DIR, WORKSPACE_FILE};

const LOG_CAP: usize = 400;
const PAGE: &str = include_str!("../ui/index.html");

struct Running {
    id: String,
    pid: u32,
    /// Outcome of the latest compile seen in its output (None = none finished yet).
    build_failed: Option<String>,
    /// The service's readyLog line showed up.
    ready_seen: bool,
}

/// Classifies a dev-server log line: Some(Err(line)) = compile failed,
/// Some(Ok) = compile succeeded. Mirrors ERR / OK in ui/index.html.
fn build_outcome(line: &str, extra: &LogPatterns) -> Option<Result<(), String>> {
    let l = line.to_lowercase();
    let has = |list: &[String]| list.iter().any(|p| !p.is_empty() && l.contains(&p.to_lowercase()));
    if has(&extra.error) { return Some(Err(line.trim().to_string())); }
    if has(&extra.ok) { return Some(Ok(())); }
    // webpack builder: "✔ Browser application bundle generation complete." is printed
    // before type errors, so only "Compiled successfully" settles it there; the
    // esbuild builder's "Application bundle generation complete. [1.2 seconds]" does.
    let esbuild_ok = l.contains("application bundle generation complete") && !l.contains("browser application bundle");
    // dotnet run: "Now listening on: http://localhost:5133" once the API is up;
    // Vite: "VITE v7.1.3  ready in 412 ms".
    let vite_ok = l.contains("vite v") && l.contains("ready in");
    if l.contains("compiled successfully") || esbuild_ok || l.contains("now listening on:") || vite_ok {
        return Some(Ok(()));
    }
    let failed = l.contains("failed to compile")
        || l.contains("error ts")
        || l.contains("error in ")
        || l.contains("npm err!")
        || l.contains("application bundle generation failed")
        || l.contains("error ng")
        || (l.contains("compiled with") && l.contains("error"))
        // .NET: "error CS0103: …", "Build FAILED.", "The build failed. Fix the build errors…"
        || l.contains("error cs")
        || l.contains("build failed")
        // …and the same from a Portuguese-localized SDK ("erro CS…", "FALHA da compilação").
        || l.contains("erro cs")
        || l.contains("falha da compila")
        // Startup crash (e.g. .NET "Unhandled exception. …SqlException: Cannot open server…").
        || l.starts_with("unhandled exception")
        // Vite transform errors, Python, Go, JVM builds.
        || l.contains("[vite] internal server error")
        || l.contains("[plugin:vite")
        || l.contains("traceback (most recent call last)")
        || l.starts_with("panic:")
        || l.contains("exception in thread")
        || l.contains("build failure")
        || l.contains("failure: build failed");
    if failed { Some(Err(line.trim().to_string())) } else { None }
}

struct SvcUi {
    spec_idx: usize,
    state: RunState,
    /// None: no TCP port (worker, watcher…); "running" = its process is alive.
    port: Option<u16>,
    /// The service's extra log patterns (see LogPatterns).
    patterns: LogPatterns,
    log: VecDeque<String>,
    /// Pinned services: "origin/development @ abc1234" once its checkout is ready.
    pinned_at: Option<String>,
    /// Bumped on every log change; the UI re-requests the full log only when it moved.
    log_rev: u64,
    /// Lines ever appended to `log` (a progress line rewritten with \r doesn't count):
    /// line k of `log` has the absolute number `log_total - log.len() + k`.
    log_total: u64,
    /// Bumped whenever `log` is cleared (service restarted): numbering starts over.
    log_epoch: u64,
    /// First compile error since the last successful compile.
    build_error: Option<String>,
    /// The last compile seen succeeded.
    build_ok: bool,
    /// Finished compiles, newest last (capped at BUILDS_KEPT).
    builds: VecDeque<Build>,
    /// A compile started ("Build at:" seen) and its outcome is still to come.
    build_open: bool,
    /// Duration of the open compile, if the builder printed it already.
    build_pending_ms: Option<u64>,
    /// Env the server was started with. proxy.conf.cjs (API target, key) is only
    /// read at startup, so a server started under another env needs a restart.
    started_with: String,
}

struct Note {
    /// Local wall-clock time, HH:MM:SS.
    at: String,
    text: String,
}

/// One finished compile of a dev server.
#[derive(Clone, Debug, PartialEq)]
struct Build {
    at: String,
    /// Duration reported by the builder (webpack "Time: Nms", esbuild "[N seconds]").
    ms: Option<u64>,
    ok: bool,
}

/// Builds kept per service.
const BUILDS_KEPT: usize = 10;

/// Duration printed by the Angular builders, in ms:
/// webpack `Build at: … - Hash: … - Time: 5123ms`, esbuild `… [3.2 seconds]`.
fn build_ms(line: &str) -> Option<u64> {
    if let Some(i) = line.find("ready in ") {
        // Vite: "VITE v7.1.3  ready in 412 ms"
        let digits: String = line[i + 9..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if line[i + 9 + digits.len()..].trim_start().starts_with("ms") { return digits.parse().ok(); }
    }
    if let Some(i) = line.find("Time: ") {
        let digits: String = line[i + 6..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if line[i + 6 + digits.len()..].starts_with("ms") { return digits.parse().ok(); }
    }
    let open = line.rfind('[')?;
    let secs = line[open + 1..].strip_suffix(" seconds]").or_else(|| line[open + 1..].strip_suffix(" seconds].").or(None))?;
    secs.trim().parse::<f64>().ok().map(|s| (s * 1000.0).round() as u64)
}

/// Notes the UI shows when the history is collapsed.
const NOTES_SHOWN: usize = 3;

fn clock() -> String {
    platform::clock()
}

/// What an open log pane already has (see /api/state?logs=).
struct LogWant {
    id: String,
    epoch: Option<u64>,
    /// Next absolute line number the pane needs; None = it has nothing.
    next: Option<u64>,
}

/// Lines of a log pane sent to the UI (the buffer keeps LOG_CAP).
const LOG_SENT: usize = 220;

impl SvcUi {
    /// Appends a log line; returns the build it finished, if any.
    fn push_log(&mut self, line: String, replace: bool) -> Option<Build> {
        let mut finished = None;
        if line.contains("Build at: ") {
            self.build_open = true;
            self.build_pending_ms = build_ms(&line);
        }
        match build_outcome(&line, &self.patterns) {
            Some(Ok(())) => {
                self.build_error = None;
                self.build_ok = true;
                finished = Some(true);
            }
            Some(Err(e)) => {
                // One record per compile: at its first error line.
                let first = self.build_open || self.build_error.is_none();
                self.build_error.get_or_insert(e);
                self.build_ok = false;
                if first { finished = Some(false); }
            }
            None => {}
        }
        let finished = finished.map(|ok| {
            let b = Build { at: clock(), ms: self.build_pending_ms.take().or_else(|| build_ms(&line)), ok };
            self.build_open = false;
            self.builds.push_back(b.clone());
            while self.builds.len() > BUILDS_KEPT { self.builds.pop_front(); }
            b
        });
        match self.log.back_mut() {
            Some(last) if replace => *last = line,
            _ => {
                self.log.push_back(line);
                self.log_total += 1;
                while self.log.len() > LOG_CAP { self.log.pop_front(); }
            }
        }
        self.log_rev += 1;
        finished
    }

    /// The compile error with what follows it (file, code frame), for copying.
    fn error_block(&self) -> Option<String> {
        let first = self.build_error.as_ref()?;
        let start = self.log.iter().rposition(|l| l.trim() == first.as_str())?;
        let lines: Vec<&str> = self.log.iter().skip(start).take(80).map(String::as_str).collect();
        Some(lines.join("\n"))
    }

    fn clear_log(&mut self) {
        self.log.clear();
        self.build_error = None;
        self.build_ok = false;
        self.build_open = false;
        self.build_pending_ms = None;
        self.log_rev += 1;
        self.log_epoch += 1;
    }
}

struct Panel {
    root: PathBuf,
    /// The project this panel manages (name, env options…).
    spec: ProjectSpec,
    /// Folder holding project-hangar.json; pinned checkouts live in .project-hangar/.
    workspace: PathBuf,
    /// Where the "not in Start stack" choices are saved.
    skip_path: PathBuf,
    /// Env currently applied to the project (one of spec.env.options, or "custom").
    profile: String,
    /// An env switch in progress; `profile` changes only if it succeeds.
    applying: Option<String>,
    specs: Vec<ServiceSpec>,
    /// How long a stack start waits for each service (stack.json readyTimeoutSec).
    ready_timeout: Duration,
    /// Stack ports that answered the last background probe (see probe loop in main).
    up: Vec<u16>,
    /// Stack ports answered by someone else (another project, an unrelated app):
    /// port → who. They are never part of `up`.
    foreign: HashMap<u16, String>,
    rows: Vec<SvcUi>,
    git: Vec<GitView>,
    events: Receiver<Event>,
    tx: Sender<Event>,
    running: Arc<Mutex<Vec<Running>>>,
    /// Bumped by every start/stop: an orchestration thread keeps going only while
    /// the generation it started with is current (a plain flag would be reset by
    /// the next start while an old thread still runs, e.g. on restart).
    generation: Arc<AtomicU64>,
    /// Orchestration notes (newest last), shown under the services; capped at LOG_CAP.
    orch: VecDeque<Note>,
    busy: bool,
    last_git: Instant,
    fetching: bool,
    last_fetch: Option<Instant>,
    /// Services the running stack start is waiting on (shown on queued rows).
    waiting_on: Vec<String>,
    /// Repo folders with a `git pull` in progress.
    pulling: Vec<String>,
    /// Services Start stack leaves out (still startable one by one). Persisted in SKIP_FILE.
    skip: Vec<String>,
    started_at: Instant,
    /// Set once shutdown() ran, so quitting doesn't kill twice.
    shut: bool,
    /// Removed from the app: its background threads end.
    retired: bool,
    /// Running services whose settings changed since they started (restart applies them).
    config_stale: Vec<String>,
    /// "Start stack when the app opens": runs once the default env is applied.
    autostart_pending: bool,
    /// The service to open in the browser once it's ready, and when it started.
    open_pending: Option<(String, Instant)>,
    /// The window has focus: notifications are only for when you look elsewhere.
    focused: Arc<std::sync::atomic::AtomicBool>,
}

enum Event {
    Log { id: String, line: String, replace: bool },
    Exit { id: String, pid: u32, code: Option<i32> },
    Note(String),
    Busy(bool),
    Git(Vec<GitView>),
    Applied { profile: String, result: Result<(), String> },
    Fetched,
    /// Sent by restart_stack once the old servers are gone.
    StartStack,
    /// Sent by restart_one once that service's old process is gone.
    StartOne(String),
    /// A macOS notification (only shown when the window isn't focused).
    Notify { title: String, body: String },
    /// The stack start spawned this (queued) service.
    Spawned { id: String },
    Waiting(Vec<String>),
    /// A `git pull` finished (repo folder).
    Pulled(String),
    /// A pinned checkout is ready at this commit.
    Pinned { id: String, at: String },
}

/// The first auto fetch runs shortly after launch (then every fetchEveryMin).
const FIRST_FETCH_AFTER: Duration = Duration::from_secs(5);

/// Messages from the request threads to the main (UI) thread.
enum UserEvent {
    Quit,
    #[cfg(target_os = "macos")]
    Menu(muda::MenuId),
    /// macOS asked to quit (Dock → Quit, logout) while servers run: confirm first.
    #[cfg(target_os = "macos")]
    AskQuit,
    /// Re-measure the traffic lights and tell the page where their centre is.
    #[cfg(target_os = "macos")]
    MeasureTitlebar,
}

type Proxy = tao::event_loop::EventLoopProxy<UserEvent>;

/// The page and its API are served to the webview only, through this scheme.
/// No TCP port: nothing outside the app (e.g. a browser tab) can reach it.
const SCHEME: &str = "devpanel";
const HOME_URL: &str = "devpanel://localhost/";

const APP_NAME: &str = "Project Hangar";

/// Project Hangar's own settings (from the workspace file), read anywhere.
static SETTINGS: std::sync::OnceLock<std::sync::RwLock<AppSettings>> = std::sync::OnceLock::new();

fn settings() -> AppSettings {
    SETTINGS.get_or_init(Default::default).read().unwrap().clone()
}

fn set_settings(s: AppSettings) {
    *SETTINGS.get_or_init(Default::default).write().unwrap() = s;
}

/// The projects on screen. Import / remove change it while the app runs.
struct App {
    panels: std::sync::RwLock<Vec<Arc<Mutex<Panel>>>>,
    workspace: PathBuf,
    /// The window has focus: notifications are only for when you look elsewhere.
    focused: Arc<std::sync::atomic::AtomicBool>,
}

impl App {
    /// A snapshot of the list (never hold the list lock while locking a panel).
    fn list(&self) -> Vec<Arc<Mutex<Panel>>> { self.panels.read().unwrap().clone() }

    fn add(&self, project: Project, at_launch: bool) -> Arc<Mutex<Panel>> {
        let (tx, rx) = mpsc::channel();
        let panel = Arc::new(Mutex::new(Panel::new(project, self.focused.clone(), tx, rx)));
        panel.lock().unwrap().refresh_git();
        if at_launch { panel.lock().unwrap().on_launch(); }
        spawn_panel_threads(&panel);
        self.panels.write().unwrap().push(panel.clone());
        panel
    }
}

type Shared = Arc<App>;

fn main() {
    // `devpanel --detect <folder>`: print what importing that folder would propose.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--detect") {
        let folder = PathBuf::from(args.get(2).map(String::as_str).unwrap_or("."));
        let ws = find_workspace().unwrap_or_else(|| PathBuf::from("/"));
        match detect::detect(&folder, &ws) {
            Ok(d) => {
                println!("{} ({})  root: {}", d.name, d.id, d.root);
                for s in &d.services {
                    let port = s.port.map(|p| format!(":{p}")).unwrap_or_default();
                    println!("  {:<28} {:<8} {:<32} {}{}", s.id, s.kind, s.dir, s.command, port);
                }
                for n in &d.notes { println!("  note: {n}"); }
            }
            Err(e) => { eprintln!("{e}"); std::process::exit(1); }
        }
        return;
    }
    // `project-hangar --notify-test`: post one notification (from the bundle's binary).
    if args.get(1).map(String::as_str) == Some("--notify-test") {
        notify::setup();
        let sent = notify::send("Notifications work", "Project Hangar", "This is how build and stack alerts will look.");
        println!("{}", if sent { "sent" } else { "not in an app bundle" });
        thread::sleep(Duration::from_secs(4));
        return;
    }
    let Some(workspace) = find_workspace().or_else(default_workspace) else {
        alert(&format!("{APP_NAME} could not start"), &format!("No {WORKSPACE_FILE} found, and none could be created."));
        return;
    };

    // One app per workspace: two would fight over the same dev servers.
    // The lock lives as long as the process (released by the OS on exit or crash).
    let _instance = match single_instance_lock(&workspace) {
        Ok(file) => file,
        Err(()) => {
            alert(&format!("{APP_NAME} is already open"), "Another window is already running. Use that one, or quit it first.");
            return;
        }
    };

    set_settings(Workspace::settings(&workspace));
    let projects = match Workspace::load(&workspace) {
        Ok(p) => p,
        Err(e) => {
            alert(&format!("{APP_NAME} could not read the projects"), &e);
            return;
        }
    };

    let focused = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let app: Shared = Arc::new(App { panels: std::sync::RwLock::new(Vec::new()), workspace: workspace.clone(), focused: focused.clone() });
    for project in projects { app.add(project, true); }
    let event_loop = tao::event_loop::EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let builder = tao::window::WindowBuilder::new()
        .with_theme(Some(tao::window::Theme::Dark))
        .with_inner_size(tao::dpi::LogicalSize::new(1080.0, 780.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(720.0, 520.0));
    // macOS: the page draws under a transparent title bar. Windows keeps the
    // system title bar and its buttons.
    #[cfg(target_os = "macos")]
    let builder = {
        use tao::platform::macos::WindowBuilderExtMacOS;
        builder
            .with_title("")
            .with_title_hidden(true)
            .with_titlebar_transparent(true)
            .with_fullsize_content_view(true)
            // tao applies this only when its own view draws, which the webview
            // covers, so the page aligns its toolbar to the measured centre
            // instead (titlebar.rs, --tl-center).
            .with_traffic_light_inset(tao::dpi::LogicalPosition::new(14.0, 18.0))
    };
    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_title(APP_NAME);
    let window = builder
        .build(&event_loop)
        .expect("window");
    let serve = app.clone();
    let webview = wry::WebViewBuilder::new()
        // Async: each request runs on its own thread, so a slow `git diff` or a
        // blocking shutdown never freezes the window.
        .with_asynchronous_custom_protocol(SCHEME.into(), move |_id, request, responder| {
            let app = serve.clone();
            let proxy = proxy.clone();
            thread::spawn(move || responder.respond(handle(&request, &app, &proxy)));
        })
        // Links to the dev servers (http://localhost:42xx) open in the default browser;
        // the panel itself never navigates away from its own page.
        .with_navigation_handler(|url| {
            if is_home(&url) { return true; }
            open_external(&url);
            false
        })
        .with_new_window_req_handler(|url, _| {
            open_external(&url);
            wry::NewWindowResponse::Deny
        })
        // The page's title bar areas: window drag / double-click (see titlebar.rs).
        .with_ipc_handler(|req| on_page_message(req.body()))
        .with_initialization_script(if cfg!(windows) { "window.HANGAR_OS = 'windows';" } else { "window.HANGAR_OS = 'mac';" })
        .with_url(HOME_URL)
        .build(&window)
        .expect("webview");

    notify::setup();
    update::schedule(|| settings().check_updates);

    #[cfg(target_os = "macos")]
    let (menu, quit_id) = {
        // Dock → Quit / logout: same confirmation as closing the window.
        let hook_app = app.clone();
        let hook_proxy = event_loop.create_proxy();
        if let Err(e) = quit_hook::install(move || {
            let panels = hook_app.list();
            if panels.iter().any(|p| p.lock().unwrap().shut) || all_live(&panels).is_empty() { return true; }
            let _ = hook_proxy.send_event(UserEvent::AskQuit);
            false
        }) {
            eprintln!("quit confirmation from the Dock unavailable: {e}");
        }

        // AppKit settles the title bar after the first layout: measure a few times.
        let measure_proxy = event_loop.create_proxy();
        thread::spawn(move || {
            for ms in [150, 600, 1500, 4000] {
                thread::sleep(Duration::from_millis(ms));
                let _ = measure_proxy.send_event(UserEvent::MeasureTitlebar);
            }
        });

        let (menu, quit_id) = build_menu();
        let menu_proxy = event_loop.create_proxy();
        muda::MenuEvent::set_event_handler(Some(move |e: muda::MenuEvent| {
            let _ = menu_proxy.send_event(UserEvent::Menu(e.id));
        }));
        (menu, quit_id)
    };

    let webview = std::rc::Rc::new(webview);
    let quit_view = webview.clone();
    let on_close = app.clone();
    // Closing the window and ⌘Q both go through here: quit right away when nothing
    // runs (in any project), otherwise ask in the page, which answers with
    // /api/quit (→ UserEvent::Quit).
    let request_quit = move |control_flow: &mut tao::event_loop::ControlFlow| {
        let live = all_live(&on_close.list());
        if live.is_empty() {
            *control_flow = tao::event_loop::ControlFlow::Exit;
            return;
        }
        let ids: Vec<String> = live.iter().map(|s| json_str(s)).collect();
        let js = format!("window.devpanelConfirmQuit && window.devpanelConfirmQuit([{}])", ids.join(","));
        if quit_view.evaluate_script(&js).is_err() {
            for p in on_close.list() { p.lock().unwrap().shutdown(); }
            *control_flow = tao::event_loop::ControlFlow::Exit;
        }
    };

    let on_exit = app.clone();
    event_loop.run(move |event, _, control_flow| {
        #[cfg(target_os = "macos")]
        use tao::event::StartCause;
        use tao::event::{Event as TaoEvent, WindowEvent};
        use tao::event_loop::ControlFlow;
        *control_flow = ControlFlow::Wait;
        match event {
            // The menu bar can only be installed once NSApp exists.
            #[cfg(target_os = "macos")]
            TaoEvent::NewEvents(StartCause::Init) => menu.init_for_nsapp(),
            #[cfg(target_os = "macos")]
            TaoEvent::UserEvent(UserEvent::MeasureTitlebar)
            | TaoEvent::WindowEvent { event: WindowEvent::Resized(_), .. } => measure_titlebar(&window, &webview),
            TaoEvent::WindowEvent { event: WindowEvent::CloseRequested, .. } => request_quit(control_flow),
            TaoEvent::WindowEvent { event: WindowEvent::Focused(f), .. } => focused.store(f, Ordering::Relaxed),
            #[cfg(target_os = "macos")]
            TaoEvent::UserEvent(UserEvent::Menu(id)) if id == quit_id => request_quit(control_flow),
            #[cfg(target_os = "macos")]
            TaoEvent::UserEvent(UserEvent::AskQuit) => request_quit(control_flow),
            TaoEvent::UserEvent(UserEvent::Quit) => *control_flow = ControlFlow::Exit,
            // Last chance (a quit the hook allowed, or a crash-free exit): never
            // leave dev servers orphaned in their own process groups.
            TaoEvent::LoopDestroyed => {
                update::quitting();
                // Downloaded but never confirmed: don't leave it next to the app.
                #[cfg(target_os = "macos")]
                if let Some(staged) = update::state().staged.take() { staged.discard(); }
                for p in on_exit.list() { p.lock().unwrap().shutdown(); }
            }
            _ => {}
        }
    });
}

/// The page's own address: WebView2 serves custom schemes as http://<scheme>.localhost.
fn is_home(url: &str) -> bool {
    url.starts_with(HOME_URL) || (cfg!(windows) && url.starts_with("http://devpanel.localhost/"))
}

/// The page's title bar areas ask for window drag / double-click (macOS only).
fn on_page_message(_message: &str) {
    #[cfg(target_os = "macos")]
    match _message {
        "drag" => titlebar::drag_from_current_event(),
        "titledbl" => titlebar::title_double_click(),
        _ => {}
    }
}

/// Tells the page where the traffic lights are.
#[cfg(target_os = "macos")]
fn measure_titlebar(window: &tao::window::Window, webview: &wry::WebView) {
    use tao::platform::macos::WindowExtMacOS;
    // SAFETY: our own live window, on the main thread.
    let centre = unsafe { titlebar::traffic_light_center(window.ns_window()) };
    if std::env::var_os("HANGAR_DEBUG").is_some() { eprintln!("traffic lights centre: {centre:?}"); }
    // Hidden buttons (full screen): fall back to the CSS default.
    let js = match centre {
        Some(c) => format!("document.documentElement.style.setProperty('--tl-center','{c:.1}px')"),
        None => "document.documentElement.style.removeProperty('--tl-center')".to_string(),
    };
    let _ = webview.evaluate_script(&js);
}

/// Background work of one project: drain events, refresh git, auto-fetch, and
/// probe its ports (never while holding the lock).
fn spawn_panel_threads(panel: &Arc<Mutex<Panel>>) {
    let probe = panel.clone();
    thread::spawn(move || {
        // Finding a port's owner costs a couple of lsof runs: remember it briefly.
        let mut seen: HashMap<u16, (Instant, Option<String>)> = HashMap::new();
        loop {
            let (ports, claim) = {
                let p = probe.lock().unwrap();
                if p.retired { return; }
                let ports: Vec<u16> = p.rows.iter().filter(|r| p.visible(r.spec_idx)).filter_map(|r| r.port).collect();
                (ports, p.claim())
            };
            let open = probe_ports(&ports);
            seen.retain(|port, (at, _)| open.contains(port) && at.elapsed() < Duration::from_secs(3));
            let (mut up, mut foreign) = (Vec::new(), HashMap::new());
            for port in open {
                let (_, holder) = seen.entry(port).or_insert_with(|| (Instant::now(), claim.holder(port)));
                match holder {
                    Some(who) => { foreign.insert(port, who.clone()); }
                    None => up.push(port),
                }
            }
            {
                let mut p = probe.lock().unwrap();
                p.up = up;
                p.foreign = foreign;
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
    let pump = panel.clone();
    thread::spawn(move || loop {
        {
            let mut p = pump.lock().unwrap();
            if p.retired { return; }
            p.drain();
            p.housekeeping();
            if p.last_git.elapsed() > Duration::from_secs(12) {
                p.last_git = Instant::now();
                p.refresh_git();
            }
            let every = settings().fetch_every_min;
            let fetch_due = every > 0 && match p.last_fetch {
                None => p.started_at.elapsed() > FIRST_FETCH_AFTER,
                Some(t) => t.elapsed() > Duration::from_secs(u64::from(every) * 60),
            };
            if fetch_due { p.fetch_all(false); }
        }
        thread::sleep(Duration::from_millis(80));
    });
}

/// /api/state: the selected project's state plus a one-line status of every
/// project (for the sidebar). Locks one panel at a time.
fn state_body(panel: &Arc<Mutex<Panel>>, panels: &[Arc<Mutex<Panel>>], want: &[LogWant], all_notes: bool) -> String {
    let mut body = panel.lock().unwrap().json(want, all_notes);
    let summaries: Vec<String> = panels.iter().map(|p| p.lock().unwrap().summary()).collect();
    body.pop(); // the closing }
    body.push_str(&format!(r#","projects":[{}]}}"#, summaries.join(",")));
    body
}

/// Everything quitting would stop, across projects ("Project · service").
fn all_live(panels: &[Arc<Mutex<Panel>>]) -> Vec<String> {
    panels.iter().flat_map(|p| {
        let p = p.lock().unwrap();
        let name = p.spec.name.clone();
        p.live_ids().into_iter().map(move |id| format!("{name} · {id}"))
    }).collect()
}

#[cfg(target_os = "macos")]
/// macOS menu bar. Without it there is no ⌘Q, and ⌘C / ⌘A don't work in the
/// webview either (macOS routes those shortcuts through the Edit menu).
/// Quit is our own item, not the predefined one: that would call NSApp
/// terminate and skip the "stop the servers?" confirmation.
fn build_menu() -> (muda::Menu, muda::MenuId) {
    use muda::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem as P, Submenu};
    let quit = MenuItem::new(format!("Quit {APP_NAME}"), true, "CmdOrCtrl+Q".parse().ok());
    let about = AboutMetadata {
        name: Some(APP_NAME.into()),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        ..Default::default()
    };
    let app = Submenu::with_items(APP_NAME, true, &[
        &P::about(None, Some(about)),
        &P::separator(),
        &P::hide(None),
        &P::hide_others(None),
        &P::show_all(None),
        &P::separator(),
        &quit,
    ]).expect("app menu");
    let edit = Submenu::with_items("Edit", true, &[
        &P::undo(None),
        &P::redo(None),
        &P::separator(),
        &P::cut(None),
        &P::copy(None),
        &P::paste(None),
        &P::select_all(None),
    ]).expect("edit menu");
    let window = Submenu::with_items("Window", true, &[
        &P::minimize(None),
        &P::fullscreen(None),
        &P::separator(),
        &P::close_window(None),
    ]).expect("window menu");
    window.set_as_windows_menu_for_nsapp();
    let menu = Menu::with_items(&[&app, &edit, &window]).expect("menu");
    (menu, quit.id().clone())
}

type Reply =wry::http::Response<Cow<'static, [u8]>>;

fn handle(request: &wry::http::Request<Vec<u8>>, app: &App, proxy: &Proxy) -> Reply {
    let method = request.method().as_str();
    let route = request.uri().path();
    let query = request.uri().query().unwrap_or("");
    if std::env::var_os("HANGAR_DEBUG").is_some() {
        eprintln!("{method} {route}");
    }

    // The Factory area needs no project either.
    if method == "GET" && route == "/factory.js" {
        return respond(200, "text/javascript; charset=utf-8", include_str!("../ui/factory.js").as_bytes());
    }
    if method == "GET" && route == "/factory.css" {
        return respond(200, "text/css; charset=utf-8", include_str!("../ui/factory.css").as_bytes());
    }
    if route.starts_with("/api/factory/") {
        return match factory::route(method, route, &q(query, "id"), request.body()) {
            Some(json) => respond(200, "application/json", json.into_bytes()),
            None => respond(404, "text/plain", &b"nope"[..]),
        };
    }

    // Workspace-level routes (no project needed).
    if route.starts_with("/api/workspace/") {
        return workspace_route(method, route, query, request.body(), app);
    }
    if route.starts_with("/api/update/") {
        return update_route(method, route, query, app, proxy);
    }
    // Every API call names its project; the first one is the default.
    let panels = app.list();
    let wanted = q(query, "project");
    let Some(panel) = panels.iter().find(|p| p.lock().unwrap().spec.id == wanted).or(panels.first()) else {
        // No project yet: the page offers to import one.
        if route == "/api/state" { return respond(200, "application/json", &br#"{"empty":true,"projects":[]}"#[..]); }
        if method == "GET" && (route == "/" || route == "/index.html") { return respond(200, "text/html; charset=utf-8", PAGE.as_bytes()); }
        return respond(404, "text/plain", &b"no projects"[..]);
    };

    if method == "GET" && (route == "/" || route == "/index.html") {
        return respond(200, "text/html; charset=utf-8", PAGE.as_bytes());
    }
    if method == "GET" && route == "/api/state" {
        // logs=id:epoch:next,… — open panes, the numbering epoch they hold, and the
        // next line number they need ("-" = nothing yet).
        let want: Vec<LogWant> = q(query, "logs").split(',').filter_map(|item| {
            let mut it = item.rsplitn(3, ':');
            let next = it.next()?.parse().ok();
            let epoch = it.next()?.parse().ok();
            Some(LogWant { id: it.next()?.to_string(), epoch, next })
        }).collect();
        let body = state_body(panel, &panels, &want, q(query, "notes") == "all");
        return respond(200, "application/json", body.into_bytes());
    }
    if method == "GET" && route == "/api/error" {
        let id = q(query, "id");
        let block = {
            let p = panel.lock().unwrap();
            p.rows.iter().find(|r| p.specs[r.spec_idx].id == id).and_then(|r| r.error_block())
        };
        return respond(200, "text/plain; charset=utf-8", block.unwrap_or_default().into_bytes());
    }
    if (method == "GET" && route == "/api/branches") || (method == "POST" && route == "/api/checkout") {
        // git runs outside the lock, like diffs.
        let id = q(query, "dir");
        let found = {
            let p = panel.lock().unwrap();
            p.specs.iter().find(|s| s.id == id).map(|s| (p.root.join(s.repo()), s.repo().to_string(), p.root.clone(), p.tx.clone()))
        };
        let Some((repo, dir, root, tx)) = found else { return respond(404, "application/json", &br#"{"ok":false,"error":"unknown service"}"#[..]); };
        let body = if method == "GET" {
            branches_json(&repo)
        } else {
            let r = git_checkout(&repo, &q(query, "branch"));
            if let Ok(ref now) = r { let _ = tx.send(Event::Note(format!("{dir}: switched to {now}"))); }
            let _ = tx.send(Event::Git(vec![git_view(&root, &dir)]));
            match r {
                Ok(now) => format!(r#"{{"ok":true,"branch":{}}}"#, json_str(&now)),
                Err(e) => format!(r#"{{"ok":false,"error":{}}}"#, json_str(&e)),
            }
        };
        return respond(200, "application/json", body.into_bytes());
    }
    if method == "GET" && route == "/api/diff" {
        // git runs outside the lock: a big diff must not stall the UI or the log pump.
        let (id, file) = (q(query, "dir"), q(query, "file"));
        let repo = {
            let p = panel.lock().unwrap();
            p.specs.iter().find(|s| s.id == id).map(|s| p.root.join(s.repo()))
        };
        let body = diff_json(repo.as_deref(), &file);
        return respond(200, "application/json", body.into_bytes());
    }
    if method == "POST" {
        let mut p = panel.lock().unwrap();
        match route {
            "/api/apply" => p.apply(q(query, "profile")),
            "/api/stack/start" => p.start_stack(),
            "/api/restart" => p.restart_stack(),
            "/api/fetch" => p.fetch_all(true),
            "/api/skip" => {
                let id = q(query, "id");
                let on = q(query, "on") == "1";
                p.set_skip(&id, on);
            }
            "/api/skipall" => {
                let list = if q(query, "on") == "1" { p.specs.iter().map(|s| s.id.clone()).collect() } else { Vec::new() };
                p.set_skip_list(list);
            }
            "/api/stop" => p.stop_all(),
            "/api/quit" => {
                drop(p);
                for other in panels.iter() { other.lock().unwrap().shutdown(); }
                let _ = proxy.send_event(UserEvent::Quit);
            }
            "/api/start" => {
                let id = q(query, "id");
                if let Some(i) = p.rows.iter().position(|r| p.specs[r.spec_idx].id == id) {
                    p.start_one(i);
                }
            }
            "/api/kill" => p.stop_id(&q(query, "id")),
            "/api/restart-one" => p.restart_one(&q(query, "id")),
            "/api/pull" => p.pull(&q(query, "dir")),
            "/api/open" => p.open_in_ide(&q(query, "dir"), &q(query, "file"), &q(query, "line"), &q(query, "col"), q(query, "base") == "repo"),
            _ => {}
        }
        return respond(204, "text/plain", &b""[..]);
    }
    respond(404, "text/plain", &b"nope"[..])
}

/// Check for, download and install a new version. Answers JSON {"ok":…}.
fn update_route(method: &str, route: &str, query: &str, app: &App, proxy: &Proxy) -> Reply {
    let reply = |v: serde_json::Value| respond(200, "application/json", v.to_string().into_bytes());
    match (method, route) {
        ("GET", "/api/update/status") => reply(update::status()),
        ("POST", "/api/update/check") => {
            update::check(true);
            reply(update::status())
        }
        // Opens the release (or its download) in the browser.
        ("POST", "/api/update/open") => {
            let link = update::status()["offer"]["link"].as_str().map(str::to_string);
            if let Some(link) = link { open_external(&link); }
            reply(serde_json::json!({ "ok": true }))
        }
        #[cfg(target_os = "macos")]
        ("POST", "/api/update/download") => reply(match download_update() {
            Ok(()) => serde_json::json!({ "ok": true, "live": all_live(&app.list()) }),
            Err(e) => serde_json::json!({ "ok": false, "error": e }),
        }),
        // stop=1: the user agreed to stop the running servers.
        #[cfg(target_os = "macos")]
        ("POST", "/api/update/install") => reply(match install_update(app, q(query, "stop") == "1") {
            Ok(live) if live.is_empty() => {
                let _ = proxy.send_event(UserEvent::Quit);
                serde_json::json!({ "ok": true })
            }
            Ok(live) => serde_json::json!({ "ok": false, "live": live }),
            Err(e) => serde_json::json!({ "ok": false, "error": e }),
        }),
        #[cfg(target_os = "macos")]
        ("POST", "/api/update/cancel") => {
            if let Some(staged) = update::state().staged.take() { staged.discard(); }
            reply(serde_json::json!({ "ok": true }))
        }
        _ => {
            let _ = (query, app, proxy);
            respond(404, "text/plain", &b"nope"[..])
        }
    }
}

/// Downloads and verifies the offered release; the running app is not touched.
#[cfg(target_os = "macos")]
fn download_update() -> Result<(), String> {
    let (release, old) = {
        let mut st = update::state();
        if st.busy { return Err("An update is already being downloaded.".into()); }
        let release = st.offer.clone().ok_or("There is no update to install.")?;
        st.busy = true;
        (release, st.staged.take())
    };
    if let Some(old) = old { old.discard(); }
    let staged = update_mac::running_bundle()
        .and_then(|bundle| update_mac::stage(&release, &bundle, update::CURRENT, update::PUBLIC_KEY, &update::curl));
    let mut st = update::state();
    st.busy = false;
    st.staged = Some(staged?);
    Ok(())
}

/// Swaps the downloaded app in, then stops the servers, like a confirmed quit.
/// Returns what is running if that still needs the user's yes. Until the swap
/// has worked nothing is stopped.
#[cfg(target_os = "macos")]
fn install_update(app: &App, stop: bool) -> Result<Vec<String>, String> {
    let panels = app.list();
    let live = all_live(&panels);
    if !stop && !live.is_empty() { return Ok(live); }
    let staged = update::state().staged.take().ok_or("Download the update first.")?;
    let swapped = update_mac::swap(&staged).and_then(|()| {
        update_mac::reopen_after_exit(&staged, &app.workspace).inspect_err(|_| { let _ = update_mac::restore(&staged); })
    });
    if let Err(e) = swapped {
        // A staging folder still holding the old app is its only copy: keep it.
        if staged.bundle.exists() { staged.discard(); }
        return Err(e);
    }
    for panel in &panels { panel.lock().unwrap().shutdown(); }
    Ok(Vec::new())
}

/// Import / remove projects, pick a folder. Answers JSON {"ok":…}.
fn workspace_route(method: &str, route: &str, query: &str, body: &[u8], app: &App) -> Reply {
    let reply = |v: serde_json::Value| respond(200, "application/json", v.to_string().into_bytes());
    let fail = |e: String| reply(serde_json::json!({ "ok": false, "error": e }));
    match (method, route) {
        ("POST", "/api/workspace/pick-folder") => match platform::pick_folder() {
            Some(path) => reply(serde_json::json!({ "ok": true, "path": path })),
            None => reply(serde_json::json!({ "ok": false, "cancelled": true })),
        },
        ("GET", "/api/workspace/detect") => {
            let path = q(query, "path");
            let path = if let Some(rest) = path.strip_prefix("~/") {
                platform::home().map(|h| h.join(rest)).unwrap_or_else(|| PathBuf::from(&path))
            } else { PathBuf::from(&path) };
            match detect::detect(&path, &app.workspace) {
                Ok(d) => {
                    let taken: Vec<String> = app.list().iter().map(|p| p.lock().unwrap().spec.id.clone()).collect();
                    let services: Vec<serde_json::Value> = d.services.iter().map(|s| serde_json::json!({
                        "id": s.id, "dir": s.dir, "repo": s.repo, "command": s.command, "port": s.port,
                        "ready": s.ready, "kind": s.kind, "npmCiIfMissing": s.npm_ci_if_missing,
                    })).collect();
                    reply(serde_json::json!({ "ok": true, "proposal": {
                        "id": d.id, "name": d.name, "root": d.root, "services": services, "notes": d.notes,
                        "idTaken": taken.contains(&d.id),
                    }}))
                }
                Err(e) => fail(e),
            }
        }
        // Body: a project as it goes in the workspace file.
        ("POST", "/api/workspace/add") => {
            let spec: serde_json::Value = match serde_json::from_slice(body) { Ok(v) => v, Err(e) => return fail(e.to_string()) };
            match add_project(app, spec) {
                Ok(id) => reply(serde_json::json!({ "ok": true, "id": id })),
                Err(e) => fail(e),
            }
        }
        // The settings sheet: the project as written in the workspace file, plus
        // what the app resolved (services of a stack file, skip list, live ids).
        ("GET", "/api/workspace/project") => {
            let id = q(query, "id");
            let Some(panel) = app.list().into_iter().find(|p| p.lock().unwrap().spec.id == id) else {
                return fail("no such project".into());
            };
            let raw = match workspace_entry(&app.workspace, &id) { Ok(v) => v, Err(e) => return fail(e) };
            let p = panel.lock().unwrap();
            reply(serde_json::json!({
                "ok": true, "project": raw, "root": p.root.display().to_string(),
                "stackFile": p.spec.stack_file, "services": p.specs, "skip": p.skip,
                "live": p.live_ids(), "profile": p.profile,
            }))
        }
        // Body: {"project": <as in the workspace file>, "skip": [ids]}.
        ("POST", "/api/workspace/update") => match update_project(app, &q(query, "id"), body) {
            Ok(()) => reply(serde_json::json!({ "ok": true })),
            Err(e) => fail(e),
        },
        ("GET", "/api/workspace/settings") => reply(serde_json::json!({
            "ok": true, "settings": settings(), "version": env!("CARGO_PKG_VERSION"),
            "folder": app.workspace.display().to_string(),
            "file": app.workspace.join(WORKSPACE_FILE).display().to_string(),
            "projects": app.list().len(),
        })),
        ("POST", "/api/workspace/settings") => match save_settings(&app.workspace, body) {
            Ok(s) => reply(serde_json::json!({ "ok": true, "settings": s })),
            Err(e) => fail(e),
        },
        // Show the workspace file in Finder, or open it in the editor.
        ("POST", "/api/workspace/reveal") => {
            platform::reveal(&app.workspace.join(WORKSPACE_FILE));
            reply(serde_json::json!({ "ok": true }))
        }
        ("POST", "/api/workspace/edit-file") => {
            open_in_editor(&app.workspace.join(WORKSPACE_FILE), 0, 1);
            reply(serde_json::json!({ "ok": true }))
        }
        // Body: {"from": group, "to": name} renames a group; {"id": project, "to": name}
        // moves one project. An empty "to" takes them out of any group.
        ("POST", "/api/workspace/group") => match regroup(app, body) {
            Ok(n) => reply(serde_json::json!({ "ok": true, "moved": n })),
            Err(e) => fail(e),
        },
        // Body: {"ids": every project id in the new order, "groups": {id: group|null}}
        // (sidebar drag and drop: order, and the group of what moved between groups).
        ("POST", "/api/workspace/order") => match reorder(app, body) {
            Ok(()) => reply(serde_json::json!({ "ok": true })),
            Err(e) => fail(e),
        },
        ("POST", "/api/workspace/remove") => match remove_project(app, &q(query, "id")) {
            Ok(()) => reply(serde_json::json!({ "ok": true })),
            Err(e) => fail(e),
        },
        _ => respond(404, "text/plain", &b"nope"[..]),
    }
}

/// Validates a project, appends it to the workspace file, and starts showing it.
fn add_project(app: &App, value: serde_json::Value) -> Result<String, String> {
    let spec: ProjectSpec = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    if app.list().iter().any(|p| p.lock().unwrap().spec.id == spec.id) {
        return Err(format!("there is already a project called {}", spec.id));
    }
    let project = Project::resolve(&app.workspace, spec)?;
    if !project.root.is_dir() { return Err(format!("no such folder {}", project.root.display())); }
    edit_workspace(&app.workspace, |projects| { projects.push(value); Ok(()) })?;
    let id = project.spec.id.clone();
    app.add(project, false);
    Ok(id)
}

/// Opens a file (at a line) in the editor chosen in the app settings.
fn open_in_editor(path: &Path, line: u32, col: u32) {
    let cfg = settings();
    let cmd = platform::editor_script(&cfg.editor, &cfg.editor_command, &path.display().to_string(), line, col);
    thread::spawn(move || { let _ = proc::shell(&cmd).status(); });
}

/// Writes the app settings into the workspace file and applies them.
fn save_settings(dir: &Path, body: &[u8]) -> Result<AppSettings, String> {
    let next: AppSettings = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    next.validate()?;
    edit_workspace_doc(dir, |doc| {
        doc.insert("settings".into(), serde_json::to_value(&next).map_err(|e| e.to_string())?);
        Ok(())
    })?;
    set_settings(next.clone());
    Ok(next)
}

/// One project's entry, as written in the workspace file.
fn workspace_entry(dir: &Path, id: &str) -> Result<serde_json::Value, String> {
    let path = dir.join(WORKSPACE_FILE);
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc: serde_json::Value = serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    doc.get("projects").and_then(|p| p.as_array())
        .and_then(|list| list.iter().find(|p| p.get("id").and_then(|v| v.as_str()) == Some(id)))
        .cloned()
        .ok_or_else(|| format!("{id} is not in the workspace file"))
}

/// Saves a project's new settings and applies them without restarting the app.
fn update_project(app: &App, id: &str, body: &[u8]) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let value = v.get("project").cloned().ok_or("no project in the request")?;
    let spec: ProjectSpec = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    if spec.id != id { return Err("a project's id can't change".into()); }
    let project = Project::resolve(&app.workspace, spec)?;
    if !project.root.is_dir() { return Err(format!("no such folder {}", project.root.display())); }
    let panel = app.list().into_iter().find(|p| p.lock().unwrap().spec.id == id).ok_or("no such project")?;
    {
        let p = panel.lock().unwrap();
        let live = p.live_ids();
        if !live.is_empty() && project.root != p.root {
            return Err("stop its servers before moving its folder".into());
        }
        let gone: Vec<&str> = live.iter().map(String::as_str)
            .filter(|l| !project.stack.services.iter().any(|s| s.id == *l)).collect();
        if !gone.is_empty() { return Err(format!("stop {} before removing it", gone.join(", "))); }
    }
    edit_workspace(&app.workspace, |projects| {
        let slot = projects.iter_mut()
            .find(|p| p.get("id").and_then(|v| v.as_str()) == Some(id))
            .ok_or_else(|| format!("{id} is not in the workspace file"))?;
        *slot = value;
        Ok(())
    })?;
    let mut p = panel.lock().unwrap();
    p.reconfigure(project);
    if let Some(list) = v.get("skip").and_then(|s| s.as_array()) {
        p.set_skip_list(list.iter().filter_map(|x| x.as_str().map(String::from)).collect());
    }
    Ok(())
}

/// Renames a group, or moves one project to another group (see the route).
fn regroup(app: &App, body: &[u8]) -> Result<usize, String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let to = v.get("to").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()).map(String::from);
    let id = v.get("id").and_then(|x| x.as_str());
    let from = v.get("from").and_then(|x| x.as_str());
    if id.is_none() && from.is_none() { return Err("say which project (id) or group (from)".into()); }
    let hit = |p: &serde_json::Value| match (id, from) {
        (Some(id), _) => p.get("id").and_then(|x| x.as_str()) == Some(id),
        (None, Some(g)) => p.get("group").and_then(|x| x.as_str()) == Some(g),
        _ => false,
    };
    let mut ids = Vec::new();
    edit_workspace(&app.workspace, |projects| {
        for p in projects.iter_mut().filter(|p| hit(p)) {
            let obj = p.as_object_mut().ok_or("a project is not a JSON object")?;
            match &to {
                Some(t) => { obj.insert("group".into(), t.clone().into()); }
                None => { obj.remove("group"); }
            }
            ids.push(obj.get("id").and_then(|x| x.as_str()).unwrap_or_default().to_string());
        }
        if ids.is_empty() { Err("nothing to move".into()) } else { Ok(()) }
    })?;
    for panel in app.list() {
        let mut p = panel.lock().unwrap();
        if ids.contains(&p.spec.id) { p.spec.group = to.clone(); }
    }
    Ok(ids.len())
}

/// Puts the projects in a new order (the file's and the sidebar's), optionally
/// changing the group of some of them in the same write.
fn reorder(app: &App, body: &[u8]) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let ids: Vec<String> = v.get("ids").and_then(|x| x.as_array()).ok_or("no ids")?
        .iter().map(|x| x.as_str().map(String::from).ok_or("ids must be strings")).collect::<Result<_, _>>()?;
    let groups: Vec<(String, Option<String>)> = v.get("groups").and_then(|g| g.as_object())
        .map(|m| m.iter().map(|(k, g)| (k.clone(), g.as_str().map(str::trim).filter(|g| !g.is_empty()).map(String::from))).collect())
        .unwrap_or_default();
    edit_workspace(&app.workspace, |projects| {
        let id_of = |p: &serde_json::Value| p.get("id").and_then(|x| x.as_str()).unwrap_or_default().to_string();
        let mut have: Vec<String> = projects.iter().map(id_of).collect();
        let mut want = ids.clone();
        have.sort(); want.sort();
        if have != want { return Err("the project list changed; try again".into()); }
        let mut old = std::mem::take(projects);
        for id in &ids {
            let i = old.iter().position(|p| id_of(p) == *id).ok_or("lost a project")?;
            projects.push(old.remove(i));
        }
        for (id, g) in &groups {
            let obj = projects.iter_mut().find(|p| id_of(p) == *id).and_then(|p| p.as_object_mut())
                .ok_or_else(|| format!("no project {id}"))?;
            match g { Some(g) => { obj.insert("group".into(), g.clone().into()); } None => { obj.remove("group"); } }
        }
        Ok(())
    })?;
    let mut panels = app.panels.write().unwrap();
    panels.sort_by_key(|p| ids.iter().position(|id| *id == p.lock().unwrap().spec.id).unwrap_or(usize::MAX));
    for p in panels.iter() {
        let mut p = p.lock().unwrap();
        if let Some((_, g)) = groups.iter().find(|(id, _)| *id == p.spec.id) { p.spec.group = g.clone(); }
    }
    Ok(())
}

/// Takes a project out of the app (and the workspace file). Its files are untouched.
fn remove_project(app: &App, id: &str) -> Result<(), String> {
    let panel = app.list().into_iter().find(|p| p.lock().unwrap().spec.id == id).ok_or("no such project")?;
    if !panel.lock().unwrap().live_ids().is_empty() {
        return Err("stop its servers first".into());
    }
    edit_workspace(&app.workspace, |projects| {
        let before = projects.len();
        projects.retain(|p| p.get("id").and_then(|v| v.as_str()) != Some(id));
        if projects.len() == before { Err(format!("{id} is not in the workspace file")) } else { Ok(()) }
    })?;
    panel.lock().unwrap().retired = true;
    app.panels.write().unwrap().retain(|p| !Arc::ptr_eq(p, &panel));
    Ok(())
}

/// Read–modify–write of the workspace file's "projects" array (pretty JSON).
fn edit_workspace(dir: &Path, f: impl FnOnce(&mut Vec<serde_json::Value>) -> Result<(), String>) -> Result<(), String> {
    edit_workspace_doc(dir, |obj| {
        let projects = obj.entry("projects").or_insert_with(|| serde_json::Value::Array(Vec::new()));
        let list = projects.as_array_mut().ok_or("\"projects\" is not a list")?;
        f(list)
    })
}

/// Read–modify–write of the whole workspace file (pretty JSON, re-checked).
fn edit_workspace_doc(dir: &Path, f: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> Result<(), String>) -> Result<(), String> {
    let path = dir.join(WORKSPACE_FILE);
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|_| "{}".into());
    let mut doc: serde_json::Value = serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    let obj = doc.as_object_mut().ok_or("the workspace file is not a JSON object")?;
    f(obj)?;
    // Re-check the whole file before writing it.
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n";
    Workspace::parse(dir, &text)?;
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn q(query: &str, key: &str) -> String {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k == key { Some(urldecode(v)) } else { None }
    }).unwrap_or_default()
}

fn urldecode(s: &str) -> String {
    let b = s.replace('+', " ");
    let bytes = b.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(Ok(v)) = b.get(i + 1..i + 3).map(|h| u8::from_str_radix(h, 16)) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn respond(status: u16, ctype: &str, body: impl Into<Cow<'static, [u8]>>) -> Reply {
    wry::http::Response::builder()
        .status(status)
        .header("Content-Type", ctype)
        .header("Cache-Control", "no-store")
        .body(body.into())
        .unwrap_or_else(|_| wry::http::Response::new(Cow::Borrowed(&b""[..])))
}

/// Exclusive lock (flock) on a per-stack file; fails if another panel holds it.
/// Fixed location: TMPDIR differs between Finder and terminal launches.
fn single_instance_lock(root: &Path) -> Result<std::fs::File, ()> {
    let dir = platform::cache_dir();
    let path = dir.join(format!(
        "devpanel-{:x}.lock",
        root.display().to_string().bytes().fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64))
    ));
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|_| ())?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(_) => Err(()),
    }
}

/// Opens an http(s) URL in the user's default browser.
fn open_external(url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") {
        platform::open_url(url);
    }
}

impl Panel {
    fn new(project: Project, focused: Arc<std::sync::atomic::AtomicBool>, tx: Sender<Event>, events: Receiver<Event>) -> Self {
        let Project { spec, root, stack, workspace } = project;
        // A project may keep it next to its own scripts (skipFile); others outside their repo.
        let skip_path = skip_path_for(&spec, &root, &workspace);
        // Servers already up at launch: assume they use the env on disk.
        let current = current_env(&spec.env, &root);
        let specs = stack.services;
        let rows = specs.iter().enumerate().map(|(spec_idx, s)| new_row(spec_idx, s, &current)).collect();
        Self {
            profile: current,
            spec,
            skip: read_skip(&skip_path, &specs),
            skip_path,
            workspace,
            applying: None,
            root,
            ready_timeout: Duration::from_secs(stack.ready_timeout_sec),
            up: Vec::new(),
            foreign: HashMap::new(),
            specs,
            rows,
            git: Vec::new(),
            events,
            tx,
            running: Arc::new(Mutex::new(Vec::new())),
            generation: Arc::new(AtomicU64::new(0)),
            orch: VecDeque::new(),
            busy: false,
            last_git: Instant::now(),
            fetching: false,
            last_fetch: None,
            waiting_on: Vec::new(),
            pulling: Vec::new(),
            started_at: Instant::now(),
            shut: false,
            retired: false,
            config_stale: Vec::new(),
            autostart_pending: false,
            open_pending: None,
            focused,
        }
    }

    /// Once, when the app opens: default env, then maybe Start stack.
    fn on_launch(&mut self) {
        if let Some(env) = self.spec.default_env.clone() {
            if env != self.profile && self.live_ids().is_empty() {
                self.note(format!("switching to {} (default env)", self.env_label(&env)));
                self.run_apply(env);
            }
        }
        if self.spec.auto_start { self.autostart_pending = true; }
    }

    /// Pump-loop chores: the pending auto start, opening the browser.
    fn housekeeping(&mut self) {
        if self.autostart_pending && self.applying.is_none() && !self.busy {
            self.autostart_pending = false;
            self.note("starting the stack (start when the app opens)");
            self.start_stack();
        }
        if let Some((id, since)) = self.open_pending.clone() {
            let row = self.rows.iter().find(|r| self.specs[r.spec_idx].id == id);
            match row {
                None => self.open_pending = None,
                Some(_) if since.elapsed() > Duration::from_secs(600) => self.open_pending = None,
                Some(r) => {
                    let ready = r.port.is_some_and(|p| self.up.contains(&p))
                        && r.build_error.is_none()
                        && (r.build_ok || since.elapsed() > Duration::from_secs(20));
                    if ready {
                        if let Some(port) = r.port { open_external(&format!("http://localhost:{port}")); }
                        self.open_pending = None;
                    }
                }
            }
        }
    }

    /// A service (re)started: its settings are current again; maybe open its page.
    fn mark_started(&mut self, id: &str) {
        self.config_stale.retain(|x| x != id);
        if self.spec.open_browser.as_deref() == Some(id) {
            self.open_pending = Some((id.to_string(), Instant::now()));
        }
    }

    /// New settings from the settings sheet (already saved). Rows keep their logs
    /// and state; running services whose settings changed are flagged for a restart.
    fn reconfigure(&mut self, project: Project) {
        let Project { spec, root, stack, workspace } = project;
        let current = current_env(&spec.env, &root);
        let old_specs = std::mem::take(&mut self.specs);
        let mut old: Vec<Option<SvcUi>> = std::mem::take(&mut self.rows).into_iter().map(Some).collect();
        let owned: Vec<String> = self.running.lock().unwrap().iter().map(|r| r.id.clone()).collect();
        let mut rows = Vec::new();
        for (j, s) in stack.services.iter().enumerate() {
            let found = old.iter().position(|r| r.as_ref().is_some_and(|r| old_specs[r.spec_idx].id == s.id));
            let row = match found.and_then(|k| old[k].take()) {
                Some(mut r) => {
                    let before = &old_specs[r.spec_idx];
                    let live = owned.contains(&s.id) || r.port.is_some_and(|p| self.up.contains(&p));
                    let (mut a, mut b) = (before.clone(), s.clone());
                    a.log = Default::default();
                    b.log = Default::default();
                    if live {
                        if a != b && !self.config_stale.contains(&s.id) { self.config_stale.push(s.id.clone()); }
                    } else {
                        r.port = s.port;
                    }
                    r.spec_idx = j;
                    r.patterns = s.log.clone();
                    r
                }
                None => new_row(j, s, &current),
            };
            rows.push(row);
        }
        self.config_stale.retain(|id| stack.services.iter().any(|s| &s.id == id));
        let skip_path = skip_path_for(&spec, &root, &workspace);
        if skip_path != self.skip_path {
            self.skip = read_skip(&skip_path, &stack.services);
            self.skip_path = skip_path;
        } else {
            self.skip.retain(|id| stack.services.iter().any(|s| &s.id == id));
        }
        self.ready_timeout = Duration::from_secs(stack.ready_timeout_sec);
        self.specs = stack.services;
        self.rows = rows;
        self.root = root;
        self.workspace = workspace;
        if self.open_pending.as_ref().is_some_and(|(id, _)| spec.open_browser.as_deref() != Some(id.as_str())) {
            self.open_pending = None;
        }
        self.spec = spec;
        if self.applying.is_none() { self.profile = current; }
        self.refresh_git();
        self.note("settings saved");
    }

    fn set_skip(&mut self, id: &str, on: bool) {
        if !self.specs.iter().any(|s| s.id == id) { return; }
        self.skip.retain(|s| s != id);
        if on { self.skip.push(id.to_string()); }
        self.save_skip(id);
    }

    /// The whole "not in Start stack" list at once (settings sheet).
    fn set_skip_list(&mut self, list: Vec<String>) {
        let mut next: Vec<String> = Vec::new();
        for id in list {
            if self.specs.iter().any(|s| s.id == id) && !next.contains(&id) { next.push(id); }
        }
        let (mut a, mut b) = (next.clone(), self.skip.clone());
        a.sort();
        b.sort();
        if a == b { return; }
        self.skip = next;
        self.save_skip("Start stack");
    }

    fn save_skip(&mut self, id: &str) {
        let body = format!(
            "# Services the Project Hangar app's Start stack leaves out (one per line).\n{}",
            self.skip.iter().map(|s| format!("{s}\n")).collect::<String>()
        );
        if let Some(dir) = self.skip_path.parent() { let _ = std::fs::create_dir_all(dir); }
        if let Err(e) = std::fs::write(&self.skip_path, body) {
            self.note(format!("could not save {}: {e}", self.skip_path.display()));
        }
        // Re-point the shell's manifest (local ↔ deployed) for the current env now;
        // ng serve picks the changed asset up, a browser reload shows it.
        if self.busy || self.applying.is_some() {
            self.note(format!("{id}: env re-applied on the next start"));
        } else if self.spec.env.script.is_some() {
            self.run_apply(self.profile.clone());
        }
    }

    /// Points the project at another env; `profile` switches only once it succeeded.
    fn apply(&mut self, profile: String) {
        if self.applying.is_some() || self.busy { return; }
        if profile == self.profile || !self.spec.env.has(&profile) { return; }
        self.run_apply(profile);
    }

    fn run_apply(&mut self, profile: String) {
        self.applying = Some(profile.clone());
        let (root, env, tx, skip) = (self.root.clone(), self.spec.env.clone(), self.tx.clone(), self.skip.clone());
        thread::spawn(move || {
            let result = apply_env(&env, &root, &profile, &skip, &tx);
            let _ = tx.send(Event::Applied { profile, result });
        });
    }

    fn env_label(&self, id: &str) -> String {
        // No environments at all: nothing to show (the sidebar then shows just the count).
        if self.spec.env.options.is_empty() { String::new() }
        else if self.spec.env.has(id) { self.spec.env.label(id) } else { "Custom".into() }
    }

    /// One line for the sidebar: name, env, how many services answer, trouble.
    fn summary(&self) -> String {
        let visible: Vec<&SvcUi> = self.rows.iter().filter(|r| self.visible(r.spec_idx)).collect();
        let running = visible.iter().filter(|r| self.is_up(r)).count();
        let broken = visible.iter().filter(|r| r.build_error.is_some()).count();
        let danger = self.spec.env.options.iter().any(|o| o.id == self.profile && o.danger);
        format!(
            r#"{{"id":{},"name":{},"color":{},"group":{},"env":{},"envLabel":{},"danger":{danger},"running":{running},"total":{},"broken":{broken},"busy":{}}}"#,
            json_str(&self.spec.id), json_str(&self.spec.name),
            self.spec.color.as_deref().map(json_str).unwrap_or_else(|| "null".into()),
            self.spec.group.as_deref().map(json_str).unwrap_or_else(|| "null".into()), json_str(&self.profile),
            json_str(&self.env_label(&self.profile)), visible.len(), self.busy || self.applying.is_some()
        )
    }

    /// `git fetch` every repo in parallel, never prompting (SSH remotes: a prompt
    /// would hang forever in an app without a terminal).
    fn fetch_all(&mut self, manual: bool) {
        if self.fetching { return; }
        self.fetching = true;
        self.last_fetch = Some(Instant::now());
        let root = self.root.clone();
        let tx = self.tx.clone();
        let mut dirs: Vec<String> = self.specs.iter().map(|s| s.repo().to_string()).collect();
        dirs.sort();
        dirs.dedup();
        let all_dirs = dirs.clone();
        dirs.retain(|d| root.join(d).join(".git").exists());
        thread::spawn(move || {
            let jobs: Vec<_> = dirs.into_iter().map(|dir| {
                let path = root.join(&dir);
                thread::spawn(move || (dir, git_fetch(&path)))
            }).collect();
            let failed: Vec<String> = jobs.into_iter()
                .filter_map(|j| j.join().ok())
                .filter_map(|(dir, r)| r.err().map(|e| format!("{dir} ({e})")))
                .collect();
            if !failed.is_empty() {
                let _ = tx.send(Event::Note(format!("fetch failed: {}", failed.join("; "))));
            } else if manual {
                let _ = tx.send(Event::Note("fetched all repos".into()));
            }
            let _ = tx.send(Event::Git(all_dirs.iter().map(|d| git_view(&root, d)).collect()));
            let _ = tx.send(Event::Fetched);
        });
    }

    /// Stops everything, waits until the ports are free, then starts the stack again
    /// (with the current env, which start_stack re-applies).
    fn restart_stack(&mut self) {
        self.stop_all();
        let ports: Vec<u16> = self.rows.iter().filter(|r| self.visible(r.spec_idx)).filter_map(|r| r.port)
            .filter(|p| !self.foreign.contains_key(p)).collect();
        let tx = self.tx.clone();
        self.note("restarting stack");
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline && ports.iter().any(|&p| port_open(p)) {
                thread::sleep(Duration::from_millis(300));
            }
            let _ = tx.send(Event::StartStack);
        });
    }

    /// Ids of live servers started under another env than the current one.
    fn stale_ids(&self, up: &[u16]) -> Vec<String> {
        let owned: Vec<String> = self.running.lock().unwrap().iter().map(|r| r.id.clone()).collect();
        self.rows.iter()
            .filter(|r| self.visible(r.spec_idx) && r.started_with != self.profile)
            .map(|r| (r, &self.specs[r.spec_idx].id))
            .filter(|(r, id)| r.port.is_some_and(|p| up.contains(&p)) || owned.contains(id))
            .map(|(_, id)| id.clone())
            .collect()
    }

    /// UI state. Logs: a summary for every service; the full (last LOG_SENT lines)
    /// log only for panes listed in `want` whose rev differs from the UI's copy.
    /// Notes: the last NOTES_SHOWN, or all of them when the UI has the history open.
    fn json(&self, want: &[LogWant], all_notes: bool) -> String {
        let visible: Vec<_> = self.rows.iter().filter(|r| self.visible(r.spec_idx)).collect();
        let up = &self.up;
        let stale = self.stale_ids(up);
        let services: Vec<String> = visible.iter().map(|r| {
            let spec = &self.specs[r.spec_idx];
            // A pinned service doesn't run your working copy: no branch/changes of yours.
            let git = if spec.pinned.is_some() { None } else { self.git.iter().find(|g| g.dir == spec.repo()) };
            let (branch, dirty, ahead, behind, files) = match git {
                Some(g) => {
                    let files: Vec<String> = g.files.iter().map(|(st, path)| {
                        format!(r#"{{"st":{},"path":{}}}"#, json_str(st), json_str(path))
                    }).collect();
                    (g.branch.as_str(), g.dirty, g.ahead, g.behind, files.join(","))
                }
                None => ("", 0, 0, 0, String::new()),
            };
            // Open panes get only the lines they don't have yet, numbered, so the page
            // can append them instead of re-rendering the whole log.
            let log = match want.iter().find(|w| w.id == spec.id) {
                None => String::new(),
                Some(w) => {
                    let start = r.log_total - r.log.len() as u64;
                    let fresh = w.epoch != Some(r.log_epoch) || w.next.is_none_or(|n| n < start);
                    let from = if fresh {
                        r.log_total.saturating_sub(LOG_SENT as u64).max(start)
                    } else {
                        w.next.unwrap_or(0).min(r.log_total)
                    };
                    let lines: Vec<String> = r.log.iter().skip((from - start) as usize).map(|l| json_str(l)).collect();
                    format!(
                        r#","logEpoch":{},"logReset":{fresh},"logFrom":{from},"logTotal":{},"log":[{}]"#,
                        r.log_epoch, r.log_total, lines.join(",")
                    )
                }
            };
            let last_line = r.log.iter().rev().find(|l| !l.trim().is_empty()).map(|l| json_str(l)).unwrap_or_else(|| "null".into());
            let build_error = r.build_error.as_deref().map(json_str).unwrap_or_else(|| "null".into());
            let builds = r.builds.iter().map(|b| format!(
                r#"{{"at":{},"ms":{},"ok":{}}}"#,
                json_str(&b.at),
                b.ms.map(|m| m.to_string()).unwrap_or_else(|| "null".into()),
                b.ok
            )).collect::<Vec<_>>().join(",");
            let listening = self.is_up(r);
            let state = if listening {
                "running"
            } else if r.state == RunState::Starting {
                "starting"
            } else {
                ""
            };
            let state = if state.is_empty() { r.state.label() } else { state.into() };
            let held_by = r.port.filter(|_| state != "starting" && state != "queued").and_then(|p| self.foreign.get(&p));
            let state = if held_by.is_some() { "blocked".into() } else { state };
            let held_by = held_by.map(|w| json_str(w)).unwrap_or_else(|| "null".into());
            let skip = self.skip.contains(&spec.id);
            let pulling = spec.pinned.is_none() && self.pulling.iter().any(|d| d == spec.repo());
            let pinned = match (&spec.pinned, &r.pinned_at) {
                (_, Some(at)) => json_str(at),
                (Some(git_ref), None) => json_str(git_ref),
                _ => "null".into(),
            };
            let only_envs = spec.only_envs.iter().map(|e| json_str(&self.env_label(e))).collect::<Vec<_>>().join(",");
            let in_env = self.in_env(spec);
            let strs = |v: &[String]| v.iter().map(|x| json_str(x)).collect::<Vec<_>>().join(",");
            let log_patterns = format!(r#"{{"error":[{}],"ok":[{}],"noise":[{}]}}"#,
                strs(&spec.log.error), strs(&spec.log.ok), strs(&spec.log.noise));
            let stale_env = if stale.contains(&spec.id) { json_str(&self.env_label(&r.started_with)) } else { "null".into() };
            let stale_config = self.config_stale.contains(&spec.id);
            format!(
                r#"{{"id":{},"port":{},"state":{},"heldBy":{held_by},"staleEnv":{stale_env},"staleConfig":{stale_config},"skip":{skip},"phase":{},"pulling":{pulling},"pinned":{pinned},"onlyEnvs":[{only_envs}],"inEnv":{in_env},"logPatterns":{log_patterns},"branch":{},"dirty":{dirty},"ahead":{ahead},"behind":{behind},"files":[{files}],"rev":{},"lastLine":{last_line},"buildError":{build_error},"buildOk":{},"builds":[{builds}]{log}}}"#,
                json_str(&spec.id),
                r.port.map(|p| p.to_string()).unwrap_or_else(|| "null".into()),
                json_str(&state),
                spec.phase,
                json_str(branch),
                r.log_rev,
                r.build_ok,
            )
        }).collect();
        let skip_notes = if all_notes { 0 } else { self.orch.len().saturating_sub(NOTES_SHOWN) };
        let notes: Vec<String> = self.orch.iter().skip(skip_notes)
            .map(|n| format!(r#"{{"at":{},"text":{}}}"#, json_str(&n.at), json_str(&n.text)))
            .collect();
        let notes_total = self.orch.len();
        let waiting_on = self.waiting_on.iter().map(|s| json_str(s)).collect::<Vec<_>>().join(",");
        let applying = self.applying.as_deref().map(json_str).unwrap_or_else(|| "null".into());
        let envs: Vec<String> = self.spec.env.options.iter().map(|o| format!(
            r#"{{"id":{},"label":{},"danger":{}}}"#, json_str(&o.id), json_str(&o.label), o.danger
        )).collect();
        let restart_note = self.spec.env.restart_note.as_deref().map(json_str).unwrap_or_else(|| "null".into());
        let has_env = self.spec.env.enabled();
        let fetched_ago = self.last_fetch
            .filter(|_| !self.fetching)
            .map(|t| t.elapsed().as_secs().to_string())
            .unwrap_or_else(|| "null".into());
        format!(
            r#"{{"project":{},"projectName":{},"color":{},"hasEnv":{has_env},"root":{},"profile":{},"profileLabel":{},"envs":[{}],"restartNote":{restart_note},"applying":{applying},"busy":{},"fetching":{},"fetchedAgo":{fetched_ago},"waitingOn":[{waiting_on}],"notesTotal":{notes_total},"notes":[{}],"services":[{}]}}"#,
            json_str(&self.spec.id),
            json_str(&self.spec.name),
            self.spec.color.as_deref().map(json_str).unwrap_or_else(|| "null".into()),
            json_str(&self.root.display().to_string()),
            json_str(&self.profile),
            json_str(&self.env_label(&self.profile)),
            envs.join(","),
            if self.busy { "true" } else { "false" },
            if self.fetching { "true" } else { "false" },
            notes.join(","),
            services.join(",")
        )
    }

    fn refresh_git(&self) {
        let root = self.root.clone();
        let tx = self.tx.clone();
        let mut dirs: Vec<String> = self.specs.iter().map(|s| s.repo().to_string()).collect();
        dirs.sort();
        dirs.dedup();
        thread::spawn(move || {
            let views = dirs.iter().map(|d| git_view(&root, d)).collect();
            let _ = tx.send(Event::Git(views));
        });
    }

    /// Optional services only exist when their folder does.
    fn visible(&self, idx: usize) -> bool {
        let spec = &self.specs[idx];
        !spec.optional || self.root.join(&spec.dir).is_dir()
    }

    /// macOS notification, skipped while the window has focus (you see it already).
    fn notify(&self, title: &str, body: &str) {
        if !settings().notifications { return; }
        if self.focused.load(Ordering::Relaxed) && !self.spec.notify.when_focused { return; }
        let project = self.spec.name.clone();
        let title = title.to_string();
        let body = body.chars().take(200).collect::<String>();
        // From the app itself (its icon and name); osascript outside a bundle.
        if notify::send(&title, &project, &body) { return; }
        #[cfg(target_os = "macos")]
        {
            let title = format!("{project} · {title}");
            thread::spawn(move || {
                let _ = Command::new("osascript")
                    .args([
                        "-e", "on run argv",
                        "-e", "display notification (item 2 of argv) with title \"Project Hangar\" subtitle (item 1 of argv)",
                        "-e", "end run",
                        &title, &body,
                    ])
                    .status();
            });
        }
    }

    fn note(&mut self, line: impl Into<String>) {
        self.orch.push_back(Note { at: clock(), text: line.into() });
        while self.orch.len() > LOG_CAP { self.orch.pop_front(); }
    }

    fn drain(&mut self) {
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                Event::Log { id, line, replace } => {
                    let mut alert = None;
                    let (on_fail, on_fix) = (self.spec.notify.build_failed, self.spec.notify.build_fixed);
                    if let Some(row) = self.rows.iter_mut().find(|r| self.specs[r.spec_idx].id == id) {
                        let was_ok = row.builds.back().map(|b| b.ok);
                        if let Some(b) = row.push_log(line, replace) {
                            // Notify on transitions only: broke, or fixed again.
                            alert = match (was_ok, b.ok) {
                                (Some(true) | None, false) if on_fail => Some((
                                    format!("{id} failed to compile"),
                                    row.build_error.clone().unwrap_or_default(),
                                )),
                                (Some(false), true) if on_fix => Some((
                                    format!("{id} compiles again"),
                                    b.ms.map(|ms| format!("{:.1}s", ms as f64 / 1000.0)).unwrap_or_default(),
                                )),
                                _ => None,
                            };
                        }
                        if row.state == RunState::Starting { row.state = RunState::Running; }
                    }
                    if let Some((title, body)) = alert { self.notify(&title, &body); }
                }
                Event::Exit { id, pid, code } => {
                    // By pid: after a restart, the old process's exit must not
                    // forget the new process of the same service.
                    let mut running = self.running.lock().unwrap();
                    running.retain(|r| r.pid != pid);
                    let replaced = running.iter().any(|r| r.id == id);
                    drop(running);
                    if replaced { continue; }
                    self.config_stale.retain(|x| x != &id);
                    if let Some(row) = self.rows.iter_mut().find(|r| self.specs[r.spec_idx].id == id) {
                        row.state = match code {
                            Some(0) | None => RunState::Stopped,
                            Some(c) => RunState::Failed(c),
                        };
                    }
                }
                Event::Note(s) => self.note(s),
                Event::Notify { title, body } => self.notify(&title, &body),
                Event::StartOne(id) => {
                    if let Some(i) = self.rows.iter().position(|r| self.specs[r.spec_idx].id == id) {
                        self.start_one(i);
                    }
                }
                Event::Busy(b) => self.busy = b,
                Event::Git(g) => self.git = g,
                Event::Applied { profile, result } => {
                    self.applying = None;
                    let label = self.env_label(&profile);
                    match result {
                        Ok(()) => {
                            let same = profile == self.profile;
                            self.profile = profile;
                            self.note(if !same {
                                format!("env → {label}")
                            } else if self.skip.is_empty() {
                                format!("{label} re-applied")
                            } else {
                                format!("{label} re-applied, leaving out: {}", self.skip.join(", "))
                            });
                        }
                        Err(e) => {
                            let now = self.env_label(&self.profile);
                            self.note(format!("switching to {label} failed, still {now}: {e}"));
                        }
                    }
                }
                Event::Fetched => self.fetching = false,
                Event::StartStack => self.start_stack(),
                Event::Spawned { id } => {
                    if let Some(row) = self.rows.iter_mut().find(|r| self.specs[r.spec_idx].id == id) {
                        row.state = RunState::Starting;
                        row.port = self.specs[row.spec_idx].port;
                        row.clear_log();
                    }
                    self.mark_started(&id);
                }
                Event::Waiting(ids) => self.waiting_on = ids,
                Event::Pulled(dir) => self.pulling.retain(|d| d != &dir),
                Event::Pinned { id, at } => {
                    if let Some(row) = self.rows.iter_mut().find(|r| self.specs[r.spec_idx].id == id) { row.pinned_at = Some(at); }
                }
            }
        }
    }

    fn start_one(&mut self, idx: usize) {
        let spec = self.specs[idx].clone();
        let port = spec.port;
        if self.running.lock().unwrap().iter().any(|r| r.id == spec.id) { return; }
        if let Some(p) = port.filter(|p| port_open(*p)) {
            if let Some(who) = self.claim().holder(p) {
                self.note(format!("{} not started: :{p} is held by {who}", spec.id));
            }
            return;
        }
        let profile = self.profile.clone();
        if let Some(row) = self.rows.iter_mut().find(|r| r.spec_idx == idx) {
            row.state = RunState::Starting;
            row.port = port;
            row.clear_log();
            row.started_with = profile;
        }
        self.mark_started(&spec.id);
        // In the background: a pinned checkout may need a fetch first.
        let (launch, tx, running) = (self.launch(), self.tx.clone(), self.running.clone());
        thread::spawn(move || {
            if let Err(e) = ensure_and_spawn(&launch, &spec, &tx, &running) {
                let _ = tx.send(Event::Note(format!("{} failed to start: {e}", spec.id)));
                let _ = tx.send(Event::Exit { id: spec.id.clone(), pid: 0, code: Some(1) });
            }
        });
    }

    fn launch(&self) -> Launch {
        Launch { root: self.root.clone(), workspace: self.workspace.clone(), project: self.spec.id.clone() }
    }

    /// Up: its port answers (last probe), or — no port — a process we started for it lives.
    fn is_up(&self, r: &SvcUi) -> bool {
        match r.port {
            Some(p) => self.up.contains(&p),
            None => self.running.lock().unwrap().iter().any(|x| x.id == self.specs[r.spec_idx].id),
        }
    }

    /// Folders a foreign process must run in for Stop to touch it: the project
    /// and its pinned checkouts.
    fn stop_roots(&self) -> Vec<PathBuf> {
        let pinned = self.specs.iter().filter(|s| s.pinned.is_some())
            .map(|s| pinned_checkout(&self.workspace, &self.spec.id, &s.id));
        std::iter::once(self.root.clone()).chain(pinned).collect()
    }

    fn claim(&self) -> Claim {
        let spawned = self.running.lock().unwrap().iter()
            .map(|r| (self.rows.iter().find(|row| self.specs[row.spec_idx].id == r.id).and_then(|row| row.port), r.pid))
            .collect();
        Claim { roots: self.stop_roots(), spawned }
    }

    /// Part of Start stack with the current env (onlyEnvs)?
    fn in_env(&self, spec: &ServiceSpec) -> bool {
        spec.only_envs.is_empty() || spec.only_envs.contains(&self.profile)
    }

    /// Stops one service (gently), waits for its port to free up, starts it again.
    fn restart_one(&mut self, id: &str) {
        let Some(row) = self.rows.iter().find(|r| self.specs[r.spec_idx].id == id) else { return };
        let port = row.port;
        let owned: Vec<u32> = self.running.lock().unwrap().iter().filter(|r| r.id == id).map(|r| r.pid).collect();
        let roots = self.stop_roots();
        let (tx, id) = (self.tx.clone(), id.to_string());
        self.note(format!("restarting {id}"));
        thread::spawn(move || {
            stop_processes(&owned, &port.into_iter().collect::<Vec<_>>(), &roots, &tx);
            let deadline = Instant::now() + Duration::from_secs(10);
            while port.is_some_and(port_open) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(200));
            }
            let _ = tx.send(Event::StartOne(id));
        });
    }

    fn stop_id(&mut self, id: &str) {
        let owned: Vec<u32> = self.running.lock().unwrap().iter().filter(|r| r.id == id).map(|r| r.pid).collect();
        let ports: Vec<u16> = self.rows.iter().filter(|r| self.specs[r.spec_idx].id == id).filter_map(|r| r.port).collect();
        let (tx, roots) = (self.tx.clone(), self.stop_roots());
        self.note(format!("stopping {id}"));
        thread::spawn(move || stop_processes(&owned, &ports, &roots, &tx));
    }

    fn stop_all(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.busy = false;
        self.waiting_on.clear();
        for row in &mut self.rows {
            if matches!(row.state, RunState::Queued | RunState::Starting | RunState::Running) {
                row.state = RunState::Stopped;
            }
        }
        let pids: Vec<u32> = self.running.lock().unwrap().iter().map(|r| r.pid).collect();
        let ports: Vec<u16> = self.rows.iter().filter(|r| self.visible(r.spec_idx)).filter_map(|r| r.port).collect();
        let (tx, roots) = (self.tx.clone(), self.stop_roots());
        // busy was cleared above; no Busy(false) from here, it could land after a
        // restart already marked the new start as busy.
        thread::spawn(move || stop_processes(&pids, &ports, &roots, &tx));
        self.note("stopping every server");
    }

    /// Services that would die on quit: ones we spawned, plus anything listening on a stack port.
    fn live_ids(&self) -> Vec<String> {
        let owned: Vec<String> = self.running.lock().unwrap().iter().map(|r| r.id.clone()).collect();
        let rows: Vec<&SvcUi> = self.rows.iter().filter(|r| self.visible(r.spec_idx)).collect();
        let claim = self.claim();
        let mut up = probe_ports(&rows.iter().filter_map(|r| r.port).collect::<Vec<_>>());
        up.retain(|&p| claim.holder(p).is_none());
        rows.iter()
            .map(|r| &self.specs[r.spec_idx].id)
            .filter(|id| owned.contains(id))
            .chain(rows.iter().filter(|r| r.port.is_some_and(|p| up.contains(&p))).map(|r| &self.specs[r.spec_idx].id))
            .fold(Vec::new(), |mut acc, id| {
                if !acc.contains(id) { acc.push(id.clone()); }
                acc
            })
    }

    /// Blocking version of stop_all, for quitting: returns only after every kill ran,
    /// so the process can exit right after without orphaning the dev servers.
    fn shutdown(&mut self) {
        if self.shut { return; }
        self.shut = true;
        self.generation.fetch_add(1, Ordering::SeqCst);
        let pids: Vec<u32> = self.running.lock().unwrap().iter().map(|r| r.pid).collect();
        let ports: Vec<u16> = self.rows.iter().filter(|r| self.visible(r.spec_idx)).filter_map(|r| r.port).collect();
        stop_processes(&pids, &ports, &self.stop_roots(), &self.tx);
    }

    fn start_stack(&mut self) {
        if self.busy || self.applying.is_some() { return; }
        let my_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.busy = true;
        let root = self.root.clone();
        let launch = self.launch();
        let profile = self.profile.clone();
        let env_cfg = self.spec.env.clone();
        let profile_label = self.env_label(&profile);
        let ready_timeout = self.ready_timeout;
        let tx = self.tx.clone();
        let running = self.running.clone();
        let generation = self.generation.clone();
        let skip = self.skip.clone();
        let notify_ready = self.spec.notify.stack_ready;
        let plan: Vec<(ServiceSpec, Option<u16>)> = self.rows.iter()
            .filter(|r| self.visible(r.spec_idx) && !self.skip.contains(&self.specs[r.spec_idx].id) && self.in_env(&self.specs[r.spec_idx]))
            .map(|r| (self.specs[r.spec_idx].clone(), r.port)).collect();
        if !self.skip.is_empty() {
            let skipped = self.skip.join(", ");
            self.note(format!("start stack skips {skipped}"));
        }
        let claim = self.claim();
        let mut up = probe_ports(&plan.iter().filter_map(|(_, p)| *p).collect::<Vec<_>>());
        up.retain(|&p| claim.holder(p).is_none());
        let listening = |port: &Option<u16>| port.is_some_and(|p| up.contains(&p));
        let first_phase = plan.iter().map(|(s, _)| s.phase).min().unwrap_or(1);
        for (spec, port) in &plan {
            let later = spec.phase > first_phase;
            if let Some(row) = self.rows.iter_mut().find(|r| self.specs[r.spec_idx].id == spec.id) {
                row.state = if later && !listening(port) { RunState::Queued } else { RunState::Starting };
                row.clear_log();
                // Ones already listening are reused as they are, with their old env.
                if !listening(port) { row.started_with = profile.clone(); }
            }
        }
        thread::spawn(move || {
            let stopped = || generation.load(Ordering::SeqCst) != my_gen;
            if stopped() { return; }
            if let Err(e) = apply_env(&env_cfg, &root, &profile, &skip, &tx) {
                let _ = tx.send(Event::Note(format!("pointing at {profile_label} failed: {e}")));
                if !stopped() { let _ = tx.send(Event::Busy(false)); }
                return;
            }
            let _ = tx.send(Event::Note(format!("env {profile_label}")));
            // Phases from stack.json: the remotes, then the app that consumes
            // them, then the shell host.
            let mut not_ready: Vec<String> = Vec::new();
            let start_and_wait = |batch: &[&(ServiceSpec, Option<u16>)], not_ready: &mut Vec<String>| {
                let mut wave = Vec::new();
                for (spec, port) in batch.iter().copied() {
                    if stopped() { return; }
                    if let Some(p) = port.filter(|p| port_open(*p)) {
                        match claim.holder(p) {
                            None => {
                                let _ = tx.send(Event::Note(format!("{} already on :{p}", spec.id)));
                                wave.push((spec, 0));
                            }
                            Some(who) => {
                                let _ = tx.send(Event::Note(format!("{} not started: :{p} is held by {who}", spec.id)));
                                let _ = tx.send(Event::Exit { id: spec.id.clone(), pid: 0, code: Some(0) });
                                not_ready.push(spec.id.clone());
                            }
                        }
                        continue;
                    }
                    match ensure_and_spawn(&launch, spec, &tx, &running) {
                        Ok(pid) => wave.push((spec, pid)),
                        Err(e) => {
                            let _ = tx.send(Event::Note(format!("{}: {e}", spec.id)));
                            not_ready.push(spec.id.clone());
                        }
                    }
                }
                let mut remaining: Vec<String> = wave.iter().map(|(s, _)| s.id.clone()).collect();
                let _ = tx.send(Event::Waiting(remaining.clone()));
                for (spec, pid) in wave {
                    if stopped() { return; }
                    let timeout = spec.ready_timeout_sec.map(Duration::from_secs).unwrap_or(ready_timeout);
                    if !wait_ready(spec, pid, timeout, &tx, &stopped, &running) && !stopped() {
                        not_ready.push(spec.id.clone());
                    }
                    remaining.retain(|id| id != &spec.id);
                    let _ = tx.send(Event::Waiting(remaining.clone()));
                }
            };

            let mut phases: Vec<u8> = plan.iter().map(|(s, _)| s.phase).collect();
            phases.sort_unstable();
            phases.dedup();
            for phase in phases {
                if stopped() { break; }
                let step: Vec<_> = plan.iter().filter(|(s, _)| s.phase == phase).collect();
                if !not_ready.is_empty() {
                    let names: Vec<&str> = step.iter().map(|(s, _)| s.id.as_str()).collect();
                    let _ = tx.send(Event::Note(format!(
                        "starting {} anyway — not ready: {}",
                        names.join(", "),
                        not_ready.join(", ")
                    )));
                }
                start_and_wait(&step, &mut not_ready);
            }
            if !stopped() {
                let _ = tx.send(Event::Note(if not_ready.is_empty() {
                    "stack is up".into()
                } else {
                    format!("stack is up with problems: {}", not_ready.join(", "))
                }));
                if notify_ready { let _ = tx.send(Event::Notify {
                    title: if not_ready.is_empty() { "Stack is up".into() } else { "Stack is up with problems".into() },
                    body: if not_ready.is_empty() { "Every service answers.".into() } else { not_ready.join(", ") },
                }); }
                let _ = tx.send(Event::Busy(false));
            }
        });
    }

}

/// Patch of one file vs HEAD (or the whole file when untracked). `repo` is None
/// when the request named a folder that isn't part of the stack.
fn diff_json(repo: Option<&Path>, file: &str) -> String {
    let Some(repo) = repo else { return r#"{"patch":""}"#.into() };
    if file.is_empty() || file.contains('\0') {
        return r#"{"patch":""}"#.into();
    }
    {
        let repo = repo.to_path_buf();
        let mut patch = git_out(&repo, &["diff", "HEAD", "--no-ext-diff", "--", file]).unwrap_or_default();
        if patch.trim().is_empty() {
            if let Some(porcelain) = git_out(&repo, &["status", "--porcelain", "--", file]) {
                if parse_porcelain(&porcelain).iter().any(|(st, path)| st == "??" && path == file) {
                    patch = untracked_patch(&repo, file);
                }
            }
        }
        const CAP: usize = 140_000;
        if patch.len() > CAP {
            patch.truncate(CAP);
            patch.push_str("\n… diff truncated\n");
        }
        format!(r#"{{"patch":{}}}"#, json_str(&patch))
    }
}

impl Panel {
    /// `id` is the service; `from_repo`: `file` is relative to its git repo (diffs)
    /// rather than to the folder it runs in (logs).
    fn open_in_ide(&mut self, id: &str, file: &str, line: &str, col: &str, from_repo: bool) {
        // Logs name files relative to where the service runs (maybe its pinned
        // checkout); diffs relative to its repo.
        let base = self.specs.iter().find(|s| s.id == id).map(|s| {
            if from_repo { self.root.join(s.repo()) } else { service_cwd(&self.root, &self.workspace, &self.spec.id, s) }
        });
        let pins = self.workspace.join(STATE_DIR);
        let path = match resolve_source(base.as_deref(), &[&self.root, &pins], file) {
            Ok(p) => p,
            Err(e) => { self.note(e); return; }
        };
        open_in_editor(&path, line.parse().unwrap_or(0), col.parse().unwrap_or(1));
    }

    /// `git pull --ff-only` in the repo of service `id`.
    fn pull(&mut self, id: &str) {
        let Some(dir) = self.specs.iter().find(|s| s.id == id).map(|s| s.repo().to_string()) else { return };
        if self.pulling.iter().any(|d| *d == dir) { return; }
        self.pulling.push(dir.clone());
        let mut all_dirs: Vec<String> = self.specs.iter().map(|s| s.repo().to_string()).collect();
        all_dirs.sort();
        all_dirs.dedup();
        let root = self.root.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::Note(format!("{dir}: {}", git_pull(&root.join(&dir)))));
            let _ = tx.send(Event::Git(all_dirs.iter().map(|d| git_view(&root, d)).collect()));
            let _ = tx.send(Event::Pulled(dir));
        });
    }
}

/// Folder of the read-only checkout a pinned service runs from.
fn pinned_checkout(workspace: &Path, project: &str, service: &str) -> PathBuf {
    workspace.join(STATE_DIR).join("worktrees").join(format!("{project}-{service}"))
}

/// What makes a listener on one of a project's ports "ours": it was spawned by
/// the app for this project, or it runs inside the project's folders. Two
/// projects can use the same port; only the one actually serving it is up.
struct Claim {
    roots: Vec<PathBuf>,
    /// (port, pid) of the processes the app started for this project.
    spawned: Vec<(Option<u16>, u32)>,
}

impl Claim {
    /// Who holds an answering `port`, when it isn't this project. None: ours (or
    /// there is no way to tell, e.g. another user's process).
    fn holder(&self, port: u16) -> Option<String> {
        let pids: Vec<u32> = self.spawned.iter().map(|&(_, pid)| pid).collect();
        let roots: Vec<PathBuf> = self.roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
        let mut other = None;
        for l in proc::listeners(port) {
            if proc::belongs_to(l.pid, &pids) { return None; }
            let cwd = proc::cwd_of(l.pid).and_then(|c| c.canonicalize().ok()).filter(|c| c.parent().is_some());
            match cwd {
                Some(c) if roots.iter().any(|r| c.starts_with(r)) => return None,
                // No telling where it runs (a container runtime, say): ours if
                // we have a live process meant to serve this port.
                None if self.spawned.iter().any(|&(p, _)| p == Some(port)) => return None,
                c => {
                    let folder = c.and_then(|c| c.file_name().map(|n| n.to_string_lossy().into_owned()));
                    other = Some(match folder {
                        Some(f) => format!("{} in {f} (pid {})", l.command, l.pid),
                        None => format!("{} (pid {})", l.command, l.pid),
                    });
                }
            }
        }
        other
    }
}

/// Where a service's command runs: its folder in your working copy, or in its
/// pinned checkout.
fn service_cwd(root: &Path, workspace: &Path, project: &str, spec: &ServiceSpec) -> PathBuf {
    match spec.pinned {
        Some(_) => pinned_checkout(workspace, project, &spec.id).join(&spec.dir),
        None => root.join(&spec.dir),
    }
}

/// Brings a pinned checkout to `git_ref` (a `git worktree` of the service's repo,
/// detached, created on first use). Fetches first; offline, it keeps the last
/// fetched commit. Returns the short commit it now sits on.
fn prepare_pinned(repo: &Path, checkout: &Path, git_ref: &str, tx: &Sender<Event>, id: &str) -> Result<String, String> {
    if let Err(e) = git_fetch(repo) {
        let _ = tx.send(Event::Note(format!("{id}: fetch failed ({e}), using the last fetched {git_ref}")));
    }
    let git = |dir: &Path, args: &[&str]| -> Result<String, String> {
        let out = proc::command("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
        if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()) }
        else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
    };
    if !checkout.join(".git").exists() {
        if let Some(parent) = checkout.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
        let _ = git(repo, &["worktree", "prune"]);
        let _ = tx.send(Event::Note(format!("{id}: creating its pinned checkout of {git_ref}")));
        git(repo, &["worktree", "add", "--detach", &checkout.to_string_lossy(), git_ref])?;
    } else {
        // Nobody edits this copy: force it to the ref (build outputs stay, so it's quick).
        git(checkout, &["checkout", "--detach", "--force", git_ref])?;
    }
    git(checkout, &["rev-parse", "--short", "HEAD"])
}

/// A file named in a log or a diff, as a path we may open: relative to the
/// service's repo (`src/app/x.ts`) or absolute (webpack prints those). Either way
/// it must be an existing file inside the stack root.
fn resolve_source(base: Option<&Path>, allowed: &[&Path], file: &str) -> Result<PathBuf, String> {
    if file.is_empty() || file.contains('\0') {
        return Err("no file to open".into());
    }
    let candidate = if file.starts_with('/') {
        PathBuf::from(file)
    } else {
        let Some(base) = base else { return Err("unknown service".into()) };
        base.join(file.trim_start_matches("./"))
    };
    let real = candidate.canonicalize().map_err(|_| format!("no such file {file}"))?;
    let inside = allowed.iter().filter_map(|a| a.canonicalize().ok()).any(|a| real.starts_with(a));
    if !inside {
        return Err(format!("{file} is outside the stack, not opened"));
    }
    if !real.is_file() { return Err(format!("not a file: {file}")); }
    Ok(real)
}

fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The folder holding project-hangar.json: $HANGAR_WORKSPACE, or found walking up
/// from the current directory / the app bundle.
fn find_workspace() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("HANGAR_WORKSPACE") {
        let p = PathBuf::from(p);
        if has_workspace(&p) { return Some(p); }
    }
    let mut starts = Vec::new();
    if let Ok(cwd) = std::env::current_dir() { starts.push(cwd); }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() { starts.push(dir.to_path_buf()); }
    }
    for start in starts {
        let mut cur = start;
        for _ in 0..10 {
            if has_workspace(&cur) { return Some(cur); }
            if !cur.pop() { break; }
        }
    }
    None
}

/// No workspace anywhere (a fresh install): start an empty one in Application
/// Support, filled from the import sheet.
fn default_workspace() -> Option<PathBuf> {
    let dir = platform::data_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let file = dir.join(WORKSPACE_FILE);
    if !file.exists() { std::fs::write(&file, "{\n  \"projects\": []\n}\n").ok()?; }
    Some(dir)
}

fn has_workspace(dir: &Path) -> bool {
    dir.join(WORKSPACE_FILE).is_file()
}

/// One service id per line; written by the panel, lives next to .local-env-profile.
#[cfg(test)]
const SKIP_FILE: &str = ".local-stack-skip";

/// Where a project's "not in Start stack" list lives.
fn skip_path_for(spec: &ProjectSpec, root: &Path, workspace: &Path) -> PathBuf {
    match &spec.skip_file {
        Some(f) => root.join(f),
        None => workspace.join(STATE_DIR).join(format!("{}.skip", spec.id)),
    }
}

fn new_row(spec_idx: usize, s: &ServiceSpec, env: &str) -> SvcUi {
    SvcUi {
        spec_idx,
        state: RunState::Stopped,
        port: s.port,
        patterns: s.log.clone(),
        log: VecDeque::new(),
        pinned_at: None,
        log_rev: 0,
        log_total: 0,
        log_epoch: 0,
        build_error: None,
        build_ok: false,
        builds: VecDeque::new(),
        build_open: false,
        build_pending_ms: None,
        started_with: env.to_string(),
    }
}

fn read_skip(path: &Path, specs: &[ServiceSpec]) -> Vec<String> {
    let known: Vec<String> = specs.iter().map(|s| s.id.clone()).collect();
    std::fs::read_to_string(path).unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && known.iter().any(|k| k == l))
        .map(String::from)
        .collect()
}

/// The env a project is pointed at right now: the script's profile file, or the
/// option whose values the .env file holds ("custom" when none matches).
fn current_env(env: &EnvConfig, root: &Path) -> String {
    // No env options: the project has no environments ("").
    let first = env.options.first().map(|o| o.id.clone()).unwrap_or_default();
    if let Some(f) = &env.profile_file {
        let raw = std::fs::read_to_string(root.join(f)).unwrap_or_default();
        let id = raw.trim().to_lowercase();
        return if env.has(&id) { id } else { first };
    }
    if let Some(d) = &env.dotenv {
        let vars = read_dotenv(&root.join(&d.file));
        for o in &env.options {
            let want = &d.values[&o.id];
            if want.iter().all(|(k, v)| vars.get(k) == Some(v)) { return o.id.clone(); }
        }
        return "custom".into();
    }
    first
}

fn read_dotenv(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| {
        let l = l.trim();
        if l.starts_with('#') { return None; }
        let (k, v) = l.split_once('=')?;
        Some((k.trim().to_string(), v.trim().trim_matches('"').trim_matches('\'').to_string()))
    }).collect()
}

/// Sets KEY=value lines in a .env file (existing keys in place, new ones appended);
/// leaves every other line alone and writes only when something changed.
fn write_dotenv(path: &Path, values: &HashMap<String, String>) -> Result<(), String> {
    let old = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<String> = old.lines().map(String::from).collect();
    let mut keys: Vec<&String> = values.keys().collect();
    keys.sort();
    for k in keys {
        let line = format!("{k}={}", values[k]);
        let at = lines.iter().position(|l| {
            let t = l.trim_start();
            !t.starts_with('#') && t.split_once('=').is_some_and(|(lk, _)| lk.trim() == k)
        });
        match at {
            Some(i) => lines[i] = line,
            None => lines.push(line),
        }
    }
    let mut new = lines.join("\n");
    if !new.is_empty() { new.push('\n'); }
    if new != old {
        std::fs::write(path, new).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// Points the project at `env_id`: runs its script (lines starting "warning:" go
/// to the notes) or writes its .env values.
fn apply_env(env: &EnvConfig, root: &Path, env_id: &str, skip: &[String], tx: &Sender<Event>) -> Result<(), String> {
    if let Some(d) = &env.dotenv {
        let values = d.values.get(env_id).ok_or_else(|| format!("no values for {env_id}"))?;
        return write_dotenv(&root.join(&d.file), values);
    }
    let Some(script) = &env.script else { return Ok(()) };
    let mut cmd = platform::script_command(&root.join(script));
    cmd.arg(env_id).current_dir(root);
    // "Not in Start stack" services, for scripts that point consumers elsewhere.
    if let Some(var) = &env.skip_env_var { cmd.env(var, skip.join(",")); }
    let out = cmd.output().map_err(|e| e.to_string())?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() { return Err(stderr.trim().to_string()); }
    for w in stderr.lines().filter(|l| l.starts_with("warning:")) {
        let _ = tx.send(Event::Note(format!("env {w}")));
    }
    Ok(())
}

/// Everything a stack start needs to launch one service.
#[derive(Clone)]
struct Launch {
    root: PathBuf,
    workspace: PathBuf,
    project: String,
}

fn ensure_and_spawn(l: &Launch, spec: &ServiceSpec, tx: &Sender<Event>, running: &Arc<Mutex<Vec<Running>>>) -> Result<u32, String> {
    let port = spec.port;
    if let Some(git_ref) = &spec.pinned {
        let checkout = pinned_checkout(&l.workspace, &l.project, &spec.id);
        let sha = prepare_pinned(&l.root.join(spec.repo()), &checkout, git_ref, tx, &spec.id)?;
        let _ = tx.send(Event::Pinned { id: spec.id.clone(), at: format!("{git_ref} @ {sha}") });
    }
    let cwd = service_cwd(&l.root, &l.workspace, &l.project, spec);
    if spec.npm_ci_if_missing && !cwd.join("node_modules").is_dir() {
        let _ = tx.send(Event::Note(format!("npm ci in {}", spec.dir)));
        let ci = proc::shell("npm ci --ignore-scripts --no-audit --no-fund")
            .current_dir(&cwd)
            .output()
            .map_err(|e| e.to_string())?;
        if !ci.status.success() {
            return Err(String::from_utf8_lossy(&ci.stderr).trim().to_string());
        }
    }
    let pid = spawn_npm(&cwd, spec, &spec.command(), tx.clone(), running.clone()).map_err(|e| e.to_string())?;
    let _ = tx.send(Event::Spawned { id: spec.id.clone() });
    let on = port.map(|p| format!(" :{p}")).unwrap_or_default();
    let _ = tx.send(Event::Note(format!("started {}{on} pid {pid}", spec.id)));
    Ok(pid)
}

fn spawn_npm(cwd: &Path, spec: &ServiceSpec, cmd: &str, tx: Sender<Event>, running: Arc<Mutex<Vec<Running>>>) -> std::io::Result<u32> {
    let proc::PtyChild { pid, output, wait } = proc::spawn_in_pty(cwd, cmd, 160, 40)?;
    let id = spec.id.clone();
    running.lock().unwrap().push(Running { id: id.clone(), pid, build_failed: None, ready_seen: false });
    let (tx_log, id_out, run_out) = (tx.clone(), id.clone(), running.clone());
    let (patterns, ready_log) = (spec.log.clone(), spec.ready_log.clone());
    thread::spawn(move || pump_log(output, tx_log, id_out, pid, run_out, patterns, ready_log));
    thread::spawn(move || {
        let code = wait();
        let _ = tx.send(Event::Exit { id, pid, code });
    });
    Ok(pid)
}

/// Stops dev servers: the process groups we spawned, plus node processes that
/// listen on the given ports without being ours (e.g. started from a terminal).
/// SIGTERM first, SIGKILL after proc::GRACE. Anything else on those ports is
/// reported, never killed. Blocks until done.
fn stop_processes(owned: &[u32], ports: &[u16], roots: &[PathBuf], tx: &Sender<Event>) {
    let mut targets: Vec<proc::Target> = owned.iter().map(|&p| proc::Target::Group(p)).collect();
    let roots: Vec<PathBuf> = roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
    for &port in ports {
        for l in proc::listeners(port) {
            if proc::belongs_to(l.pid, owned) { continue; }
            // Started outside the app (a terminal, a script): stop it only if it runs
            // inside this project — whatever its stack is.
            let inside = proc::cwd_of(l.pid).and_then(|c| c.canonicalize().ok()).is_some_and(|c| roots.iter().any(|r| c.starts_with(r)));
            if inside {
                targets.push(proc::Target::Pid(l.pid));
            } else {
                let _ = tx.send(Event::Note(format!(":{port} is held by {} (pid {}), outside this project — left running", l.command, l.pid)));
            }
        }
    }
    targets.dedup();
    proc::terminate(&targets, proc::GRACE);
}

fn pump_log(mut src: impl std::io::Read, tx: Sender<Event>, id: String, pid: u32, running: Arc<Mutex<Vec<Running>>>,
            patterns: LogPatterns, ready_log: Option<String>) {
    let ready_log = ready_log.map(|r| r.to_lowercase());
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    let mut cr = false;
    loop {
        let n = match src.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &chunk[..n] {
            if b == b'\n' || b == b'\r' {
                if !buf.is_empty() {
                    if let Ok(text) = String::from_utf8(std::mem::take(&mut buf)) {
                        let line = strip_ansi(&text);
                        if !line.trim().is_empty() {
                            let outcome = build_outcome(&line, &patterns);
                            let ready = ready_log.as_deref().is_some_and(|r| line.to_lowercase().contains(r));
                            if outcome.is_some() || ready {
                                if let Some(r) = running.lock().unwrap().iter_mut().find(|r| r.pid == pid) {
                                    // First error line wins until the next successful compile.
                                    match outcome {
                                        Some(Ok(())) => r.build_failed = None,
                                        Some(Err(e)) => { r.build_failed.get_or_insert(e); }
                                        None => {}
                                    }
                                    if ready { r.ready_seen = true; }
                                }
                            }
                            let _ = tx.send(Event::Log { id: id.clone(), line, replace: cr });
                        }
                    }
                    buf.clear();
                }
                cr = b == b'\r';
            } else {
                buf.push(b);
            }
        }
    }
}

/// Waits until a service is ready: its port answers `ready` (or just accepts
/// connections), and/or its log showed `readyLog`. With neither, a process that
/// stays alive for a moment counts. `pid` is the process we spawned (0 = already
/// running, not ours): if it exits or its compile fails, give up right away
/// instead of burning the whole timeout.
#[allow(clippy::too_many_arguments)]
fn wait_ready(spec: &ServiceSpec, pid: u32, timeout: Duration, tx: &Sender<Event>, stopped: &dyn Fn() -> bool, running: &Arc<Mutex<Vec<Running>>>) -> bool {
    let id = &spec.id;
    let on = spec.port.map(|p| format!(" on :{p}")).unwrap_or_default();
    let _ = tx.send(Event::Note(format!("waiting {id}{on}")));
    let deadline = Instant::now() + timeout;
    let started = Instant::now();
    while Instant::now() < deadline {
        if stopped() { return false; }
        let mine = (pid != 0).then(|| running.lock().unwrap().iter().find(|r| r.pid == pid).map(|r| (r.build_failed.clone(), r.ready_seen)));
        let port_ok = match (spec.port, &spec.ready) {
            (Some(p), Some(path)) => port_open(p) && http_ok(p, path),
            (Some(p), None) => port_open(p),
            (None, _) => true,
        };
        let log_ok = match (&spec.ready_log, &mine) {
            (None, _) => true,
            (Some(_), Some(Some((_, seen)))) => *seen,
            (Some(_), _) => false, // not ours: we can't read its log
        };
        let alive_long_enough = spec.port.is_some() || spec.ready_log.is_some() || started.elapsed() > Duration::from_secs(2);
        if port_ok && log_ok && alive_long_enough {
            let _ = tx.send(Event::Note(format!("{id} ready")));
            return true;
        }
        match mine {
            Some(None) => {
                let _ = tx.send(Event::Note(format!("{id} exited before it was ready — see its trace")));
                return false;
            }
            // The dev server stays up but serves 404 until the code is fixed:
            // waiting the full timeout would only hold back the services after it.
            Some(Some((Some(err), _))) => {
                let _ = tx.send(Event::Note(format!("{id} failed to compile: {err}")));
                return false;
            }
            _ => {}
        }
        thread::sleep(Duration::from_millis(if spec.port.is_some() { 2000 } else { 500 }));
    }
    let _ = tx.send(Event::Note(format!("{id} not ready{on} after {}s", timeout.as_secs())));
    false
}

fn port_open(port: u16) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
    let addrs = [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ];
    addrs.into_iter().any(|addr| {
        TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
    })
}

fn probe_ports(ports: &[u16]) -> Vec<u16> {
    let (tx, rx) = mpsc::channel();
    for port in ports.iter().copied() {
        let tx = tx.clone();
        thread::spawn(move || {
            if port_open(port) { let _ = tx.send(port); }
        });
    }
    drop(tx);
    rx.iter().collect()
}

fn http_ok(port: u16, path: &str) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let addrs = [
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
    ];
    let mut stream = None;
    for addr in addrs {
        if let Ok(s) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
            stream = Some(s);
            break;
        }
    }
    let Some(mut stream) = stream else { return false };
    stream.set_read_timeout(Some(Duration::from_secs(4))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() { return false; }
    let mut buf = [0u8; 32];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => {
            let s = String::from_utf8_lossy(&buf[..n]);
            s.contains("200") || s.contains("304")
        }
        _ => false,
    }
}

fn alert(title: &str, message: &str) {
    platform::alert(title, message);
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() { break; }
                }
            }
            continue;
        }
        if c.is_control() { continue; }
        out.push(c);
    }
    out
}


/// `git fetch --prune` that can never block on input: no terminal prompts, SSH in
/// batch mode with a connect timeout (remotes are SSH; an app has no tty to ask on).
/// `git -C repo` for commands that talk to a remote: never prompts, and gives up
/// on a connection that hangs.
fn git_network(repo: &Path) -> std::process::Command {
    let mut cmd = proc::command("git");
    cmd.arg("-C").arg(repo).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=10 -o ServerAliveCountMax=3");
    }
    cmd
}

/// Fast-forwards the current branch. Uncommitted changes are stashed first and
/// put back afterwards; the line returned is what the activity note shows.
fn git_pull(repo: &Path) -> String {
    // Asked of the repository, not read from git's messages: those change between versions.
    let has = |args: &[&str]| git_out(repo, args).is_some_and(|o| !o.trim().is_empty());
    let dirty = has(&["status", "--porcelain", "--untracked-files=no"]);
    let out = match git_network(repo).args(["pull", "--ff-only", "--autostash"]).output() {
        Ok(o) => o,
        Err(e) => return format!("pull failed: {e}"),
    };
    if !out.status.success() { return format!("pull refused: {}", pull_error(&String::from_utf8_lossy(&out.stderr))); }
    // git still exits 0 when putting the changes back conflicts.
    if has(&["ls-files", "--unmerged"]) {
        return "pulled, but your changes conflict with it: resolve the marked files (they are also kept in git stash)".into();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout.lines().last().unwrap_or("pull done");
    // Only say so when there was something to pull, hence something was stashed.
    if dirty && !stdout.starts_with("Already up to date") {
        format!("{line} (your changes were stashed and put back)")
    } else {
        line.to_string()
    }
}

/// Why git refused a pull, in one line. Its last stderr line is often just
/// "Aborting"; the reason, and the files in the way, come before it.
fn pull_error(stderr: &str) -> String {
    let files: Vec<&str> = stderr.lines().filter(|l| l.starts_with('\t')).map(str::trim).collect();
    if !files.is_empty() {
        let kind = if stderr.contains("untracked") { "untracked files" } else { "local changes" };
        let more = files.len().saturating_sub(5);
        let tail = if more > 0 { format!(" (+{more} more)") } else { String::new() };
        return format!("your {kind} would be overwritten: {}{tail}. Commit or stash them first", files[..files.len() - more].join(", "));
    }
    let line = stderr.lines().map(str::trim)
        .find(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .or_else(|| stderr.lines().map(str::trim).find(|l| !l.is_empty()));
    line.unwrap_or("git pull failed").to_string()
}

fn git_fetch(repo: &Path) -> Result<(), String> {
    let out = git_network(repo).args(["fetch", "--prune", "--quiet"]).output().map_err(|e| e.to_string())?;
    if out.status.success() { return Ok(()); }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(err.lines().find(|l| !l.trim().is_empty()).unwrap_or("git fetch failed").trim().to_string())
}

/// Local and remote branches of a repo, newest commit first.
fn list_branches(repo: &Path) -> (String, Vec<(String, bool)>) {
    let current = git_out(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let raw = git_out(repo, &["for-each-ref", "--sort=-committerdate", "--format=%(refname)", "refs/heads", "refs/remotes"]).unwrap_or_default();
    let mut out = Vec::new();
    for r in raw.lines() {
        if let Some(n) = r.strip_prefix("refs/heads/") { out.push((n.to_string(), false)); }
        else if let Some(n) = r.strip_prefix("refs/remotes/") {
            if n.ends_with("/HEAD") { continue; }
            out.push((n.to_string(), true));
        }
    }
    (current, out)
}

fn branches_json(repo: &Path) -> String {
    if !repo.join(".git").exists() { return r#"{"ok":false,"error":"not a git repository"}"#.into(); }
    let (current, list) = list_branches(repo);
    let dirty = git_out(repo, &["status", "--porcelain"]).map(|s| s.lines().count()).unwrap_or(0);
    // A remote branch that already has a local twin adds nothing.
    let locals: Vec<&str> = list.iter().filter(|(_, r)| !r).map(|(n, _)| n.as_str()).collect();
    let items: Vec<String> = list.iter()
        .filter(|(n, remote)| !*remote || !locals.contains(&n.split_once('/').map(|x| x.1).unwrap_or(n)))
        .map(|(n, remote)| format!(r#"{{"name":{},"remote":{remote},"current":{}}}"#, json_str(n), !remote && *n == current))
        .collect();
    format!(r#"{{"ok":true,"current":{},"dirty":{dirty},"branches":[{}]}}"#, json_str(&current), items.join(","))
}

/// Switches to `name` (a branch listed by `list_branches`); a remote-only branch
/// becomes a local one tracking it. Git refuses when local changes would be lost.
fn git_checkout(repo: &Path, name: &str) -> Result<String, String> {
    let (_, list) = list_branches(repo);
    let Some((n, remote)) = list.iter().find(|(n, _)| n == name) else { return Err("no such branch".into()) };
    let (target, track) = if *remote {
        let local = n.split_once('/').map(|x| x.1).unwrap_or(n).to_string();
        if list.iter().any(|(l, r)| !r && *l == local) { (local, false) } else { (n.clone(), true) }
    } else { (n.clone(), false) };
    let mut cmd = proc::command("git");
    cmd.arg("-C").arg(repo).arg("checkout");
    if track { cmd.arg("--track"); }
    let out = cmd.arg(&target).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).take(4).collect();
        return Err(msg.join(" ").trim().to_string());
    }
    Ok(git_out(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or(target))
}

fn git_view(root: &Path, dir: &str) -> GitView {
    let path = root.join(dir);
    let branch = git_out(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|| "no branch".into());
    let porcelain = git_out(&path, &["status", "--porcelain"]).unwrap_or_default();
    let files = parse_porcelain(&porcelain);
    let dirty = files.len();
    let (ahead, behind) = git_out(&path, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"])
        .and_then(|s| {
            let mut p = s.split_whitespace();
            Some((p.next()?.parse().ok()?, p.next()?.parse().ok()?))
        })
        .unwrap_or((0, 0));
    GitView { dir: dir.to_string(), branch, dirty, ahead, behind, files }
}

fn parse_porcelain(raw: &str) -> Vec<(String, String)> {
    raw.lines().filter(|l| l.len() >= 4).map(|l| {
        let st = l[..2].to_string();
        let mut path = l[3..].to_string();
        if let Some((_, to)) = path.split_once(" -> ") {
            path = to.to_string();
        }
        path = path.trim_matches('"').to_string();
        (st, path)
    }).collect()
}

fn untracked_patch(repo: &Path, rel: &str) -> String {
    if rel.contains("..") { return String::new(); }
    let full = repo.join(rel);
    let Ok(bytes) = std::fs::read(&full) else { return String::new(); };
    if bytes.len() > 60_000 || bytes.contains(&0) {
        return format!("diff --git a/{rel} b/{rel}\nnew file mode 100644\nBinary file or too large to show\n");
    }
    let text = String::from_utf8_lossy(&bytes);
    let n = text.lines().count();
    let mut out = format!("diff --git a/{rel} b/{rel}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1,{n} @@\n");
    for line in text.lines().take(350) {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if n > 350 { out.push_str("+… truncated\n"); }
    out
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let out = proc::command("git").arg("-C").arg(dir).args(args).output().ok()?;
    if !out.status.success() && args.first().copied() != Some("status") && args.first().copied() != Some("rev-list") {
        return None;
    }
    if !out.status.success() && args.first().copied() == Some("rev-list") { return None; }
    Some(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::{build_outcome, read_skip, urldecode, SKIP_FILE};
    use crate::model::{Project, ProjectSpec, Stack};

    /// A % before a multi-byte character stays as text instead of panicking.
    #[test]
    fn urldecode_keeps_percent_before_multibyte() {
        for s in ["%é", "%€", "%aé"] {
            assert_eq!(urldecode(s), s);
        }
        assert_eq!(urldecode("a+b%20c%C3%A9"), "a b cé");
    }

    /// A project with a script-driven env around a stack, for Panel tests.
    fn test_project(root: std::path::PathBuf, stack: Stack) -> Project {
        let spec: ProjectSpec = serde_json::from_str(r#"{"id":"t","name":"Test","root":".","stackFile":"x",
            "env":{"options":[{"id":"dev","label":"Dev"},{"id":"test","label":"Test"}],
                   "script":"scripts/apply-local-env.sh","profileFile":".local-env-profile"}}"#).unwrap();
        Project { spec, root, stack, workspace: std::env::temp_dir() }
    }
    fn test_focus() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))
    }

    /// The workspace next to the crate (skipped when there is none): every project
    /// loads and /api/state is valid JSON, with the sidebar summaries and the
    /// project's env options.
    #[test]
    fn real_workspace_state_is_valid_json() {
        let ws = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        if !ws.join(crate::model::WORKSPACE_FILE).is_file() { return; }
        let projects = crate::model::Workspace::load(&ws).unwrap();
        let panels: Vec<_> = projects.into_iter().map(|pr| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::sync::Arc::new(std::sync::Mutex::new(super::Panel::new(pr, test_focus(), tx, rx)))
        }).collect();
        for panel in &panels {
            let body = super::state_body(panel, &panels, &[], false);
            let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
            assert_eq!(v["projects"].as_array().unwrap().len(), panels.len());
            let p = panel.lock().unwrap();
            let envs: Vec<&str> = v["envs"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect();
            let want: Vec<&str> = p.spec.env.options.iter().map(|o| o.id.as_str()).collect();
            assert_eq!(envs, want);
            assert_eq!(v["hasEnv"], !want.is_empty());
            for svc in v["services"].as_array().unwrap() {
                let spec = p.specs.iter().find(|s| svc["id"] == s.id.as_str()).unwrap();
                // In Start stack exactly when its onlyEnvs allow the current env.
                assert_eq!(svc["inEnv"], spec.only_envs.is_empty() || spec.only_envs.contains(&p.profile));
            }
        }
    }

    /// Groups: move one project, rename a group, ungroup; bad names refused.
    #[test]
    fn groups_move_rename_and_clear() {
        let ws = std::env::temp_dir().join(format!("devpanel-groups-{}", std::process::id()));
        for d in ["a", "b", "c"] { std::fs::create_dir_all(ws.join(d)).unwrap(); }
        std::fs::write(ws.join(crate::model::WORKSPACE_FILE), r#"{"projects":[
            {"id":"a","name":"A","root":"a","group":"Acme","services":[{"id":"w","dir":".","command":"true"}]},
            {"id":"b","name":"B","root":"b","group":"Acme","services":[{"id":"w","dir":".","command":"true"}]},
            {"id":"c","name":"C","root":"c","services":[{"id":"w","dir":".","command":"true"}]}]}"#).unwrap();
        let app = super::App { panels: Default::default(), workspace: ws.clone(), focused: test_focus() };
        for pr in crate::model::Workspace::load(&ws).unwrap() { app.add(pr, false); }
        let file = || -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(ws.join(crate::model::WORKSPACE_FILE)).unwrap()).unwrap() };
        let group_of = |id: &str| app.list().into_iter().find(|p| p.lock().unwrap().spec.id == id).unwrap().lock().unwrap().spec.group.clone();
        assert_eq!(super::regroup(&app, br#"{"id":"c","to":"Globex"}"#).unwrap(), 1);
        assert_eq!(file()["projects"][2]["group"], "Globex");
        assert_eq!(group_of("c").as_deref(), Some("Globex"));
        assert_eq!(super::regroup(&app, br#"{"from":"Acme","to":"Acme Co"}"#).unwrap(), 2);
        assert_eq!(group_of("a").as_deref(), Some("Acme Co"));
        assert_eq!(group_of("b").as_deref(), Some("Acme Co"));
        let summary: serde_json::Value = serde_json::from_str(&app.list()[0].lock().unwrap().summary()).unwrap();
        assert_eq!(summary["group"], "Acme Co");
        assert_eq!(super::regroup(&app, br#"{"id":"a","to":""}"#).unwrap(), 1);
        assert!(file()["projects"][0].get("group").is_none());
        assert_eq!(group_of("a"), None);
        assert!(super::regroup(&app, br#"{"from":"Nope","to":"X"}"#).is_err());
        // Reorder (and move between groups in the same write).
        super::reorder(&app, br#"{"ids":["c","a","b"],"groups":{"a":"Globex"}}"#).unwrap();
        let order: Vec<String> = app.list().iter().map(|p| p.lock().unwrap().spec.id.clone()).collect();
        assert_eq!(order, ["c", "a", "b"]);
        assert_eq!(file()["projects"][1]["id"], "a");
        assert_eq!(file()["projects"][1]["group"], "Globex");
        assert_eq!(group_of("a").as_deref(), Some("Globex"));
        assert!(super::reorder(&app, br#"{"ids":["c","a"]}"#).is_err(), "must list every project");
        let long = format!(r#"{{"id":"b","to":"{}"}}"#, "x".repeat(41));
        assert!(super::regroup(&app, long.as_bytes()).unwrap_err().contains("group"));
        assert_eq!(group_of("b").as_deref(), Some("Acme Co"), "refused change leaves it alone");
        for p in app.list() { p.lock().unwrap().retired = true; }
        std::fs::remove_dir_all(&ws).ok();
    }

    /// Settings sheet: saving rewrites the project's entry, keeps unknown fields
    /// out of the way, applies live, and refuses what doesn't validate.
    #[test]
    fn settings_update_applies_without_restart() {
        let ws = std::env::temp_dir().join(format!("devpanel-settings-{}", std::process::id()));
        std::fs::create_dir_all(ws.join("shop")).unwrap();
        std::fs::write(ws.join(crate::model::WORKSPACE_FILE), r#"{"$comment":"keep me","projects":[
            {"id":"shop","name":"Shop","root":"shop","services":[{"id":"web","dir":".","command":"npm run dev","port":47391}]}]}"#).unwrap();
        let app = super::App { panels: Default::default(), workspace: ws.clone(), focused: test_focus() };
        for pr in crate::model::Workspace::load(&ws).unwrap() { app.add(pr, false); }
        let body = |project: serde_json::Value, skip: &[&str]| serde_json::to_vec(&serde_json::json!({ "project": project, "skip": skip })).unwrap();
        let next = serde_json::json!({"id":"shop","name":"Shop 2","root":"shop","color":"#0f8a5f","autoStart":true,"openBrowser":"web",
            "notify":{"buildFixed":false},
            "services":[{"id":"web","dir":".","command":"npm run dev -- --host","port":47391,"log":{"noise":["[hmr]"]}},
                        {"id":"worker","dir":".","command":"node worker.js","readyLog":"worker up"}]});
        super::update_project(&app, "shop", &body(next.clone(), &["worker"])).unwrap();
        let file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(ws.join(crate::model::WORKSPACE_FILE)).unwrap()).unwrap();
        assert_eq!(file["$comment"], "keep me");
        assert_eq!(file["projects"][0], next);
        {
            let panel = app.list()[0].clone();
            let p = panel.lock().unwrap();
            assert_eq!(p.spec.name, "Shop 2");
            assert_eq!(p.specs.len(), 2);
            assert_eq!(p.rows.len(), 2);
            assert_eq!(p.rows[1].port, None);
            assert_eq!(p.rows[0].patterns.noise, vec!["[hmr]".to_string()]);
            assert_eq!(p.skip, vec!["worker".to_string()]);
            assert!(p.config_stale.is_empty(), "nothing runs, nothing to restart");
            assert!(!p.spec.notify.build_fixed && p.spec.notify.build_failed);
            let state: serde_json::Value = serde_json::from_str(&p.json(&[], false)).unwrap();
            assert_eq!(state["color"], "#0f8a5f");
        }
        let mut bad = next.clone();
        bad["color"] = "blue".into();
        assert!(super::update_project(&app, "shop", &body(bad, &[])).unwrap_err().contains("color"));
        let mut bad = next.clone();
        bad["openBrowser"] = "worker".into();
        assert!(super::update_project(&app, "shop", &body(bad, &[])).unwrap_err().contains("no port"));
        let mut bad = next.clone();
        bad["id"] = "other".into();
        assert!(super::update_project(&app, "shop", &body(bad, &[])).is_err());
        // A running service whose command changes is flagged for a restart, and
        // can't be removed while it runs.
        app.list()[0].lock().unwrap().running.lock().unwrap().push(super::Running { id: "web".into(), pid: 0, build_failed: None, ready_seen: false });
        let mut changed = next.clone();
        changed["services"][0]["command"] = "npm run dev -- --port 47391".into();
        super::update_project(&app, "shop", &body(changed.clone(), &[])).unwrap();
        assert_eq!(app.list()[0].lock().unwrap().config_stale, vec!["web".to_string()]);
        assert!(app.list()[0].lock().unwrap().skip.is_empty());
        let mut gone = changed.clone();
        gone["services"].as_array_mut().unwrap().remove(0);
        gone.as_object_mut().unwrap().remove("openBrowser");
        assert!(super::update_project(&app, "shop", &body(gone, &[])).unwrap_err().contains("stop web"));
        app.list()[0].lock().unwrap().running.lock().unwrap().clear();
        for p in app.list() { p.lock().unwrap().retired = true; }
        std::fs::remove_dir_all(&ws).ok();
    }

    /// App settings live next to the projects in the workspace file; bad values
    /// are refused and leave the file alone.
    #[test]
    fn app_settings_save_and_validate() {
        let ws = std::env::temp_dir().join(format!("hangar-appsettings-{}", std::process::id()));
        std::fs::create_dir_all(&ws).unwrap();
        let file = ws.join(crate::model::WORKSPACE_FILE);
        std::fs::write(&file, r#"{"projects":[]}"#).unwrap();
        assert_eq!(crate::model::Workspace::settings(&ws), crate::model::AppSettings::default());
        let saved = super::save_settings(&ws, br#"{"theme":"system","sort":"name","editor":"zed","editorCommand":"","fetchEveryMin":0,"notifications":false}"#).unwrap();
        assert_eq!(saved.theme, "system");
        assert_eq!(crate::model::Workspace::settings(&ws), saved);
        let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!(doc["projects"].as_array().unwrap().is_empty(), "projects untouched");
        assert!(super::save_settings(&ws, br#"{"theme":"pink"}"#).is_err());
        assert!(super::save_settings(&ws, br#"{"editor":"custom","editorCommand":"subl"}"#).unwrap_err().contains("{file}"));
        assert_eq!(crate::model::Workspace::settings(&ws).theme, "system", "a refused save changes nothing");
        // Missing fields take their defaults.
        assert_eq!(super::save_settings(&ws, br#"{"sort":"name"}"#).unwrap().fetch_every_min, 10);
        assert_eq!(super::save_settings(&ws, br#"{"accent":"violet"}"#).unwrap().accent, "violet");
        assert!(super::save_settings(&ws, br#"{"accent":"green"}"#).unwrap_err().contains("accent"));
        assert!(super::save_settings(&ws, br#"{"accent":"custom","accentColor":"blue"}"#).unwrap_err().contains("colour"));
        assert_eq!(super::save_settings(&ws, br##"{"accent":"custom","accentColor":"#e5701f"}"##).unwrap().accent_color, "#e5701f");
        super::set_settings(Default::default());
        std::fs::remove_dir_all(&ws).ok();
    }

    #[test]
    fn dotenv_switch_keeps_other_lines_and_reads_back() {
        use std::collections::HashMap;
        let dir = std::env::temp_dir().join(format!("hangar-dotenv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join(".env.local");
        std::fs::write(&f, "# local\nVITE_USE_MOCK_DATA=false\nVITE_API_URL=https://dev/api\nOTHER=1\n").unwrap();
        let env: crate::model::EnvConfig = serde_json::from_str(r#"{"options":[{"id":"dev","label":"Dev"},{"id":"prod","label":"Prod","danger":true}],
            "dotenv":{"file":".env.local","values":{"dev":{"VITE_API_URL":"https://dev/api"},"prod":{"VITE_API_URL":"https://prod/api"}}}}"#).unwrap();
        assert_eq!(super::current_env(&env, &dir), "dev");
        let (tx, _rx) = std::sync::mpsc::channel();
        super::apply_env(&env, &dir, "prod", &[], &tx).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "# local\nVITE_USE_MOCK_DATA=false\nVITE_API_URL=https://prod/api\nOTHER=1\n");
        assert_eq!(super::current_env(&env, &dir), "prod");
        let mut extra = HashMap::new();
        extra.insert("NEW_KEY".to_string(), "x".to_string());
        super::write_dotenv(&f, &extra).unwrap();
        assert!(std::fs::read_to_string(&f).unwrap().ends_with("OTHER=1\nNEW_KEY=x\n"));
        std::fs::write(&f, "VITE_API_URL=http://localhost:5133/api\n").unwrap();
        assert_eq!(super::current_env(&env, &dir), "custom", "a hand-edited URL is neither env");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn state_sends_only_new_log_lines_to_open_panes() {
        let stack = crate::model::Stack::parse(include_str!("../tests/fixtures/stack.json")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = super::Panel::new(test_project(std::env::temp_dir(), stack), test_focus(), tx, rx);
        let want = |epoch: Option<u64>, next: Option<u64>| vec![super::LogWant { id: "catalog-ui".into(), epoch, next }];
        let row = p.rows.iter_mut().find(|r| r.spec_idx == 0).unwrap(); // catalog-ui
        row.push_log("Error: src/a.ts:1:1 - error TS2339: nope".into(), false);
        row.push_log("✖ Failed to compile.".into(), false);

        let summary = p.json(&[], false);
        assert!(!summary.contains(r#""log":"#), "closed panes get no log");
        assert!(summary.contains(r#""buildError":"Error: src/a.ts:1:1 - error TS2339: nope""#), "first error line");
        assert!(summary.contains(r#""lastLine":"✖ Failed to compile.""#));

        let first = p.json(&want(None, None), false);
        assert!(first.contains(r#""logEpoch":0,"logReset":true,"logFrom":0,"logTotal":2,"log":["Error"#), "{first}");
        let nothing_new = p.json(&want(Some(0), Some(2)), false);
        assert!(nothing_new.contains(r#""logFrom":2,"logTotal":2,"log":[]"#), "{nothing_new}");

        let row = p.rows.iter_mut().find(|r| r.spec_idx == 0).unwrap();
        row.push_log("compiling 10%".into(), false);
        row.push_log("compiling 90%".into(), true); // \r rewrite: same line number
        row.push_log("✔ Compiled successfully.".into(), false);
        let more = p.json(&want(Some(0), Some(2)), false);
        assert!(more.contains(r#""logReset":false,"logFrom":2,"logTotal":4,"log":["compiling 90%","✔ Compiled successfully."]"#), "{more}");
        assert!(more.contains(r#""buildError":null"#) && more.contains(r#""buildOk":true"#));

        // Restart: the log is cleared, numbering starts a new epoch.
        let row = p.rows.iter_mut().find(|r| r.spec_idx == 0).unwrap();
        row.clear_log();
        row.push_log("> ng serve".into(), false);
        let after = p.json(&want(Some(0), Some(4)), false);
        assert!(after.contains(r#""logEpoch":1,"logReset":true,"logFrom":4,"logTotal":5,"log":["> ng serve"]"#), "{after}");
    }

    /// End to end on a throwaway stack: pty spawn, phases, readiness, shutdown.
    #[test]
    fn start_stack_runs_phases_and_shutdown_stops_everything() {
        let root = std::env::temp_dir().join(format!("hangar-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["a", "b", "scripts"] { std::fs::create_dir_all(root.join(d)).unwrap(); }
        std::fs::write(root.join("scripts/apply-local-env.sh"), "exit 0\n").unwrap();
        let srv = r#"node -e \"require('http').createServer((q,r)=>r.end('ok')).listen({port})\""#;
        let stack = crate::model::Stack::parse(&format!(r#"{{"readyTimeoutSec":30,"services":[
            {{"id":"a","port":47401,"phase":1,"ready":"/","command":"{srv}"}},
            {{"id":"b","port":47402,"phase":2,"ready":"/","command":"{srv}"}}]}}"#)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = super::Panel::new(test_project(root.clone(), stack), test_focus(), tx, rx);

        p.start_stack();
        let t0 = std::time::Instant::now();
        while p.busy && t0.elapsed() < std::time::Duration::from_secs(40) {
            p.drain();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let notes: Vec<&String> = p.orch.iter().map(|n| &n.text).collect();
        assert!(super::port_open(47401) && super::port_open(47402), "both up; notes: {notes:?}");
        assert!(notes.iter().any(|n| n.as_str() == "stack is up"), "notes: {notes:?}");
        let a_ready = notes.iter().position(|n| n.as_str() == "a ready").unwrap();
        let b_started = notes.iter().position(|n| n.starts_with("started b")).unwrap();
        assert!(a_ready < b_started, "phase 2 starts after phase 1 is ready: {notes:?}");

        p.shutdown();
        assert!(!super::port_open(47401) && !super::port_open(47402), "shutdown stops both");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Stop all stops what runs inside the project, whatever its stack, and never
    /// an unrelated process that happens to sit on one of its ports.
    /// Two projects on the same port: only the one actually serving it claims it.
    #[test]
    fn a_shared_port_belongs_to_one_project() {
        let base = std::env::temp_dir().join(format!("hangar-claim-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut server = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
            .args(["-m", "http.server", "47421", "--bind", "127.0.0.1"]).current_dir(&a)
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let t0 = std::time::Instant::now();
        while !super::port_open(47421) && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let claim = |root: &std::path::Path| super::Claim { roots: vec![root.to_path_buf()], spawned: Vec::new() };
        let (mine, theirs) = (claim(&a).holder(47421), claim(&b).holder(47421));
        let _ = server.kill();
        let _ = server.wait();
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(mine, None);
        assert!(theirs.as_deref().is_some_and(|w| w.contains(" in a ")), "{theirs:?}");
    }

    #[test]
    fn a_refused_pull_says_why() {
        let dirty = "From host:repo\n   a..b  develop -> origin/develop\nerror: Your local changes to the following files would be overwritten by merge:\n\tsrc/a.css\nPlease commit your changes or stash them before you merge.\nAborting\n";
        assert_eq!(super::pull_error(dirty), "your local changes would be overwritten: src/a.css. Commit or stash them first");
        assert_eq!(super::pull_error("hint: x\nfatal: Not possible to fast-forward, aborting.\n"), "fatal: Not possible to fast-forward, aborting.");
    }

    #[test]
    fn pull_keeps_uncommitted_changes() {
        let base = std::env::temp_dir().join(format!("hangar-pull-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.autocrlf=false"]).args(args)
            .output().unwrap().status.success(), "git {args:?}");
        let (up, mine) = (base.join("up"), base.join("mine"));
        std::fs::create_dir_all(&up).unwrap();
        let text = "a\nb\nc\nd\ne\nf\ng\nh\n";
        git(&up, &["init", "-q"]);
        std::fs::write(up.join("f"), text).unwrap();
        git(&up, &["add", "f"]);
        git(&up, &["commit", "-qm", "1"]);
        git(&base, &["clone", "-q", "up", "mine"]);
        git(&mine, &["config", "user.name", "t"]);
        git(&mine, &["config", "user.email", "t@t"]);
        git(&mine, &["config", "core.autocrlf", "false"]);
        let commit = |body: String| {
            std::fs::write(up.join("f"), body).unwrap();
            git(&up, &["commit", "-qam", "n"]);
        };

        std::fs::write(mine.join("f"), text.replace("h", "mine")).unwrap();
        commit(text.replace("a", "theirs"));
        let line = super::git_pull(&mine);
        assert!(line.contains("stashed and put back"), "{line}");
        let now = std::fs::read_to_string(mine.join("f")).unwrap();
        assert!(now.contains("theirs") && now.contains("mine"), "{now}");

        commit(text.replace("h", "clash"));
        let line = super::git_pull(&mine);
        assert!(line.contains("conflict"), "{line}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stopping_only_touches_listeners_inside_the_project() {
        let project = std::env::temp_dir().join(format!("devpanel-stop-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("devpanel-stop-out-{}", std::process::id()));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let serve = |port: &str, cwd: &std::path::Path| std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
            .args(["-m", "http.server", port, "--bind", "127.0.0.1"]).current_dir(cwd)
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .spawn().expect("python3 for the test");
        let mut other = serve("47411", &outside);
        let mut mine = serve("47412", &project);
        let t0 = std::time::Instant::now();
        while !(super::port_open(47411) && super::port_open(47412)) && t0.elapsed() < std::time::Duration::from_secs(60) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(super::port_open(47411) && super::port_open(47412), "test servers did not come up (slow on loaded CI runners)");
        let (tx, rx) = std::sync::mpsc::channel();
        super::stop_processes(&[], &[47411, 47412], &[project.clone()], &tx);
        let note = rx.try_iter().find_map(|e| match e { super::Event::Note(n) => Some(n), _ => None });
        assert!(super::port_open(47411), "a server outside the project must survive");
        assert!(note.is_some_and(|n| n.contains("outside this project")));
        assert!(mine.try_wait().map(|s| s.is_some()).unwrap_or(false) || !super::port_open(47412), "the project's own server is stopped");
        other.kill().ok();
        other.wait().ok();
        mine.kill().ok();
        mine.wait().ok();
        std::fs::remove_dir_all(&project).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn service_patterns_and_other_stacks() {
        let custom = crate::model::LogPatterns { error: vec!["FATAL:".into()], ok: vec!["Worker online".into()], noise: vec![] };
        assert!(matches!(build_outcome("2026 FATAL: queue down", &custom), Some(Err(_))));
        assert_eq!(build_outcome("Worker online, 4 threads", &custom), Some(Ok(())));
        let none = crate::model::LogPatterns::default();
        assert_eq!(build_outcome("  VITE v7.1.3  ready in 412 ms", &none), Some(Ok(())));
        assert_eq!(super::build_ms("  VITE v7.1.3  ready in 412 ms"), Some(412));
        for line in ["Traceback (most recent call last):", "panic: runtime error: index out of range",
                     "[vite] Internal server error: Failed to resolve import", "[INFO] BUILD FAILURE"] {
            assert!(matches!(build_outcome(line, &none), Some(Err(_))), "{line}");
        }
    }

    #[test]
    fn webpack_bundle_line_is_not_a_result() {
        assert_eq!(build_outcome("✔ Browser application bundle generation complete.", &crate::model::LogPatterns::default()), None);
    }

    #[test]
    fn reads_build_durations() {
        assert_eq!(super::build_ms("Build at: 2026-12-01T14:30:00.000Z - Hash: 1a2b - Time: 5123ms"), Some(5123));
        assert_eq!(super::build_ms("Application bundle generation complete. [3.2 seconds]"), Some(3200));
        assert_eq!(super::build_ms("Application bundle generation failed. [0.85 seconds]"), Some(850));
        assert_eq!(super::build_ms("nothing here [x]"), None);
    }

    #[test]
    fn records_one_build_per_compile_and_the_error_block() {
        let stack = crate::model::Stack::parse(include_str!("../tests/fixtures/stack.json")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = super::Panel::new(test_project(std::env::temp_dir(), stack), test_focus(), tx, rx);
        let row = p.rows.iter_mut().find(|r| r.spec_idx == 0).unwrap();
        let mut done = Vec::new();
        for line in [
            "Build at: 2026-12-01T14:30:00.000Z - Hash: a - Time: 4200ms",
            "✔ Browser application bundle generation complete.",
            "Error: src/a.ts:22:23 - error TS2339: Property 'x' does not exist",
            "22   foo.x",
            "         ~",
            "Error: src/b.ts:1:1 - error TS1005: ';' expected.",
            "✖ Failed to compile.",
            "Build at: 2026-12-01T14:31:00.000Z - Hash: b - Time: 900ms",
            "✔ Compiled successfully.",
        ] {
            if let Some(b) = row.push_log(line.into(), false) { done.push((b.ok, b.ms)); }
            if line.starts_with("✖") {
                let block = row.error_block().unwrap();
                assert!(block.starts_with("Error: src/a.ts:22:23") && block.contains("22   foo.x") && block.ends_with("✖ Failed to compile."));
            }
        }
        assert_eq!(done, vec![(false, Some(4200)), (true, Some(900))], "one record per compile");
        assert!(row.error_block().is_none(), "no error after a good build");
    }

    #[test]
    fn resolves_relative_and_absolute_sources_inside_the_stack_only() {
        let root = std::env::temp_dir().join(format!("hangar-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("catalog-ui/src/app")).unwrap();
        std::fs::write(root.join("catalog-ui/src/app/x.ts"), "x").unwrap();
        let real = root.join("catalog-ui/src/app/x.ts").canonicalize().unwrap();
        let ok = |dir: &str, f: &str| super::resolve_source(Some(&root.join(dir)), &[&root], f);
        assert_eq!(ok("catalog-ui", "src/app/x.ts").unwrap(), real, "relative to the repo");
        assert_eq!(ok("catalog-ui", "./src/app/x.ts").unwrap(), real, "./ prefix");
        let abs = real.to_string_lossy().to_string();
        assert_eq!(ok("catalog-ui", &abs).unwrap(), real, "absolute, as webpack prints it");
        assert!(ok("catalog-ui", "src/app/missing.ts").is_err());
        assert!(ok("catalog-ui", "../../etc/hosts").is_err(), "no escaping the stack");
        assert!(ok("catalog-ui", "/etc/hosts").is_err(), "absolute outside the stack");
        assert!(super::resolve_source(None, &[&root], "src/app/x.ts").is_err(), "unknown service");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn notes_history_only_when_asked() {
        let stack = crate::model::Stack::parse(include_str!("../tests/fixtures/stack.json")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = super::Panel::new(test_project(std::env::temp_dir(), stack), test_focus(), tx, rx);
        for i in 0..5 { p.note(format!("note {i}")); }
        let short = p.json(&[], false);
        assert!(short.contains(r#""notesTotal":5"#));
        assert!(!short.contains("note 1") && short.contains("note 2") && short.contains("note 4"));
        let full = p.json(&[], true);
        assert!(full.contains("note 0") && full.contains("note 4"));
        let at = &p.orch[0].at;
        assert!(at.len() == 8 && at.as_bytes()[2] == b':' && at.as_bytes()[5] == b':', "HH:MM:SS, got {at}");
    }

    #[test]
    fn skip_file_keeps_known_ids_only() {
        let dir = std::env::temp_dir().join(format!("hangar-skip-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(SKIP_FILE);
        std::fs::write(&file, "# comment\nreports-ui\n\n  admin-ui  \nnot-a-service\n").unwrap();
        let specs = crate::model::Stack::parse(include_str!("../tests/fixtures/stack.json")).unwrap().services;
        assert_eq!(read_skip(&file, &specs), vec!["reports-ui".to_string(), "admin-ui".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
        assert!(read_skip(&file, &specs).is_empty(), "missing file = nothing skipped");
    }

    #[test]
    fn detects_compile_failures() {
        for line in [
            "✖ Failed to compile.",
            "Error: src/app/features/orders/order-list.store.ts:22:23 - error TS2339: Property 'useMockOrders' does not exist",
            "ERROR in ./src/main.ts",
            "npm ERR! code ELIFECYCLE",
            "Application bundle generation failed. [3.2 seconds]",
            "src/app/x.html:3:1 - error NG8001: 'foo' is not a known element",
            "webpack compiled with 2 errors",
            "/x/Program.cs(12,5): error CS0103: The name 'foo' does not exist in the current context",
            "Build FAILED.",
            "The build failed. Fix the build errors and run again.",
            "FALHA da compilação.",
            "Unhandled exception. Microsoft.Data.SqlClient.SqlException (0x80131904): Cannot open server 'x'",
        ] {
            assert!(matches!(build_outcome(line, &crate::model::LogPatterns::default()), Some(Err(_))), "{line}");
        }
    }

    #[test]
    fn detects_success() {
        for line in ["✔ Compiled successfully.", "Application bundle generation complete. [1.2 seconds]", "      Now listening on: http://localhost:5133"] {
            assert_eq!(build_outcome(line, &crate::model::LogPatterns::default()), Some(Ok(())), "{line}");
        }
    }

    #[test]
    fn ignores_ordinary_output() {
        for line in [
            "** Angular Live Development Server is listening on localhost:4203 **",
            "Build at: 2026-12-01T14:30:00.000Z - Hash: abc - Time: 5123ms",
            "WARNING in budgets: initial exceeded maximum budget",
            "[HPM] Proxy created: /user-management  -> https://example.net",
            "src/app/core/error-interceptor.ts changed",
            "webpack compiled with 1 warning",
        ] {
            assert_eq!(build_outcome(line, &crate::model::LogPatterns::default()), None, "{line}");
        }
    }
}
