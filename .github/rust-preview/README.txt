TurboDL Rust preview
====================

This is a preview of the next TurboDL, rewritten in Rust. It is meant to run next to the regular TurboDL (the Electron app), not to replace it yet.

What works: downloads from the browser extension and from Add URL, video downloads (pages such as YouTube, HLS and DASH streams), the segmented multi-connection engine, the queue, the tray icon, settings, the scheduler, notifications, clipboard links, Instagram (Saved, single post, reel and story links, Profiles with backups and profile lists) and the Telegram bot.

Instagram: it needs Google Chrome or Microsoft Edge installed (Chromium works too on macOS and Linux). A snap Chromium (Ubuntu's default) may not work: install Chrome or Edge, or a Chromium that isn't a snap. TurboDL reads Instagram's pages in a hidden browser with a fresh profile of its own, deleted afterwards; your everyday browser and its profile are never used. "Sign in to Instagram" opens a separate browser window with its own profile: sign in there once. The session is saved in the data folder, sealed with a key kept in your system's credential store under "TurboDL (Rust preview)" (account "instagram-session-key"). On Linux without a Secret Service the session lasts only until TurboDL quits. Public profiles can be read without signing in, more slowly (each post is read from its own page); Saved needs a sign-in.

Video downloads: yt-dlp and Deno are fetched the first time you download a video and kept in the "tools" folder of the data folder (below). ffmpeg ships in this archive next to turbodl-app; keep it there. Its licence files are in the archive too: ffmpeg.exe.LICENSE and ffmpeg.exe.README on Windows, ffmpeg.LICENSE and ffmpeg.README on macOS, LICENSE.ffmpeg.txt on Linux, where it is BtbN's GPL build (https://github.com/BtbN/FFmpeg-Builds), which uses your system's glibc.

Command line: turbodl (turbodl.exe on Windows), next to turbodl-app in this archive, is the turbodl command with the regular TurboDL's commands, options, --json output and exit codes (run turbodl --help). It is not on your PATH, so it does not hide the regular TurboDL's command: run it from the folder you unpacked (.\turbodl.exe get <link> in PowerShell, turbodl.exe get <link> in cmd, ./turbodl get <link> on macOS and Linux) or by its full path. It finds the preview through api.json in the preview's data folder (below) and, once the preview has been opened once, starts it in the background when it is not running. The Python client (turbodl_client) reaches the regular TurboDL by default: to reach the preview, pass the preview's data folder, for example TurboDL(user_data=r"C:\Users\<you>\AppData\Roaming\TurboDL-rust"). The TURBODL_USER_DATA variable points the command and the Python client at another data folder, and a TurboDL they start uses it too: set to any folder but the preview's own, that TurboDL runs as a test copy (its Instagram sign-in lasts only until it quits, and it does not start with the computer). Settings' Command line section puts the command on your PATH only after the switch from the Electron app. macOS: open turbodl once the way you open turbodl-app (right-click, Open). Linux: chmod +x turbodl.

Telegram bot: the regular TurboDL's bot, off until you set it up in Settings (Telegram section) or with turbodl telegram token and turbodl telegram pair. The preview keeps its own bot settings: use a separate test bot in the preview until the switch from the Electron app, not the bot of your regular TurboDL. Two apps on one bot token get in each other's way: Telegram lets only one of them read the bot's messages (the other says "Another program is using this bot's token."), and the chat may be answered twice. The token is kept in the data folder, sealed with a key kept in your system's credential store under "TurboDL (Rust preview)" (account "telegram-token-key"); without a credential store it is a plain file only you can read. It is never shown: Settings, turbodl and the API only say whether one is saved and the bot's @name.

Fonts: turbodl-app carries a few symbols from Noto Sans Symbols 2 (SIL Open Font License 1.1); its licence is LICENSE.NotoSansSymbols2.txt in this archive.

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
3. Delete its data folder (see above). The Instagram session, the Telegram bot token and the browser-profiles folder are in it.
4. Windows only: delete the key HKEY_CURRENT_USER\Software\Classes\AppUserModelId\TurboDL.RustPreview (notifications).
5. If you signed in to Instagram (signing out in TurboDL removes it too): delete the "TurboDL (Rust preview)" entry, account "instagram-session-key", from your system's credential store. Windows: Credential Manager, Windows Credentials, the generic credential "instagram-session-key.TurboDL (Rust preview)". macOS: Keychain Access, the login keychain. Linux: your Secret Service keyring (for example Seahorse, "Passwords and Keys").
6. If you saved a Telegram bot token (removing the token in TurboDL leaves this entry): delete the "TurboDL (Rust preview)" entry, account "telegram-token-key", the same way (on Windows the generic credential "telegram-token-key.TurboDL (Rust preview)").

Report problems: https://github.com/AlperKutay/TurboDL/issues
