## What's new

- **Factory (experimental):** a second area, next to Servers, that shows T3 Code workflow runs as pieces on an isometric floor, with the questions waiting for you, new requests, quota and this Mac's load. It appears when T3 Code is installed and you have workflow files in `~/.t3/workflows/`.
- **Updates from inside the app:** Project Hangar checks for a newer release when it opens and once a day. On macOS, **Update** downloads it, verifies its signature, replaces the app and reopens it. On Windows it shows a notice with the download link.
- **Settings → About:** check now, or turn the automatic check off.
- **Coming from 0.2.0 or older:** install this version by hand, once. The button works from the next release on.

## Downloads

- **macOS** (Apple Silicon and Intel, macOS 12+): `…-macOS.dmg`. Drag the app to Applications.
- **Windows** 10/11 x64 (experimental): `…-Windows-setup.exe`. Installs for the current user.

The builds are not signed with a paid developer certificate, so the system warns on first launch:

- macOS: try to open the app, then choose **Open Anyway** in System Settings → Privacy & Security.
- Windows: in the SmartScreen dialog, choose **More info → Run anyway**.

Windows needs the WebView2 runtime (included in Windows 11 and current Windows 10). The Windows interface has not yet been tried on a real desktop; please report problems.
