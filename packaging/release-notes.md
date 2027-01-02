## What's new

- **Shared ports:** when two projects use the same port, only the one actually serving it shows as running. The other shows **Port in use**; hover it to see who holds the port.
- **Select all / Select none:** choose which services Start stack runs in one click, with a count of how many are included.
- **Pull with uncommitted changes:** your changes are stashed before the pull and put back afterwards. If they conflict, or git refuses the pull, the activity note says why.
- **Import skips git worktrees:** linked worktrees and `copilot-worktrees` folders are no longer proposed as duplicate services.
- **Import reads `next dev -p`:** the port of a Next.js app set with `-p` is now detected.
- **Fix:** a malformed `%` escape before a non-ASCII character is kept as text instead of crashing.

## Downloads

- **macOS** (Apple Silicon and Intel, macOS 12+): `…-macOS.dmg`. Drag the app to Applications.
- **Windows** 10/11 x64 (experimental): `…-Windows-setup.exe`. Installs for the current user.

The builds are not signed with a paid developer certificate, so the system warns on first launch:

- macOS: try to open the app, then choose **Open Anyway** in System Settings → Privacy & Security.
- Windows: in the SmartScreen dialog, choose **More info → Run anyway**.

Windows needs the WebView2 runtime (included in Windows 11 and current Windows 10). The Windows interface has not yet been tried on a real desktop; please report problems.
