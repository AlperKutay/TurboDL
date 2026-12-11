TurboDL Rust preview
====================

This is a preview of the next TurboDL, rewritten in Rust. It is meant to run next to the regular TurboDL (the Electron app), not to replace it yet.

What works: downloads from the browser extension and from Add URL, video downloads (pages such as YouTube, HLS and DASH streams), the segmented multi-connection engine, the queue, the tray icon, settings, the scheduler, notifications and clipboard links.
What is not in the preview yet: Instagram, the Telegram bot and the command-line tool.

Video downloads: yt-dlp and Deno are fetched the first time you download a video and kept in the "tools" folder of the data folder (below). ffmpeg ships in this archive next to turbodl-app; keep it there. Its licence files are in the archive too: ffmpeg.exe.LICENSE and ffmpeg.exe.README on Windows, ffmpeg.LICENSE and ffmpeg.README on macOS, LICENSE.ffmpeg.txt on Linux, where it is BtbN's GPL build (https://github.com/BtbN/FFmpeg-Builds), which uses your system's glibc.

It keeps its own data, so it does not touch your regular TurboDL:
- Data folder: "TurboDL-rust", in the same place as the regular TurboDL's data folder:
  Windows %APPDATA%\TurboDL-rust, macOS ~/Library/Application Support/TurboDL-rust, Linux ~/.local/share/TurboDL-rust
- Download folder: Downloads/TurboDL-rust

Browser extension: the "extension" folder in this archive (next to turbodl-app; keep it there) is the Chrome/Edge/Brave/Opera extension. In Settings, "Install the browser extension…" copies it to "TurboDL Extension" in your Documents folder and shows how to load it from your browser's extensions page (Developer mode, Load unpacked). Firefox uses the TurboDL add-on (.xpi) from the regular releases page.
The extension talks to port 47123, which the regular TurboDL uses too. Close the regular TurboDL first, or the preview will not receive browser downloads. The other way round, if the preview starts first (or its "Start TurboDL when the computer starts" setting is on), it takes port 47123 and the regular TurboDL then shows its port banner.

Run it:
- Windows: double-click turbodl-app.exe. The preview is not signed, so Windows may say "Windows protected your PC": choose More info, then Run anyway.
- macOS: the app is not signed. Right-click turbodl-app, choose Open, then Open again.
- Linux: chmod +x turbodl-app, then run it. Message boxes need zenity (sudo apt install zenity). The tray icon needs an AppIndicator/StatusNotifier host (on GNOME, the AppIndicator extension).

Remove it completely:
1. Turn off "Start TurboDL when the computer starts" in its settings (or, on Windows, delete the Run value "TurboDL (Rust preview)" under HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run). On macOS that setting is the LaunchAgent ~/Library/LaunchAgents/app.turbodl.rustpreview.plist, on Linux ~/.config/autostart/turbodl-rust-preview.desktop.
2. Quit it and delete the folder you unpacked it into.
3. Delete its data folder (see above).
4. Windows only: delete the key HKEY_CURRENT_USER\Software\Classes\AppUserModelId\TurboDL.RustPreview (notifications).

Report problems: https://github.com/AlperKutay/TurboDL/issues
