TurboDL Rust preview
====================

This is a preview of the next TurboDL, rewritten in Rust. It is meant to run next to the regular TurboDL (the Electron app), not to replace it yet.

What works: downloads from the browser extension and from Add URL, the segmented multi-connection engine, the queue, the tray icon, settings, notifications and clipboard links.
What is not in the preview yet: video downloads, Instagram, the scheduler, the Telegram bot and the command-line tool.

It keeps its own data, so it does not touch your regular TurboDL:
- Data folder: "TurboDL-rust" (in your user data folder, next to "TurboDL")
- Download folder: Downloads/TurboDL-rust

Browser extension: the extension talks to port 47123, which the regular TurboDL uses too. Close the regular TurboDL first, or the preview will not receive browser downloads.

Run it:
- Windows: double-click turbodl-app.exe
- macOS: the app is not signed. Right-click turbodl-app, choose Open, then Open again.
- Linux: chmod +x turbodl-app, then run it. Message boxes need zenity (sudo apt install zenity). The tray icon needs an AppIndicator/StatusNotifier host (on GNOME, the AppIndicator extension).

Report problems: https://github.com/AlperKutay/TurboDL/issues
