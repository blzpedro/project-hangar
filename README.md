# Project Hangar

**Download:** [macOS (.dmg)](https://github.com/blzpedro/project-hangar/releases/download/v0.2.0/Project-Hangar-0.2.0-macOS.dmg) · [Windows (setup .exe)](https://github.com/blzpedro/project-hangar/releases/download/v0.2.0/Project-Hangar-0.2.0-Windows-setup.exe) · [all releases](https://github.com/blzpedro/project-hangar/releases)

A native desktop app (macOS, with an experimental Windows port) that runs the local dev servers of all your projects from one window — instead of a terminal tab per server.

Park a project in the hangar and you can start or stop each service (or the whole stack, in order), follow build output with errors highlighted, switch the environment it points at, and keep an eye on git: branch, ahead/behind, diffs, fetch and pull.

![Project Hangar running a two-service stack, with projects grouped by client](docs/screenshot.jpg)

Built with Rust ([tao](https://github.com/tauri-apps/tao) + [wry](https://github.com/tauri-apps/wry)). The UI is a single HTML page served to the system WebView through a custom URL scheme, so the app opens no TCP port of its own.

## Features

- **Projects and groups** — import a folder and the app detects its services (npm/pnpm/yarn, .NET, Django). Group projects by client or team, collapse groups, and drag to reorder.
- **Start stack** — services start in phases: each phase starts together, and the next waits until they're ready (HTTP check, a log line, or just the process being up). Pick which services Start stack runs.
- **Live logs** — build errors and warnings are recognised for Angular/webpack, esbuild, Vite, .NET, Python, Go and JVM tools; add your own patterns per service. ⌘-click a file in a log or diff to open it in your editor.
- **Environments** — point a project at Dev, Test, Prod… either through a script of yours or by writing keys to a `.env` file. Prod-like envs get a warning.
- **Git at a glance** — branch, dirty files, ahead/behind, diffs, background fetch, one-click pull and branch search and switching. A service can also run from a pinned git worktree (e.g. `origin/main`) without touching your checkout.
- **Notifications** — build failed, build fixed, stack ready.
- **Safe stops** — Stop all ends what the app started, plus whatever listens on the project's ports from inside the project folder. Anything else is left alone, with a note saying so.

## Requirements

- macOS (Apple Silicon or Intel), or Windows 10/11 with the WebView2 runtime (experimental)
- Rust toolchain ([rustup](https://rustup.rs))

## Install

| System | Download (v0.2.0) |
|---|---|
| macOS 12+, Apple Silicon and Intel | [Project-Hangar-0.2.0-macOS.dmg](https://github.com/blzpedro/project-hangar/releases/download/v0.2.0/Project-Hangar-0.2.0-macOS.dmg) |
| Windows 10/11 x64 (experimental) | [Project-Hangar-0.2.0-Windows-setup.exe](https://github.com/blzpedro/project-hangar/releases/download/v0.2.0/Project-Hangar-0.2.0-Windows-setup.exe) |

Newer versions are on the [latest release](https://github.com/blzpedro/project-hangar/releases/latest) page. The builds are not signed with a paid certificate, so the first launch is blocked:

- **macOS:** try to open the app, then choose **Open Anyway** in System Settings → Privacy & Security.
- **Windows:** in the SmartScreen dialog, choose **More info → Run anyway**.

## Updates

On launch and once a day the app asks GitHub for the latest release (turn it off in Project Hangar settings → About, which also has **Check now**). On macOS, **Update** downloads the image, checks its sha256 digest and its signature, replaces the app and reopens it, asking first if servers are running. On Windows the app only links to the release page; it does not verify the installer.

Only signed releases are offered, and a build without the release key in [assets/release-key.pub](assets/release-key.pub) refuses every update.

### Signing releases (maintainer)

Once, create the key pair (with a passphrase), then put the public key line in `assets/release-key.pub` and commit it **before** the first release that has the updater:

```bash
mkdir -p ~/.config/project-hangar
ssh-keygen -t ed25519 -f ~/.config/project-hangar/release-key
cp ~/.config/project-hangar/release-key.pub assets/release-key.pub
```

After the release workflow publishes a tag, sign it from your Mac, with `gh` logged into an account that can write to the repository:

```bash
./packaging/sign-release.sh v1.2.3
```

Only sign a release you started yourself: the signature is what protects users if the GitHub account is compromised. Keep the key and its passphrase safe; installed apps accept no other key.

## Build and run

```bash
git clone https://github.com/blzpedro/project-hangar.git
cd project-hangar
./build-app.sh --open
```

`build-app.sh` builds a release binary, assembles `Project Hangar.app` one folder up (set `HANGAR_APP_DIR=/Applications` to put it there instead), signs it ad hoc and opens it. If the app is already running it is left alone: quit and reopen it to use the new build.

### Windows (experimental)

```powershell
git clone https://github.com/blzpedro/project-hangar.git
cd project-hangar
.\build-windows.ps1 -Open
```

Differences from macOS: services run with `cmd.exe` on a pseudo console; env scripts run by extension (`.ps1`, `.cmd`/`.bat`, or `.sh` through Git Bash); the window uses the system title bar; ⌘ shortcuts are Ctrl (sidebar: Ctrl+B); notifications appear under PowerShell's name until there is an installer. A new workspace goes in `%APPDATA%\Project Hangar\`.

On first launch, click **+** in the sidebar to import a project.

## Where your projects live

Projects are kept in a `project-hangar.json` workspace file. The app looks for it, in order:

1. in `$HANGAR_WORKSPACE`;
2. in the current folder and its parents;
3. next to the app and in the folders above it;
4. otherwise it creates an empty one in `~/Library/Application Support/Project Hangar/`.

Paths inside the file are relative to it (absolute paths work too). The app keeps its own state, such as pinned worktrees, in a `.project-hangar/` folder next to the file.

A handy layout is one folder holding the app, the workspace and the code:

```
project-hangar/
  Project Hangar.app
  project-hangar.json
  .project-hangar/
  source/            ← this repository
```

## Configuration

Everything can be edited from the UI. Use the gear on a project for **project settings**, and the Project Hangar card at the bottom of the sidebar (or ⌘,) for **app settings**. Both write to the workspace file, which you can also edit by hand. Every write is validated first.

### Projects

```jsonc
{
  "projects": [
    {
      "id": "shop",                  // letters, digits, - and _
      "name": "Shop",
      "root": "../shop",             // project folder
      "group": "Acme",               // optional sidebar group
      "color": "#0f8a5f",            // optional mark colour
      "defaultEnv": "dev",           // switch to it when the app opens (if nothing runs)
      "autoStart": false,            // run Start stack when the app opens
      "openBrowser": "web",          // open this service once it's ready after a start
      "readyTimeoutSec": 180,
      "notify": { "buildFailed": true, "buildFixed": true, "stackReady": true, "whenFocused": false },

      // Services inline…
      "services": [
        {
          "id": "web",
          "dir": "frontend",         // where the command runs (default: id; "." = root)
          "repo": ".",               // git working copy for branch/diff/pull (default: dir)
          "command": "npm run dev",  // runs in a login shell; {port} is replaced
          "port": 5173,              // optional: without one, "running" = the process is alive
          "phase": 2,                // Start stack runs phases in order (default 1)
          "ready": "/",              // HTTP path that must answer (needs a port)
          "readyLog": "ready in",    // or a log line that means ready
          "readyTimeoutSec": 420,
          "npmCiIfMissing": true,    // npm ci first when node_modules is missing
          "optional": false,         // skipped when its folder doesn't exist
          "pinned": "origin/main",   // run from a git worktree at this ref
          "onlyEnvs": ["local"],     // only part of the stack in these envs
          "log": { "error": ["FATAL"], "ok": ["listening"], "noise": ["[hmr]"] }
        }
      ],
      // …or read from a file in the repo with the same "services" list:
      // "stackFile": "scripts/stack.json",

      "skipFile": ".local-stack-skip", // optional: where "not in Start stack" choices live

      // Optional environments; without "env" the switch is hidden.
      "env": {
        "options": [
          { "id": "dev", "label": "Dev" },
          { "id": "prod", "label": "Prod", "danger": true }
        ],
        // Either a script, run as `<root>/<script> <env id>`…
        "script": "scripts/apply-env.sh",
        "profileFile": ".local-env-profile",  // where the script records the current env
        "skipEnvVar": "SHOP_SKIP",            // receives the left-out services, comma-separated
        // …or keys written to a .env file (the current env is read back from it):
        // "dotenv": { "file": "frontend/.env.local",
        //             "values": { "dev": { "API_URL": "…" }, "prod": { "API_URL": "…" } } },
        "restartNote": "Vite reads API_URL at startup"
      }
    }
  ]
}
```

Settings changes apply right away. A running service whose settings changed is tagged *settings changed*, and the app offers to restart it.

### App settings

```jsonc
"settings": {
  "theme": "system",        // dark | light | system
  "accent": "blue",         // blue | indigo | violet | rose | orange | graphite | custom
  "accentColor": "",        // for "custom": "#rrggbb"
  "sort": "port",           // service order: port | name
  "editor": "auto",         // ⌘-click target: auto | cursor | code | zed | webstorm | idea | finder | custom
  "editorCommand": "",      // for "custom": a shell command using {file}, {line}, {col}
  "fetchEveryMin": 10,      // background git fetch; 0 = never
  "notifications": true     // master switch; per-project preferences still apply
}
```

## Import detection

Import scans the chosen folder (up to 7 levels deep) and proposes services. You tick the services to add (nothing is selected by default) before anything is saved.

| Stack | What it looks for |
|---|---|
| npm / pnpm / yarn | Vite, Angular, Next or CRA `dev`/`start` scripts. The runner comes from `packageManager` or the lock file; the port from the script, `vite.config` or `angular.json`. |
| .NET | `Properties/launchSettings.json`, using the first `Project` profile with an http URL |
| Django | `manage.py runserver` |

To print a proposal from the terminal:

```bash
./target/release/devpanel --detect ~/code/my-project
```

## Factory (experimental)

If the T3 Code CLI is installed and you have workflow files in `~/.t3/workflows/`, a **Servers | Factory** switcher appears above the sidebar. Factory shows each workflow run as a piece on an isometric floor, the questions waiting for you, account quota and this machine's load. From there you can answer a question, start a new request or cancel a run.

- It needs T3 Code open with Workflows (Labs) enabled. Hangar only calls the `t3` command; it stores no token.
- Each file is one *line*, named after its workflow. A new request starts it with the input `{"key", "title", "request"}`.
- `~/.t3/workflows/hangar-lines.json` can name or hide lines, and `threads.projects` (project id to name) lists the projects whose conversations in progress are shown beside the floor, outside the line.
- The stations follow the run's tags: `plan`, `code`, `review`, `pr`/`ci`, `ready`.

## Keyboard

| Keys | Action |
|---|---|
| ⌘1 … ⌘9 | Switch project (in sidebar order) |
| ⌘, | App settings |
| ⌘-click a path | Open it in your editor at that line |
| ↑ ↓ and `/` | Move between files and filter them, in a diff |
| Esc | Close a sheet or cancel a drag |

You can drag projects or group headers to reorder them, and drag the sidebar edge to resize it (double-click resets the width).

## Development

```bash
cargo test --release     # unit + end-to-end tests (spawn real processes)
# one macOS test mounts a disk image and is ignored by default; CI runs it
cargo build --release    # just the binary, target/release/devpanel
./make-icon.sh           # rebuild assets/AppIcon.icns from assets/AppIcon.png
```

| Path | What it holds |
|---|---|
| `src/main.rs` | window, URL-scheme API, process management, git, logs |
| `src/model.rs` | workspace file format and validation |
| `src/detect.rs` | project detection for import |
| `src/proc/` | starting servers on a pseudo-terminal, stopping them, finding port owners (per OS) |
| `src/platform.rs` | folders, dialogs, browser, editor and env scripts per OS |
| `src/notify.rs` | native notifications (UserNotifications) |
| `src/titlebar.rs` | traffic-light alignment, window drag from the toolbar |
| `src/quit_hook.rs` | confirm before quitting while servers run |
| `ui/index.html` | the whole UI (HTML, CSS and JS, no build step) |
| `tests/fixtures/` | sample stack used by the tests |

Run the binary with `HANGAR_DEBUG=1` to log API requests and title-bar measurements to stderr.

## License

[MIT](LICENSE). The bundled font is [Familjen Grotesk](https://fonts.google.com/specimen/Familjen+Grotesk) (SIL Open Font License).
