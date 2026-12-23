//! The command line as `turbodl` reads it (port of `apps/desktop/test/cli/args.test.ts`).

use std::path::PathBuf;

use turbodl_cli::args::{
    Command, InstagramAction, JobsCommand, ListCommand, TelegramAction, help, help_text,
    parse_args, parse_args_with,
};
use turbodl_core::instagram::options::{JobOptions, ProfileSaveOptions, TAGGED_AVAILABLE};
use turbodl_core::instagram::profile_list::ListWait;

fn cwd() -> PathBuf {
    std::env::temp_dir().join("work")
}

fn args(argv: &[&str]) -> Vec<String> {
    argv.iter().map(|a| a.to_string()).collect()
}

fn parse(argv: &[&str]) -> Result<Command, String> {
    parse_args(&args(argv), &cwd())
}

fn parse_tagged(argv: &[&str], tagged: bool) -> Result<Command, String> {
    parse_args_with(&args(argv), &cwd(), tagged)
}

fn err(argv: &[&str]) -> String {
    parse(argv).expect_err("a usage mistake")
}

fn jobs(command: Result<Command, String>) -> JobsCommand {
    match command {
        Ok(Command::Get(c) | Command::Add(c)) => c,
        other => panic!("not get or add: {other:?}"),
    }
}

fn list(command: Result<Command, String>) -> ListCommand {
    match command {
        Ok(Command::ProfileList(c)) => c,
        other => panic!("not a list: {other:?}"),
    }
}

fn get(urls: &[&str]) -> JobsCommand {
    JobsCommand {
        urls: urls.iter().map(|u| u.to_string()).collect(),
        dir: None,
        name: None,
        options: JobOptions::default(),
        json: false,
    }
}

fn resolved(parts: &[&str]) -> String {
    let mut path = cwd();
    for part in parts {
        path.push(part);
    }
    path.to_string_lossy().into_owned()
}

// --- commands ---

#[test]
fn reads_get_and_add() {
    assert_eq!(
        parse(&["get", "https://a/x", "https://a/y"]),
        Ok(Command::Get(get(&["https://a/x", "https://a/y"])))
    );
    assert_eq!(
        parse(&["add", "https://a/x"]),
        Ok(Command::Add(get(&["https://a/x"])))
    );
}

#[test]
fn reads_list_status_wait_cancel() {
    assert_eq!(parse(&["list"]), Ok(Command::List { json: false }));
    assert_eq!(
        parse(&["status", "j1"]),
        Ok(Command::Status {
            id: "j1".into(),
            json: false
        })
    );
    assert_eq!(
        parse(&["wait", "a", "b"]),
        Ok(Command::Wait {
            ids: vec!["a".into(), "b".into()],
            json: false
        })
    );
    assert_eq!(
        parse(&["cancel", "a"]),
        Ok(Command::Cancel {
            ids: vec!["a".into()],
            json: false
        })
    );
}

#[test]
fn reads_instagram_actions() {
    for (word, action) in [
        ("login", InstagramAction::Login),
        ("logout", InstagramAction::Logout),
        ("status", InstagramAction::Status),
    ] {
        assert_eq!(
            parse(&["instagram", word]),
            Ok(Command::Instagram {
                action,
                json: false
            })
        );
    }
}

#[test]
fn reads_help_and_version() {
    for a in [&[][..], &["-h"], &["--help"], &["help"]] {
        assert_eq!(parse(a), Ok(Command::Help), "{a:?}");
    }
    for a in [&["-v"][..], &["--version"]] {
        assert_eq!(parse(a), Ok(Command::Version), "{a:?}");
    }
}

#[test]
fn accepts_json_anywhere() {
    assert_eq!(parse(&["--json", "list"]), Ok(Command::List { json: true }));
    assert_eq!(
        parse(&["status", "--json", "j1"]),
        Ok(Command::Status {
            id: "j1".into(),
            json: true
        })
    );
    assert!(jobs(parse(&["get", "https://a/x", "--json"])).json);
    assert_eq!(
        parse(&["instagram", "status", "--json"]),
        Ok(Command::Instagram {
            action: InstagramAction::Status,
            json: true
        })
    );
}

// --- options ---

#[test]
fn resolves_dir_against_cwd() {
    assert_eq!(
        jobs(parse(&["get", "u", "-d", "rel"])).dir,
        Some(resolved(&["rel"]))
    );
    assert_eq!(
        jobs(parse(&["get", "u", "--dir=x"])).dir,
        Some(resolved(&["x"]))
    );
    assert_eq!(
        jobs(parse(&["get", "u", "--dir", "x"])).dir,
        Some(resolved(&["x"]))
    );
}

#[test]
fn resolves_dir_as_node_path_resolve_does() {
    // `..` and `.` are taken away, and the separators are the system's
    assert_eq!(
        jobs(parse(&["get", "u", "--dir", "a/./b/../c/"])).dir,
        Some(resolved(&["a", "c"]))
    );
    let parent = cwd().parent().unwrap().join("up");
    assert_eq!(
        jobs(parse(&["get", "u", "--dir", "../up"])).dir,
        Some(parent.to_string_lossy().into_owned())
    );
    let absolute = std::env::temp_dir().join("elsewhere");
    let given = absolute.to_string_lossy().into_owned();
    assert_eq!(jobs(parse(&["get", "u", "--dir", &given])).dir, Some(given));
}

#[cfg(windows)]
#[test]
fn resolves_a_drive_relative_dir_as_node_path_resolve_does() {
    use std::path::{Component, Path};
    let cwd = cwd();
    let Some(Component::Prefix(drive)) = cwd.components().next() else {
        panic!("no drive in {cwd:?}");
    };
    let drive = drive.as_os_str().to_string_lossy().into_owned();
    // on cwd's drive: read in cwd, any case
    for d in [drive.to_uppercase(), drive.to_lowercase()] {
        assert_eq!(
            jobs(parse(&["get", "u", "--dir", &format!("{d}foo")])).dir,
            Some(resolved(&["foo"]))
        );
    }
    // another drive: at its root
    let other = if drive.starts_with('Q') { "R:" } else { "Q:" };
    assert_eq!(
        jobs(parse(&["get", "u", "--dir", &format!("{other}foo\\bar")])).dir,
        Some(
            Path::new(&format!("{other}\\foo\\bar"))
                .to_string_lossy()
                .into_owned()
        )
    );
    // a leading backslash keeps cwd's drive
    assert_eq!(
        jobs(parse(&["get", "u", "--dir", "\\top"])).dir,
        Some(format!("{drive}\\top"))
    );
}

#[test]
fn reads_job_options() {
    assert_eq!(
        parse(&[
            "get",
            "u",
            "--name",
            "f.mp4",
            "--audio",
            "--max-height",
            "720",
            "--highlights"
        ]),
        Ok(Command::Get(JobsCommand {
            name: Some("f.mp4".into()),
            options: JobOptions {
                audio: Some(true),
                max_height: Some(720),
                highlights: Some(true),
                ..JobOptions::default()
            },
            ..get(&["u"])
        }))
    );
    let o = jobs(parse(&[
        "add",
        "u",
        "--max-height=1080",
        "--highlights-only",
    ]))
    .options;
    assert_eq!((o.max_height, o.highlights_only), (Some(1080), Some(true)));
    let o = jobs(parse(&["add", "u", "--all-collections"])).options;
    assert_eq!(o.all_collections, Some(true));
}

#[test]
fn collects_repeated_collection() {
    let o = jobs(parse(&["get", "u", "--collection", "a", "--collection=b"])).options;
    assert_eq!(o.collections, Some(vec!["a".to_string(), "b".to_string()]));
}

#[test]
fn takes_the_last_of_a_repeated_value() {
    let c = jobs(parse(&[
        "get", "u", "--name", "a", "--name=b", "-d", "x", "--dir", "y",
    ]));
    assert_eq!(c.name.as_deref(), Some("b"));
    assert_eq!(c.dir, Some(resolved(&["y"])));
}

// --- errors ---

#[test]
fn rejects_unknown_commands_and_options() {
    assert_eq!(err(&["frob"]), r#"unknown command "frob""#);
    assert_eq!(err(&["list", "--frob"]), r#"unknown option "--frob""#);
    assert_eq!(err(&["get", "u", "-z"]), r#"unknown option "-z""#);
    // a flag takes no value, and `-d=x` is no option
    assert_eq!(err(&["list", "--json=1"]), r#"unknown option "--json=1""#);
    assert_eq!(err(&["get", "u", "-d=x"]), r#"unknown option "-d=x""#);
}

#[test]
fn rejects_missing_values() {
    assert_eq!(err(&["get", "u", "--dir"]), "--dir needs a value");
    assert_eq!(err(&["get", "u", "-d"]), "-d needs a value");
    assert_eq!(
        err(&["get", "u", "--name", "--json"]),
        "--name needs a value"
    );
}

#[test]
fn rejects_bad_link_counts() {
    assert_eq!(err(&["get"]), "get needs at least one link");
    assert_eq!(err(&["add", "--json"]), "add needs at least one link");
    assert_eq!(
        err(&["get", "a", "b", "--name", "x"]),
        "--name takes a single link"
    );
}

#[test]
fn rejects_bad_option_values_and_conflicts() {
    for v in ["0", "-3", "abc", "7.5", "1e3", "", "١٢"] {
        assert_eq!(
            err(&["get", "u", &format!("--max-height={v}")]),
            "--max-height needs a whole number of pixels",
            "{v}"
        );
    }
    assert_eq!(
        err(&["get", "u", "--highlights", "--highlights-only"]),
        "--highlights and --highlights-only can't both be set"
    );
    assert_eq!(
        err(&["get", "u", "--collection", "a", "--all-collections"]),
        "--collection and --all-collections can't both be set"
    );
}

#[test]
fn maps_the_profile_save_options() {
    let o = jobs(parse(&["get", "u", "--no-posts", "--highlights"])).options;
    assert_eq!((o.posts, o.highlights), (Some(false), Some(true)));
    assert_eq!(
        jobs(parse(&["add", "u", "--tagged"])).options.tagged,
        Some(true)
    );
    let o = jobs(parse(&["add", "u", "--no-posts", "--tagged"])).options;
    assert_eq!((o.posts, o.tagged), (Some(false), Some(true)));
    assert_eq!(
        jobs(parse(&["get", "u", "--photos-only"])).options,
        JobOptions {
            videos: Some(false),
            ..JobOptions::default()
        }
    );
    assert_eq!(
        jobs(parse(&["get", "u", "--videos-only"])).options,
        JobOptions {
            photos: Some(false),
            ..JobOptions::default()
        }
    );
    let only = jobs(parse(&["get", "u", "--no-posts", "--highlights-only"])).options;
    assert_eq!(only.highlights_only, Some(true));
    assert_eq!(only.posts, None);
}

#[test]
fn rejects_bad_profile_save_option_combinations() {
    assert_eq!(
        err(&["get", "u", "--photos-only", "--videos-only"]),
        "--photos-only and --videos-only can't both be set"
    );
    assert_eq!(
        err(&["get", "u", "--no-posts"]),
        "--no-posts needs --highlights or --tagged"
    );
}

#[test]
fn rejects_bad_ids_and_instagram_actions() {
    assert_eq!(err(&["status"]), "status needs one job id");
    assert_eq!(err(&["status", "a", "b"]), "status needs one job id");
    assert_eq!(err(&["wait"]), "wait needs a job id");
    assert_eq!(err(&["cancel"]), "cancel needs a job id");
    assert_eq!(
        err(&["instagram"]),
        "instagram needs login, logout, status or profile"
    );
    assert_eq!(
        err(&["instagram", "nope"]),
        "instagram needs login, logout, status or profile"
    );
    for argv in [
        &["instagram", "profile"][..],
        &["instagram", "profile", "a", "b"],
    ] {
        assert_eq!(
            err(argv),
            "instagram profile needs one name or profile link",
            "{argv:?}"
        );
    }
}

#[test]
fn reads_instagram_profile_with_its_name_or_link_as_typed() {
    for typed in [
        "nasa",
        "@NASA",
        "https://www.instagram.com/nasa/",
        "not a name",
    ] {
        assert_eq!(
            parse(&["instagram", "profile", typed]),
            Ok(Command::InstagramProfile {
                username: typed.into(),
                json: false,
            })
        );
    }
    let json = parse(&["instagram", "profile", "nasa", "--json"]).unwrap();
    assert_eq!(
        json,
        Command::InstagramProfile {
            username: "nasa".into(),
            json: true,
        }
    );
    assert!(json.json());
    assert!(help().contains(
        "  instagram profile <name>\n                         Show whether a profile is public or private\n"
    ));
}

#[test]
fn takes_a_lone_dash_as_a_word() {
    assert_eq!(err(&["-"]), r#"unknown command "-""#);
    assert_eq!(jobs(parse(&["get", "-"])).urls, vec!["-".to_string()]);
}

// --- tagged posts, on or off in this version ---

#[test]
fn takes_tagged_and_lists_it_while_tagged_posts_are_available() {
    // this version has them (TS `expect(TAGGED_AVAILABLE).toBe(true)`)
    assert_eq!(help(), help_text(TAGGED_AVAILABLE));
    const { assert!(TAGGED_AVAILABLE) };
    assert_eq!(
        jobs(parse_tagged(&["get", "u", "--tagged"], true))
            .options
            .tagged,
        Some(true)
    );
    assert!(help_text(true).contains("--tagged"));
    assert_eq!(help_text(true), help());
}

#[test]
fn refuses_tagged_as_a_usage_mistake_and_leaves_it_out_of_the_help_when_they_arent() {
    let off = |argv: &[&str]| parse_tagged(argv, false);
    assert_eq!(
        off(&["get", "u", "--tagged"]),
        Err("--tagged isn't available in this version".into())
    );
    assert_eq!(
        off(&["add", "u", "--no-posts", "--tagged"]),
        Err("--tagged isn't available in this version".into())
    );
    assert_eq!(
        off(&["get", "u", "--no-posts"]),
        Err("--no-posts needs --highlights".into())
    );
    let o = jobs(off(&["get", "u", "--no-posts", "--highlights"])).options;
    assert_eq!((o.posts, o.highlights), (Some(false), Some(true)));
    assert!(!help_text(false).contains("--tagged"));
    assert!(help_text(false).contains("--no-posts"));
}

// --- the help ---

#[test]
fn lists_every_command_and_option() {
    let help = help();
    for word in [
        "get",
        "add",
        "list",
        "status",
        "wait",
        "cancel",
        "instagram",
        "help",
        "--dir",
        "--name",
        "--audio",
        "--max-height",
        "--highlights",
        "--highlights-only",
        "--no-posts",
        "--tagged",
        "--photos-only",
        "--videos-only",
        "--collection",
        "--all-collections",
        "--json",
        "--version",
    ] {
        assert!(help.contains(word), "{word}");
    }
}

#[test]
fn is_the_ts_help() {
    assert_eq!(
        help(),
        "Usage: turbodl <command> [options]

Commands:
  get <link...>          Download the links and wait until they finish
  add <link...>          Queue the links and return at once
  posts <link>           List an Instagram profile's or post's posts, saving nothing
  list                   List the jobs
  status <id>            Show one job
  wait <id...>           Wait until the jobs finish
  cancel <id...>         Cancel the jobs
  instagram login        Sign in to Instagram
  instagram logout       Sign out of Instagram
  instagram status       Show the Instagram sign-in state
  instagram profile <name>
                         Show whether a profile is public or private
  telegram status        Show the Telegram bot's state
  telegram token         Set the bot token (typed, or piped on stdin)
  telegram chat <id>     Bind the bot to this chat id
  telegram pair          Show a code to send the bot, and wait until it's paired
  telegram unpair        Unbind the chat
  telegram on|off        Turn the bot on or off
  help                   Show this text

Options (get and add):
  -d, --dir <folder>     Save into this folder
  --name <file>          Name the file (one link only)
  --audio                Download the audio only
  --max-height <px>      Pick a video of at most this height
  --highlights           Include highlights (Instagram profiles)
  --highlights-only      Download only the highlights
  --no-posts             Leave out the profile's own posts (Instagram profiles)
  --tagged               Include the posts the profile is tagged in (needs a sign-in)
  --photos-only          Save photos only (Instagram profiles)
  --videos-only          Save videos only (Instagram profiles)
  --collection <name>    Download a Saved collection (repeatable)
  --all-collections      Download every Saved collection

Options (get only):
  --from-file <txt>      Back up the Instagram profiles listed in a .txt, one after another
  --wait <min>-<max>     Minutes to wait between those profiles, at random (default 2-5)

Options (posts):
  --since <time>         Stop at the first post taken at or before this ISO 8601
                         time (up to 3 older posts at the top are still listed)
  --limit <n>            At most this many posts (1 to 100000)

Options (every command):
  --json                 Print JSON instead of text
  -h, --help             Show this text
  -v, --version          Show the version

Exit codes: 0 ok, 1 failed, 2 usage, 3 sign-in needed, 4 rate limited,
5 app unreachable, 6 stopped, 130 interrupted.
"
    );
}

// --- get --from-file ---

const WAIT: &str = "Waits are whole minutes from 0 to 1440, the most at least the least.";
const ALL: ProfileSaveOptions = ProfileSaveOptions {
    posts: true,
    highlights: false,
    tagged: false,
    photos: true,
    videos: true,
};

#[test]
fn reads_a_list_of_profiles_with_every_save_option_and_the_default_wait() {
    assert_eq!(
        parse(&["get", "--from-file", "list.txt"]),
        Ok(Command::ProfileList(ListCommand {
            file: cwd().join("list.txt"),
            wait: ListWait { min: 2, max: 5 },
            options: ALL,
            json: false,
        }))
    );
    let c = list(parse(&["get", "--from-file=sub/l.txt", "--json"]));
    assert_eq!(c.file, cwd().join("sub").join("l.txt"));
    assert!(c.json);
}

#[test]
fn reads_wait_as_min_max_or_a_single_number_of_minutes() {
    let wait = |argv: &[&str]| list(parse(argv)).wait;
    assert_eq!(
        wait(&["get", "--from-file", "l.txt", "--wait", "3"]),
        ListWait { min: 3, max: 3 }
    );
    assert_eq!(
        wait(&["get", "--from-file", "l.txt", "--wait=0-10"]),
        ListWait { min: 0, max: 10 }
    );
    assert_eq!(
        wait(&["get", "--from-file", "l.txt", "--wait", "1440"]),
        ListWait {
            min: 1440,
            max: 1440
        }
    );
}

#[test]
fn answers_a_bad_wait_with_the_apps_own_message() {
    for w in [
        "5-2",
        "1441",
        "0-1441",
        "abc",
        "1.5",
        "2-",
        "-3",
        "2-5-7",
        "",
        "99999999999",
        "٣",
    ] {
        assert_eq!(
            err(&["get", "--from-file", "l.txt", &format!("--wait={w}")]),
            WAIT,
            "{w}"
        );
    }
}

#[test]
fn sends_every_save_option_from_the_flags_highlights_only_when_asked() {
    let options = |flags: &[&str]| {
        let mut argv = vec!["get", "--from-file", "l.txt"];
        argv.extend_from_slice(flags);
        list(parse(&argv)).options
    };
    assert_eq!(
        options(&["--highlights"]),
        ProfileSaveOptions {
            highlights: true,
            ..ALL
        }
    );
    assert_eq!(
        options(&["--highlights-only"]),
        ProfileSaveOptions {
            posts: false,
            highlights: true,
            ..ALL
        }
    );
    assert_eq!(
        options(&["--no-posts", "--highlights-only"]),
        ProfileSaveOptions {
            posts: false,
            highlights: true,
            ..ALL
        }
    );
    assert_eq!(
        options(&["--no-posts", "--tagged", "--photos-only"]),
        ProfileSaveOptions {
            posts: false,
            tagged: true,
            videos: false,
            ..ALL
        }
    );
    assert_eq!(
        options(&["--videos-only"]),
        ProfileSaveOptions {
            photos: false,
            ..ALL
        }
    );
}

#[test]
fn keeps_the_save_options_own_refusals() {
    assert_eq!(
        err(&["get", "--from-file", "l.txt", "--no-posts"]),
        "--no-posts needs --highlights or --tagged"
    );
    assert_eq!(
        err(&[
            "get",
            "--from-file",
            "l.txt",
            "--photos-only",
            "--videos-only"
        ]),
        "--photos-only and --videos-only can't both be set"
    );
    assert_eq!(
        parse_tagged(&["get", "--from-file", "l.txt", "--tagged"], false),
        Err("--tagged isn't available in this version".into())
    );
}

#[test]
fn refuses_links_and_the_options_that_arent_a_lists() {
    assert_eq!(
        err(&[
            "get",
            "https://www.instagram.com/nasa/",
            "--from-file",
            "l.txt"
        ]),
        "--from-file can't be combined with links"
    );
    for (flag, value) in [
        ("--dir", Some("out")),
        ("-d", Some("out")),
        ("--name", Some("x")),
        ("--audio", None),
        ("--max-height", Some("720")),
        ("--collection", Some("a")),
        ("--all-collections", None),
    ] {
        let shown = if flag == "-d" { "--dir" } else { flag };
        let mut argv = vec!["get", "--from-file", "l.txt", flag];
        argv.extend(value);
        assert_eq!(
            err(&argv),
            format!("--from-file can't be combined with {shown}")
        );
    }
}

#[test]
fn takes_from_file_with_get_only_and_wait_with_from_file_only() {
    assert_eq!(
        err(&["add", "--from-file", "l.txt"]),
        "--from-file works only with get"
    );
    assert_eq!(
        err(&["get", "https://a/x", "--wait", "3"]),
        "--wait needs --from-file"
    );
    assert_eq!(err(&["get", "--from-file"]), "--from-file needs a value");
}

#[test]
fn lists_from_file_and_wait_in_the_help() {
    let help = help();
    assert!(help.contains(
        "  --from-file <txt>      Back up the Instagram profiles listed in a .txt, one after another\n"
    ));
    assert!(help.contains(
        "  --wait <min>-<max>     Minutes to wait between those profiles, at random (default 2-5)\n"
    ));
}

// --- posts ---

#[test]
fn parses_posts_with_since_and_limit() {
    assert_eq!(
        parse(&[
            "posts",
            "https://www.instagram.com/someone/",
            "--since",
            "2026-01-02",
            "--limit",
            "25",
            "--json"
        ]),
        Ok(Command::Posts {
            url: "https://www.instagram.com/someone/".into(),
            since: Some("2026-01-02T00:00:00.000Z".into()),
            limit: Some(25),
            json: true,
        })
    );
    assert_eq!(
        parse(&["posts", "https://a/x"]),
        Ok(Command::Posts {
            url: "https://a/x".into(),
            since: None,
            limit: None,
            json: false,
        })
    );
}

#[test]
fn posts_takes_exactly_one_link() {
    assert_eq!(err(&["posts"]), "posts takes one link");
    assert_eq!(
        err(&["posts", "https://a/x", "https://a/y"]),
        "posts takes one link"
    );
}

#[test]
fn rejects_a_bad_since() {
    for since in ["yesterday", "2026-13-01", "2026-01-01T10:00"] {
        assert_eq!(
            err(&["posts", "https://a/x", "--since", since]),
            "--since needs an ISO time",
            "{since}"
        );
    }
}

#[test]
fn rejects_a_bad_limit() {
    for limit in ["0", "-1", "1.5", "abc", "100001", "0100", "1000000", "١"] {
        assert_eq!(
            err(&["posts", "https://a/x", &format!("--limit={limit}")]),
            "--limit needs a whole number from 1 to 100000",
            "{limit}"
        );
    }
    let limit = |l: &str| match parse(&["posts", "u", "--limit", l]) {
        Ok(Command::Posts { limit, .. }) => limit,
        other => panic!("{other:?}"),
    };
    assert_eq!(limit("100000"), Some(100_000));
    assert_eq!(limit("1"), Some(1));
}

#[test]
fn lists_posts_in_the_help() {
    assert!(help().contains("posts <link>"));
    assert!(help().contains("--since"));
}

// --- telegram ---

fn telegram(action: TelegramAction, json: bool) -> Result<Command, String> {
    Ok(Command::Telegram { action, json })
}

#[test]
fn reads_the_telegram_actions() {
    for (word, action) in [
        ("status", TelegramAction::Status),
        ("token", TelegramAction::Token),
        ("pair", TelegramAction::Pair),
        ("unpair", TelegramAction::Unpair),
        ("on", TelegramAction::On),
        ("off", TelegramAction::Off),
    ] {
        assert_eq!(
            parse(&["telegram", word]),
            telegram(action, false),
            "{word}"
        );
    }
    assert_eq!(
        parse(&["telegram", "status", "--json"]),
        telegram(TelegramAction::Status, true)
    );
}

#[test]
fn reads_a_chat_id() {
    assert_eq!(
        parse(&["telegram", "chat", "123"]),
        telegram(TelegramAction::Chat(123), false)
    );
    assert_eq!(
        parse(&["telegram", "chat", "123", "--json"]),
        telegram(TelegramAction::Chat(123), true)
    );
    // the largest whole number JavaScript holds exactly
    assert_eq!(
        parse(&["telegram", "chat", "9007199254740991"]),
        telegram(TelegramAction::Chat(9_007_199_254_740_991), false)
    );
}

#[test]
fn rejects_a_chat_id_that_is_not_a_whole_number_above_0() {
    for bad in [
        &["chat"][..],
        &["chat", "abc"],
        &["chat", "1.5"],
        &["chat", "0"],
        &["chat", "12", "13"],
        &["chat", "99999999999999999999"],
        // beyond the TS: past 2^53 - 1, digits other than ASCII, a sign, a leading zero
        &["chat", "9007199254740992"],
        &["chat", "١٢٣"],
        &["chat", "+5"],
        &["chat", "05"],
    ] {
        let argv: Vec<&str> = ["telegram"].iter().chain(bad).copied().collect();
        assert_eq!(
            err(&argv),
            "telegram chat needs a chat id (a whole number)",
            "{bad:?}"
        );
    }
}

#[test]
fn rejects_a_missing_or_unknown_telegram_action() {
    for argv in [
        &["telegram"][..],
        &["telegram", "nope"],
        &["telegram", "status", "extra"],
    ] {
        assert_eq!(
            err(argv),
            "telegram needs status, token, chat, unpair, pair, on or off",
            "{argv:?}"
        );
    }
}

#[test]
fn has_telegram_in_the_help_text() {
    let help = help();
    for line in [
        "  telegram status        Show the Telegram bot's state\n",
        "  telegram token         Set the bot token (typed, or piped on stdin)\n",
        "  telegram chat <id>     Bind the bot to this chat id\n",
        "  telegram pair          Show a code to send the bot, and wait until it's paired\n",
        "  telegram unpair        Unbind the chat\n",
        "  telegram on|off        Turn the bot on or off\n",
    ] {
        assert!(help.contains(line), "{line}");
    }
}

#[test]
fn refuses_the_options_a_command_has_no_use_for() {
    let link = "https://www.instagram.com/nasa/";
    for (argv, message) in [
        (
            vec!["get", link, "--limit", "5"],
            "get doesn't take --limit",
        ),
        (
            vec!["add", link, "--since=2026-01-02"],
            "add doesn't take --since",
        ),
        (
            vec!["get", "--from-file", "l.txt", "--limit", "5"],
            "get doesn't take --limit",
        ),
        (vec!["posts", link, "-d", "out"], "posts doesn't take --dir"),
        (
            vec!["posts", link, "--photos-only"],
            "posts doesn't take --photos-only",
        ),
        (vec!["list", "--limit", "5"], "list doesn't take --limit"),
        (
            vec!["instagram", "status", "--audio"],
            "instagram doesn't take --audio",
        ),
    ] {
        assert_eq!(err(&argv), message, "{argv:?}");
    }
}
