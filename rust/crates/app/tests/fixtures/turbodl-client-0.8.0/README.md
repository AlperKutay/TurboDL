# turbodl-client as of the v0.8.0 tag

An unchanged copy of `clients/python/turbodl_client` at the `v0.8.0` tag (commit d073756). The Telegram bot on the
GE75 server installs `turbodl-client` pinned to that tag, so `tests/cli_e2e.rs` runs this copy against the Rust app to
keep the app's API compatible with it. It lives here because CI checks out without tags. Don't edit it; replace it only
when the bot's pin moves.
