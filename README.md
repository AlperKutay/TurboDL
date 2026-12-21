# TurboDL

A download manager for Windows, macOS and Linux, inspired by IDM. It comes with a browser extension for Chrome, Edge, Brave, Opera, Vivaldi, Arc and Firefox.

## Features

- **Fast downloads** — files are split into parts and downloaded over several connections at once.
- **Resume** — unfinished downloads continue where they left off, even after a restart.
- **Browser integration** — clicking a download link hands it to TurboDL. If TurboDL is closed, the extension starts it.
- **Instagram** — posts, reels, stories and highlights from a link; your saved posts and collections; a profile's posts, highlights and tagged posts. Pick what you want, or back a collection or profile up into a folder, where later backups only save what is new. A profile backup chooses what it saves: posts, highlights and, with a sign-in, the posts the profile is tagged in; photos, videos or both. Ticking a kind later fills it in for older posts too. Public profiles and their highlights work without signing in; that is slower, as TurboDL reads each post from its own page, a few seconds apart: a 50-post profile takes a few minutes; a 1,000-post profile takes hours. Saved, current stories, posts Instagram shows only to signed-in visitors and private profiles still need a sign-in.
- **Telegram bot** — send TurboDL an Instagram username, a link or a `.txt` list of profiles from your phone; it downloads on the computer it runs on and reports back in the chat. Off until you set it up.
- **Video downloads** — a "⬇ TurboDL" button appears on videos. HLS/DASH streams are downloaded by TurboDL itself; for sites like YouTube, [yt-dlp](https://github.com/yt-dlp/yt-dlp) finds the video addresses. You choose the quality.
- **Queue and scheduler** — start downloads at a set time and shut down or sleep the computer when they finish.
- **Automatic sorting** — files go into Video, Music, Programs, Archives, Documents, Images and Other folders.
- **Clipboard** — copying a download link offers to download it.
- **Notifications** — TurboDL tells you when a download completes.

## Command line

The installed app comes with a `turbodl` command. Open **Settings → Command line → Install command line tool** to add it to your PATH (on macOS it asks for an administrator password to link it into `/usr/local/bin`; on Linux it links `turbodl` into `~/.local/bin`, with no password), then open a new terminal. On Linux, if `~/.local/bin` was not on your PATH before, log out and back in, or add `export PATH="$HOME/.local/bin:$PATH"` to `~/.profile`. **Remove** takes it away again. TurboDL starts by itself if it is not running.

```bash
turbodl get https://example.com/file.zip                    # download and wait until it finishes
turbodl get https://www.instagram.com/someone/              # a profile's posts
turbodl get https://www.instagram.com/someone/ --highlights # ... and its highlights
turbodl get https://www.instagram.com/someone/ --highlights-only
turbodl get https://www.instagram.com/someone/ --tagged --videos-only   # ... and the posts it is tagged in, videos only
turbodl get https://www.instagram.com/someone/saved/ --collection "Travel"   # a Saved collection (repeat the option, or use --all-collections)
turbodl get https://x.com/someone/status/123 --dir D:\Videos   # an X link into a folder
turbodl get --from-file profiles.txt --wait 2-5             # back up a list of profiles, one after another
turbodl posts https://www.instagram.com/someone/ --since 2026-01-01 --limit 20   # list a profile's posts, save nothing
turbodl add https://example.com/a.zip https://example.com/b.zip   # queue and return at once; prints the job ids
turbodl wait <id> [<id>...]                                 # wait until queued jobs finish
turbodl list                                                # all jobs
turbodl status <id>                                         # one job
turbodl cancel <id>                                         # cancel a job
turbodl instagram login | logout | status                   # the Instagram sign-in
turbodl instagram profile @someone                          # is a profile public or private?
turbodl telegram status | token | chat <id> | unpair | pair | on | off   # the Telegram bot
```

Other options for `get` and `add`: `--name <file>` (one link only), `--audio`, `--max-height <px>`. For Instagram profiles: `--no-posts` (needs `--highlights` or `--tagged`), `--tagged` (needs a sign-in), `--photos-only`, `--videos-only`. Run `turbodl --help` for the full list.

- Instagram downloads always go to TurboDL's Instagram folders, whatever `--dir` says.
- Profiles and highlights work without signing in, more slowly (each post is read from its own page). Posts Instagram shows only to signed-in visitors are skipped: the rest are saved, and the command ends with exit code 3. Saved, story links and private profiles need `turbodl instagram login`.
- A profile backup saves the posts by default. `--highlights` and `--tagged` add to them, `--no-posts` leaves them out, and `--photos-only` or `--videos-only` limits the kinds. Tagged posts go to `Instagram/<username>/Tagged` (or `Instagram/<username> · Tagged` when downloads aren't kept per account). Instagram shows the Tagged tab only to signed-in visitors: signed out, the rest is saved, the tagged part is skipped with a warning, and the command ends with exit code 3. A later run with more kinds ticked also fetches them for posts saved before.
- `turbodl posts <link>` lists an Instagram profile's or post's posts without saving anything: one line per post with its code, time and item count (`pinned`, `sign-in only` or `known` follow when they apply). `--since <ISO time>` (`2026-01-01`, read as UTC, or a time ending in `Z` or `+02:00`) stops at the first post taken at or before it that isn't pinned, past the first 3 positions: a profile can pin up to 3 posts at its top, so up to 3 older posts there are still listed. `--limit <n>` caps the posts listed. Tagged users are read signed out too. With `--json`, `posts` prints every event of the list (the job, its warnings and its end too), not only the posts. It doesn't reconnect: when TurboDL quits mid-list, it exits with code 5.
- `turbodl instagram profile <name>` says whether a profile is public or private, from the profile's own page: `@someone: public · 120 posts`, or `@someone: private`. It takes a name, an `@name` or a profile link, works signed out, and saves nothing. With `--json` it prints the app's answer as it is (see [Profiles in the API](#profiles-in-the-api)). It ends with exit code 0 for a profile, 3 when the session expired, 4 when Instagram asked TurboDL to slow down, 1 when the page showed nothing (the profile may not exist, or the page was too slow), and 2 for something that isn't a profile.
- `turbodl get --from-file <txt>` backs up the profiles a text file lists as TurboDL's profile list (see [Profile lists](#profile-lists)), following it until it ends. `--wait <min>-<max>` (or one number) is the wait between profiles in whole minutes, picked at random each time (default `2-5`; `0` for none). The save options are the profile ones above, sent as given: posts on, highlights only with `--highlights`, tagged only with `--tagged`. `--from-file` can't be combined with links. One line is printed per profile as it finishes (backed up, skipped or failed), then how the list ended. A line of the file that isn't a profile is warned about and left out. A finished list ends with exit code 1 when a profile failed (skipped ones are fine), 4 when Instagram asked TurboDL to slow down 3 times in a row, 3 when the session expired, and 6 when it was stopped in TurboDL (Continue it there); Ctrl+C stops the list (130). Only one list can be unfinished at a time.
- `--json` prints one JSON object per line, for scripts. For a list, one object per profile as it finishes, then `{"list": ...}`; the warnings about lines of the file are typed `{"type":"warning",...}` lines.
- Ctrl+C in `get`, `posts` or `wait` cancels the jobs it is waiting for; a second Ctrl+C gives up at once.

| Exit code | Meaning |
| --- | --- |
| 0 | Done |
| 1 | Failed |
| 2 | Usage mistake |
| 3 | Instagram sign-in needed, or some of a profile's posts are shown only to signed-in visitors (the rest were saved), or a post list ended with posts shown only to signed-in visitors |
| 4 | Instagram asked TurboDL to slow down |
| 5 | TurboDL could not be reached |
| 6 | Stopped in TurboDL or by another client |
| 130 | Ctrl+C |

### Local API

Other programs can use the same engine. While TurboDL runs it writes `api.json` in its user data folder (`%APPDATA%\TurboDL` on Windows, `~/Library/Application Support/TurboDL` on macOS, `~/.config/TurboDL` on Linux, or `$XDG_CONFIG_HOME/TurboDL` when that is set) with the port and an access token. Send requests to `127.0.0.1` on that port with the header `Authorization: Bearer <token>`: `POST /v1/jobs` starts a job, and `GET /v1/jobs/<id>/events` streams its progress as newline-delimited JSON. The API listens on this computer only; keep the token private. `GET /v1/info` lists `"features"`: `"posts"` when the app can list posts, `"profileOptions"` and `"tagged"` when profile jobs take the options below, `"profile"` when it can read one profile.

**Profile options.** A profile job takes `options.posts` (default `true`), `highlights` (`false`), `tagged` (`false`), `photos` (`true`) and `videos` (`true`). Refused with 400: `photos` and `videos` both off; nothing to save (`posts` off and neither `highlights` nor `tagged` on); `highlightsOnly` combined with `posts`; `postsOnly` combined with `posts`, `tagged`, `photos` or `videos`. Tagged posts need a sign-in: without one the posts and highlights are saved, the tagged part is skipped with the warning "Tagged posts need a sign-in to Instagram; they weren't saved.", and the job ends `done` with `limited`. A tagged page that can't be read ends the job `done` with a warning, and a dump of the page goes to `instagram-reports/` in the user data folder (the newest 5 are kept). These `*-tagged.json` dumps hold what Instagram showed your signed-in session, so don't share them publicly. Kinds ticked in a later job are fetched for older posts too.

**Post lists.** `POST /v1/jobs` with `options.postsOnly: true` lists a profile's or a post or reel link's posts and saves nothing. Optional `since` (`YYYY-MM-DD` as UTC, or a date-time with `Z` or `±HH:MM`), `limit` (1 to 100000) and `known` (up to 10000 shortcodes, sent back as stubs without being read). `postsOnly` can't be combined with `highlights`, `highlightsOnly`, `collections` or `allCollections` (400). Each post is an event:

```json
{"type":"post","post":{"code":"…","url":"…","takenAt":"2026-01-02T03:04:05.000Z","pinned":false,"owner":"…","caption":"…","taggedUsers":[],"items":[{"kind":"video","url":"…","mediaId":"…","width":1080,"height":1920,"duration":12.5}]}}
```

`takenAt` is an ISO time or `null`; `caption`, `signInOnly` and `known` appear only when they apply; an item's `kind` is `image` or `video`, and its `mediaId`, `width`, `height` and `duration` can be missing (reels signed out often have no `duration`). The list stops at the first post taken at or before `since` that isn't pinned, past the first 3 positions: a profile can pin up to 3 posts at its top, and Instagram doesn't always mark them (signed out, never), so up to 3 old posts at the top are sent. A post whose page shows nothing, read twice, is left out, counted in the job's `failedItems` and named in a warning. It ends with `done`; `done` with `limited` and a warning when some posts are shown only to signed-in visitors; or `failed` with `rateLimited`, `private`, `signInRequired` (the session expired, or a post link Instagram shows only to signed-in visitors), `unsupported` (stories, highlights, Saved and other sites) or `error` (also a profile or post link whose page showed nothing: it may not exist, or the page was too slow, so it isn't `notFound`). A list reads nothing until a client follows its events, and one nobody follows for 60 seconds is cancelled.

### Profiles in the API

`GET /v1/instagram/profiles/<name>` reads one profile from its own page and saves nothing. `<name>` is a name, an `@name` or a profile link, URL-encoded; anything else is refused with 400 and `{"error": "\"…\" isn't a profile."}`. It goes through a page of its own (the Profiles screen and its open profile are left alone), in the same pace as the app's other Instagram reads, and works signed out. It answers 200 with one of:

```json
{"type":"profile","profile":{"id":"528817151","username":"nasa","fullName":"NASA","isPrivate":false,"following":false,"postCount":4321,"picture":"https://…"},"limited":true}
{"type":"signedOut"}
{"type":"rateLimited"}
{"type":"failed","message":"Instagram showed nothing for @nasa: it may not exist, or the page was too slow."}
```

`isPrivate` is the profile's own flag, whether or not its posts can be seen: a private profile your account follows is still private. `following` is whether the signed-in account follows it (always `false` signed out); `postCount` and `picture` can be missing; `limited` is there when the profile was seen as signed-out visitors see it. `signedOut` means the session expired; `rateLimited` means Instagram asked TurboDL to slow down (or showed its login wall to a signed-out read), and nothing is asked of it for 2 minutes; a profile that doesn't exist reads as `failed`, as does a page that was too slow.

## Profile lists

**Back up a list…** on the Profiles screen backs up many Instagram profiles one after another. Choose a `.txt` file with one profile per line: a profile link (also the `/reels/` and `/tagged/` forms), `@name` or `name`. Blank lines and lines starting with `#` are skipped, a profile written twice is backed up once, and a list holds up to 1,000 profiles. Then choose what to save (Posts, Highlights, Tagged; Photos, Videos) and the wait between profiles: whole minutes, at least and at most, picked at random for each pause (0 and 0 means no wait). Tagged posts need a sign-in; profiles and highlights work without one.

- The list panel shows one row per profile: backed up (with the files and new files counts, and a warning if there was one), skipped (the profile is private, or "Instagram showed nothing for @name…", which is also what a name that doesn't exist looks like), or failed. While it waits, it counts down to the next profile.
- **Stop** stops the list at once, cancelling the profile being backed up (or the wait), and **Continue** runs that profile again, its backup going on from where it left off. **Close** removes the panel. A banner above an open profile shows the list's progress.
- When Instagram asks TurboDL to slow down, the list waits 15 minutes and tries the same profile again; after 3 slow-downs in a row it stops, and you can Continue later. Three profiles in a row that showed nothing count as a slow-down too; a profile that shows nothing again after that wait is skipped.
- When the Instagram session expires, the list stops: sign in, then Continue.
- After TurboDL restarts, an unfinished list shows as stopped, with Continue.
- TurboDL shows a notification when a list finishes or stops by itself.
- The list holds nothing during its waits: other downloads, other backups and API jobs run meanwhile. Only one list can be unfinished at a time.

The same list can be started from the command line (`turbodl get --from-file`), the API and Python.

### Lists in the API

`POST /v1/lists` with `{"profiles": [...], "options": {...}, "wait": {"min": 2, "max": 5}, "name": "..."}` starts a list and answers 201 with `{"list": ...}`. `profiles` are names, `@names` or profile links (up to 1,000). `options` takes `posts`, `highlights`, `tagged`, `photos` and `videos`. **A list's options default to posts and highlights on and tagged off, with photos and videos on. This differs from a single profile job, where highlights are off unless asked.** `wait` is in whole minutes (default 2 to 5), and `name` is what the app shows for the list (default `API list`). A bad field is refused with 400 and its name or a message.

- `GET /v1/lists/current` returns `{"list": ...}`, or `{"list": null}` when there is none. The list has a `state` (`running`, `waiting`, `slowedDown`, `stopped`, `signedOut`, `rateLimited` or `finished`) and `rows`, each with a `username`, a `state` (`waiting`, `running`, `done`, `skipped` or `failed`) and maybe a `note`, `files` and `fetched`.
- `POST /v1/lists/current/stop` stops it; `POST /v1/lists/current/continue` goes on from where it stopped (409 when it can't); `DELETE /v1/lists/current` closes it (409 when it can't).
- Starting a list while another is unfinished is refused with 409.
- `GET /v1/info` lists `"lists"` in `"features"` when the app has these routes.

## Telegram bot

TurboDL can take orders from your phone through a Telegram bot of your own, for example while it runs on a computer somewhere else. The bot is part of the app: it works while TurboDL runs, needs no open port (it asks Telegram for new messages), and is off until you set it up.

1. In Telegram, create a bot with [@BotFather](https://t.me/BotFather) (`/newbot`) and copy the token it gives you. Use a new bot for TurboDL, and one per computer: only one program at a time can read a bot's messages.
2. Save the token: **Settings → Telegram → Bot token**, or `turbodl telegram token`, which asks for it (or reads it piped on stdin), so it stays out of your shell history.
3. Pair your chat: **Pair** in Settings, or `turbodl telegram pair`. TurboDL shows a 6-digit code, valid for 10 minutes. Send `/start <code>` to your bot from your Telegram account: that chat is bound, and the bot turns on. If you know your chat id, you can bind it instead (the Chat field in Settings, or `turbodl telegram chat <id>`), then turn the bot on.

What the bot understands:

| You send | TurboDL |
| --- | --- |
| An Instagram username (`nasa`, `@nasa`) or profile link | Asks what to save (Posts, Highlights, Tagged, Photos, Videos, ticked as in the app), then backs the profile up when you press Start |
| Several usernames in one message, or a `.txt` file with one profile per line (up to 1 MB) | The same choices and the wait between profiles, then starts a [profile list](#profile-lists) |
| Any other link: an Instagram post, reel, story or highlight, YouTube, a file | Downloads it at once, at the best quality |
| `/status` | The version, the Instagram sign-in, the downloads the bot started and the list |
| `/stop` | A Stop button for each download the bot started, Stop list and Stop all |
| `/list` | The profile list's message again, with its buttons |
| `/help` | What the bot understands |

- Each download has one message that updates itself while it runs, then a short reply when it ends: the files saved and their folder (and what was left out, if anything), or why it failed. A list has one message that follows it (with Stop, Continue and Close), and TurboDL's own notice when the list finishes or stops by itself.
- Files stay on the computer running TurboDL, in its usual download folders. Telegram only gets status messages, never the files.
- The bot answers only the bound private chat. Messages and button presses from anyone else, and from groups, get no reply at all.
- Instagram Saved collections can't be backed up from Telegram yet; use the TurboDL app. The Instagram sign-in happens on that computer, in the app or with `turbodl instagram login`; the bot only says whether TurboDL is signed in.
- The bot shows only what it started, and the profile list, whoever started it.
- After TurboDL restarts, the bot says so in the messages of what was running: send a profile backup again (it skips what it already saved); a link's download goes on in TurboDL (send a link again only when the bot says it hadn't started yet); a list waits for Continue.
- The token is stored encrypted by the system (where it can't be, in a file only you can read) and never shown: Settings, `turbodl` and the API only tell whether one is saved and the bot's @name.

On the command line, `turbodl telegram status` shows the bot's state (`--json` for scripts), `token` saves or replaces the token, `chat <id>` binds a chat, `pair` shows a code and waits until a chat sends it, `unpair` unbinds the chat, and `on` and `off` turn the bot on and off. In the local API: `GET /v1/telegram`, and `POST /v1/telegram/token` (`{"token": "…"}`, or `null` to remove it), `/chat` (`{"chatId": 123}` or `null`), `/enabled` (`{"enabled": true}`) and `/pair`. `GET /v1/info` lists `"telegram"` in `"features"`.

## Python

`turbodl-client` is a small Python package (3.9 or newer, standard library only) for the same local API. TurboDL must be installed and opened once on this computer; after that the package starts it by itself when it is closed.

```bash
pip install "git+https://github.com/AlperKutay/TurboDL#subdirectory=clients/python"
```

```python
from turbodl_client import TurboDL, SignInRequired, read_profile_list

tdl = TurboDL()                      # TurboDL(user_data=None, start=True, timeout=30)
try:
    job = tdl.get("https://www.instagram.com/nasa/", highlights=True)    # waits; returns a Job
except SignInRequired as e:          # signed out: some posts are shown only to signed-in visitors
    job = e.job
print(job.files)

job = tdl.add("https://x.com/someone/status/123", dir=r"D:\Video")   # returns at once
for event in job.events():           # dicts, as the API sends them
    print(event)
job.wait()

posts = tdl.posts("https://www.instagram.com/nasa/", since="2026-01-01", limit=20)
for post in posts:
    print(post.code, post.taken_at, len(post.items))    # lists posts, saves nothing
print(posts.job.failed_items, posts.job.warnings)       # the posts whose page showed nothing

run = tdl.backup_profiles(read_profile_list("profiles.txt"), wait=(2, 5), highlights=True)   # TurboDL's profile list
print(run.wait()["state"])           # finished, stopped, rateLimited or signedOut

tdl.jobs(); tdl.job(job.id); tdl.cancel(job.id)
tdl.instagram_login(); tdl.instagram_logout(); tdl.info()
```

- Options are the command's, in snake_case: `dir`, `name`, `audio`, `max_height`, `highlights`, `highlights_only`, `posts`, `tagged`, `photos`, `videos`, `collections`, `all_collections`. For a profile, `posts`, `photos` and `videos` default to `True`, `tagged` to `False`; `get(url, tagged=True, videos=False)` saves the posts' photos and the tagged photos (needs a sign-in). A relative `dir` is resolved against the process's current working directory.
- `get()` and `Job.wait()` return the `Job` when it ends `done` and raise otherwise; a `limited` job (a profile saved without signing in, all but the posts Instagram shows only to signed-in visitors) ends `done` but still raises `SignInRequired`. The exceptions for how a job ended, and `AppNotReachable` when TurboDL quits during `get()`, `wait()` or `events()`, carry the job as `e.job`, with the files already saved. All derive from `TurboDLError`.
- `posts(url, since=None, limit=None, known=None)` is eager: it checks the app, starts the list and opens its events stream when called, and returns a `PostList`. Iterate it for `Post` objects: `code`, `url`, `taken_at` (aware UTC or `None`), `pinned`, `owner`, `caption`, `tagged_users`, `sign_in_only`, `known` and `items`, a list of `PostItem` (`kind`, `"image"` or `"video"`; `url`, `media_id`, `width`, `height`, `duration`). Its `job` is the `Job` being followed, kept up to date as the list runs: after the loop, `job.failed_items` counts the posts left out because their page showed nothing, and `job.warnings` says so. It doesn't reconnect: a stream that breaks raises `AppNotReachable`. The exceptions below are raised at the end (`SignInRequired` after all posts when some were shown only to signed-in visitors). `close()`, leaving the loop early or Ctrl+C cancels the job, before the first post too. An app older than 0.8.0 raises `TurboDLError("Update TurboDL to 0.8.0 or newer to list posts.")`.
- `backup_profiles(profiles, wait=(2, 5), *, posts=True, highlights=False, tagged=False, photos=True, videos=True, name=None)` starts [a profile list](#profile-lists) and returns a `ProfileListRun`. `profiles` is a list of names, `@names` or profile links; a single string raises `TypeError`. `wait` is the random wait between profiles in whole minutes, `(least, most)` or one number. Every option is sent as given, so highlights are off here unless you pass `highlights=True`. `read_profile_list(path)` reads a `.txt` as the app does (blank and `#` lines skipped, duplicates once) and raises `ValueError` naming every line that isn't a profile. On the run, `list` is the API's view of the list, `state` its state, `refresh()` reads it again, `stop()` stops it (continue it in TurboDL), and `wait(poll=2.0, timeout=None)` returns the list once it no longer goes on by itself. Nothing is raised for how it ended: look at `state` and at each row's `state`. Ctrl+C in `wait()` stops the list. An app older than 0.9.0 raises `TurboDLError("Update TurboDL to 0.9.0 or newer to back up a list of profiles.")`.
- `wait(timeout=...)` raises the built-in `TimeoutError` when the time is up and leaves the job running; `get()` waits as long as the job runs.

| Exception | Raised when |
| --- | --- |
| `SignInRequired` | Instagram needs a sign-in to save everything (also when some of a profile's posts are shown only to signed-in visitors) |
| `RateLimited` | The site asked TurboDL to slow down |
| `JobFailed` | The download failed (`reason` says why) |
| `Cancelled` | The job was stopped in TurboDL or by another client (`reason` is `"stopped"`), or by this process (`reason` is `None`) |
| `AppNotReachable` | TurboDL is not installed or opened yet, did not start in time, or quit while a job was running |

- Ctrl+C (`KeyboardInterrupt`) inside `get()` or `wait()` cancels the job, then raises again.
- The package finds TurboDL through `api.json` in its user data folder (`%APPDATA%\TurboDL` on Windows, `~/Library/Application Support/TurboDL` on macOS, `~/.config/TurboDL` on Linux). Pass `TurboDL(user_data="...")` or set the `TURBODL_USER_DATA` environment variable to use another folder.

## Download

Installers for Windows, macOS and Linux and the Firefox add-on are on the [Releases](https://github.com/AlperKutay/TurboDL/releases) page. TurboDL is written in Rust (`rust/` in this repository) since 0.14.0.

| File | For |
|---|---|
| `TurboDL-Setup-<version>.exe` | Windows 10/11 (x64). Installs for your user only, into `%LOCALAPPDATA%\Programs\TurboDL`, with no administrator rights. It is not signed: if Windows says "Windows protected your PC", choose **More info**, then **Run anyway**. |
| `TurboDL-<version>-arm64.dmg` | macOS on Apple Silicon. Signed and notarized: drag TurboDL to Applications. |
| `TurboDL-<version>-x64.dmg` | macOS on Intel. The same. |
| `TurboDL-<version>-amd64.deb` | Linux (x64): Ubuntu, Debian and other .deb systems |
| `TurboDL-<version>-x86_64.AppImage` | Linux (x64), any distribution, without installing |
| `TurboDL-Firefox-<version>.xpi` | the Firefox add-on |

TurboDL keeps its data (downloads list, settings, Instagram backups' records, the Telegram bot's settings) in its user data folder: `%APPDATA%\TurboDL` on Windows, `~/Library/Application Support/TurboDL` on macOS, `~/.config/TurboDL` on Linux (or `$XDG_CONFIG_HOME/TurboDL`). Uninstalling keeps it; delete it by hand to remove everything. The Instagram session and the Telegram bot token are sealed with keys kept in your system's credential store (Windows Credential Manager, macOS Keychain, a Secret Service keyring on Linux) under "TurboDL".

Instagram needs Google Chrome or Microsoft Edge installed (Chromium works too on macOS and Linux; a Snap Chromium may not): TurboDL reads Instagram's pages in a hidden browser with a profile of its own, never your everyday one, and "Sign in to Instagram" opens a separate window of it.

Notifications tell you when a download completes. Clicking one doesn't open the file yet; that comes back in a 0.14 update.

### Linux

TurboDL runs on Linux x64 with glibc 2.35 or newer: Ubuntu 22.04 or newer, Debian 12 or newer, and other distributions of that age. Older systems are not supported.

- **.deb**: `sudo apt install ./TurboDL-<version>-amd64.deb`. It installs to `/opt/TurboDL` (the program is `/opt/TurboDL/turbodl-app`, also `/usr/bin/turbodl-app`) and adds TurboDL to the app menu. It upgrades an installed TurboDL 0.13 or earlier in place. Remove it with `sudo apt remove turbodl`.
- **AppImage**: `chmod +x TurboDL-<version>-x86_64.AppImage`, then run it. It needs libfuse2 (`libfuse2` on Ubuntu 22.04, `libfuse2t64` on 24.04). After moving it or switching to a newer one, start it once from its new place, so the browser extension, `turbodl` and the start at login follow.

Notes:

- The program is `turbodl-app`; `turbodl` is the command-line tool.
- Message boxes need `zenity` (the .deb recommends it).
- TurboDL shows a tray icon where the desktop has an AppIndicator/StatusNotifier host (on GNOME, the AppIndicator extension). Without one, TurboDL shows its window even when it starts at login or with `--hidden`, and closing the window quits it (the old app stayed hidden). Enable the AppIndicator extension, or, to run it without a window (a server, a systemd unit), start `turbodl-app --headless`.
- Firefox or Chromium installed as a Snap may not be able to start TurboDL. Open it yourself then.
- Opera's Linux folder for the extension's connection to TurboDL has not been confirmed yet.
- Without a keyring, the Instagram sign-in lasts until TurboDL quits.
- TurboDL does not update itself; download new versions from Releases.

## Updating from 0.13 or earlier

0.14.0 replaces the Electron app with the Rust one. Your downloads list, settings and Instagram backups' records are kept, in the same data folder.

1. **Remove the Rust preview first**, if you tried it: quit it, turn off its start at login, delete its folder and its data folder (`TurboDL-rust`), as its `README.txt` says.
2. **Install 0.14.0 over the old TurboDL**:
   - Windows: run the new installer. It closes the old TurboDL, removes it with its own uninstaller (keeping your data) and installs the new one in `%LOCALAPPDATA%\Programs\TurboDL`, a new folder. Start Menu and desktop shortcuts are made again; a taskbar pin of the old app has to be pinned again. If the installer says the old TurboDL could not be removed, its uninstaller is missing: install TurboDL 0.13.0 again from its release page, then run the 0.14.0 installer.
   - macOS: drag TurboDL from the dmg to Applications and replace the old one.
   - Linux: `sudo apt install ./TurboDL-<version>-amd64.deb` (upgrades the `turbodl` package), or use the new AppImage.
3. **Start TurboDL once** after updating (the Windows installer does it for you). That first start takes the old data over and points the browser extension's connection and the `turbodl` command at the new app; until then the extension can't start TurboDL.
4. **Sign in to Instagram again** and **enter the Telegram bot token again** (Settings → Telegram, or `turbodl telegram token`): the old app's sealed session and token can't be read by the new one. TurboDL says so once, on its Instagram screens, on the first start ("TurboDL was updated. Sign in to Instagram once more and enter the Telegram bot token again."); a start in the tray or with `--headless` may not show it.

What else to know:

- The old app's stores as it left them are kept in `electron-backup` in the data folder. If anything of the takeover fails, `crash.log` in the data folder says what.
- If TurboDL says it "couldn't keep a copy of the old TurboDL's files (…)", it doesn't start until that file can be read: close the program holding it, or move the named file out of the TurboDL folder by hand (`crash.log` names it).
- A TurboDL 0.13 still running on the same data folder is refused: quit it first.
- A `turbodl` command of the old app that was running during the update keeps working until it ends; start TurboDL once more afterwards to update the command.
- **macOS: if TurboDL now opens its window at every login**, or starts at login with Start at login off, remove the old TurboDL entry in System Settings → General → Login Items.
- **Going back to 0.13.0**: on macOS, turn Start at login off in 0.14 first. Uninstall 0.14.0, install 0.13.0. To keep the old sign-in and token, in the data folder delete `instagram-session.bin` and `telegram-token.bin` if they exist (0.14's own files, which 0.13 can't read), then rename `instagram-session.electron.bin` to `instagram-session.bin` and `telegram-token.electron.bin` to `telegram-token.bin`. `electron-backup` holds the old app's stores from before the switch, if you want them back as they were. Updating to 0.14 again takes the folder over again, but `electron-backup` keeps only the first switch's copy.

## Build from source

You need Rust (stable, 1.99 or newer), Node.js 22 or newer, pnpm 11 and git. On Linux, also `pkg-config`, `cmake`, `libxkbcommon-dev` and `libwayland-dev`.

```bash
pnpm install                          # the extension's tools and ffmpeg (ffmpeg-static) for Windows and macOS
node scripts/fetch-ffmpeg.mjs         # Linux only: BtbN's ffmpeg, checked against its SHA-256 list
pnpm build                            # the extension, then cargo build --release (rust/target/release)
```

`rust/target/release/turbodl-app` is the app and `turbodl` the command; a release build looks for `ffmpeg` and `extension/` next to them. The packages are made by the scripts in `rust/packaging/` (Inno Setup on Windows, `bundle.sh` and `package.sh` on macOS, cargo-deb and `appimage.sh` on Linux), as `.github/workflows/release.yml` runs them.

Debug builds (`cargo run`) use their own data folder (`TurboDL-dev`), so they never touch an installed TurboDL's; they find ffmpeg in `node_modules/ffmpeg-static` (after `pnpm install` at the root) or, on Linux, in `build/ffmpeg-linux` (after `node scripts/fetch-ffmpeg.mjs`). Pass `--port` (`pnpm dev` uses 47124) when an installed TurboDL holds port 47123.

### Browser extension

Chrome, Edge, Brave, Opera, Vivaldi and Arc:

1. In TurboDL, open **Settings → Install the browser extension…**. The extension is copied to `Documents/TurboDL Extension`.
2. Open the browser's extensions page: `chrome://extensions` (Chrome, Brave, Vivaldi, Arc), `edge://extensions` (Edge) or `opera://extensions` (Opera).
3. Turn on **Developer mode** and click **Load unpacked**.
4. Choose the `TurboDL Extension` folder.

Firefox: open the `.xpi` file from the [Releases](https://github.com/AlperKutay/TurboDL/releases) page in Firefox. Regular Firefox only installs add-ons signed by Mozilla; an unsigned build works in Firefox Developer Edition, Nightly and ESR with `xpinstall.signatures.required` set to `false`.

Open TurboDL once after installing; from then on the extension can start it.

Safari is not supported.

## Development

```bash
pnpm dev         # the extension, then the app in a debug build (data folder TurboDL-dev, port 47124)
pnpm test:rust   # the app's tests (cargo test in rust/)
pnpm test        # the extension's and the shared package's tests
pnpm test:python # the Python client's tests
pnpm typecheck   # type check
pnpm e2e         # the extension's end-to-end tests (needs: pnpm --filter @turbodl/extension exec playwright install chromium)
```

## Project structure

```
rust/crates/core   the engine: downloads, video, Instagram, jobs API, Telegram bot, settings and stores
rust/crates/app    the app (turbodl-app: window, tray, browser connection) and the turbodl command
rust/crates/cli    the command line's parsing and client
rust/packaging     installers and packages per OS
apps/extension     browser extension (Manifest V3)
packages/shared    code shared by the extension (and the old app)
clients/python     the Python client
apps/desktop       the Electron app up to 0.13, kept for reference for one release; not built
```

## Notes

- yt-dlp and Deno are downloaded on first use. ffmpeg is bundled: [ffmpeg-static](https://github.com/eugeneware/ffmpeg-static)'s on Windows and macOS, [BtbN's FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) on Linux (its licence ships next to it). These tools have their own licenses.
- DRM-protected videos cannot be downloaded. Respect the terms of the sites you download from.
- Signed in, Instagram features use your own Instagram session (stored encrypted). TurboDL paces its requests and stops when Instagram asks it to slow down, but Instagram may still limit accounts (or, signed out, this computer) that download a lot.
- TurboDL is not affiliated with Internet Download Manager.

## License

[MIT](LICENSE)
