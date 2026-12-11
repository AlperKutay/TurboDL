//! The browser's user agent without what marks it as an app (TS `agent.ts`).

use std::sync::LazyLock;

use regex::Regex;

use super::json::js_trim;

/// `\s` as JavaScript reads it also takes U+FEFF.
const SPACE: &str = r"[\s\x{feff}]";

static APP_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i){SPACE}(?:Electron|TurboDL|@turbodl/desktop|turbodl)/\S+"
    ))
    .expect("valid regex")
});
static SPACES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("{SPACE}{{2,}}")).expect("valid regex"));

/// A browser's user agent without the tokens that mark it as Electron or as TurboDL: Instagram's pages and its
/// CDN then see plain Chrome, as in the browser the session came from.
pub fn chrome_agent(agent: &str) -> String {
    let without = APP_TOKEN.replace_all(agent, "");
    let single = SPACES.replace_all(&without, " ");
    js_trim(&single).to_string()
}
