//! The page's own paging request, recognized and sent again from a new cursor (TS `posts-request.ts`).

use indexmap::IndexMap;
use url::{Url, form_urlencoded};

use super::js_json::{object, parse, string, stringify};
use super::json::Json;
use super::tagged::has_tagged_connection;

/// Header names and values in the order the page set them.
pub type Headers = IndexMap<String, String>;

/// A request as the page sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentRequest {
    pub url: String,
    pub method: String,
    pub headers: Headers,
    pub body: Option<String>,
}

/// The page's own request for its next posts (a profile's or a tagged tab's), as the page sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PagingRequest {
    Graphql {
        url: String,
        /// Only the headers the page set itself (`content-type`, `x-*`); the browser adds the rest.
        headers: Headers,
        /// The form body, `variables` among its fields.
        body: String,
    },
    Rest {
        url: String,
        headers: Headers,
    },
}

impl PagingRequest {
    pub fn url(&self) -> &str {
        match self {
            Self::Graphql { url, .. } | Self::Rest { url, .. } => url,
        }
    }

    pub fn headers(&self) -> &Headers {
        match self {
            Self::Graphql { headers, .. } | Self::Rest { headers, .. } => headers,
        }
    }
}

const POSTS: &str = "xdt_api__v1__feed__user_timeline_graphql_connection";

/// The headers the page set itself.
fn own_headers(headers: &Headers) -> Headers {
    headers
        .iter()
        .filter(|(name, _)| {
            let lower = name.to_lowercase();
            lower == "content-type" || lower.starts_with("x-")
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// A form body as `URLSearchParams` holds it.
fn form_pairs(body: &str) -> Vec<(String, String)> {
    let body = body.strip_prefix('?').unwrap_or(body);
    form_urlencoded::parse(body.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn form_get<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// `URLSearchParams.set`: the first pair of that name takes the value, later ones go, or it is added.
fn form_set(pairs: &mut Vec<(String, String)>, name: &str, value: &str) {
    match pairs.iter().position(|(k, _)| k == name) {
        Some(at) => {
            pairs[at].1 = value.to_string();
            let mut seen = 0;
            pairs.retain(|(k, _)| {
                if k != name {
                    return true;
                }
                seen += 1;
                seen == 1
            });
        }
        None => pairs.push((name.to_string(), value.to_string())),
    }
}

fn form_text(pairs: &[(String, String)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// A graphql POST whose `variables` carry a cursor (`after`) and whose answer satisfies `holds`.
fn graphql_paging(
    sent: &SentRequest,
    answer: &str,
    holds: impl FnOnce(&str) -> bool,
) -> Option<PagingRequest> {
    let body = sent.body.as_deref().filter(|b| !b.is_empty())?;
    if sent.method.to_uppercase() != "POST" || !sent.url.contains("graphql") || !holds(answer) {
        return None;
    }
    let pairs = form_pairs(body);
    let variables = parse(form_get(&pairs, "variables").unwrap_or("null"))?;
    match variables {
        Json::Object(o) if o.contains_key("after") => Some(PagingRequest::Graphql {
            url: sent.url.clone(),
            headers: own_headers(&sent.headers),
            body: body.to_string(),
        }),
        _ => None,
    }
}

/// The page's paging query for a profile's posts: a POST to a graphql address whose `variables` carry a cursor
/// (`after`; the first query has none and can't be sent again for more) and whose answer holds the posts. None for
/// any other request.
pub fn posts_request(sent: &SentRequest, answer: &str) -> Option<PagingRequest> {
    graphql_paging(sent, answer, |a| a.contains(POSTS))
}

/// The tagged page's paging request, by shape: a graphql POST with a cursor whose answer holds a usertags
/// connection, or a GET of `/api/v1/usertags/...` whose answer has `items`. None for any other request.
pub fn tagged_request(sent: &SentRequest, answer: &str) -> Option<PagingRequest> {
    if let Some(graphql) = graphql_paging(sent, answer, has_tagged_connection) {
        return Some(graphql);
    }
    if sent.method.to_uppercase() != "GET" || !answer.contains("\"items\"") {
        return None;
    }
    let url = Url::parse(&sent.url).ok()?;
    if !url.path().contains("/api/v1/usertags/") {
        return None;
    }
    Some(PagingRequest::Rest {
        url: sent.url.clone(),
        headers: own_headers(&sent.headers),
    })
}

fn headers_json(headers: &Headers) -> Json {
    object(headers.iter().map(|(k, v)| (k.as_str(), string(v))))
}

/// Code for the page that sends the request again from after `cursor`, with the page's own credentials, and
/// evaluates to `{ status, text }`. Everything taken from Instagram goes in as JSON literals, never as code. None
/// where the request can't be put together (variables that aren't an object, an address that isn't one).
pub fn resend_script(request: &PagingRequest, cursor: &str) -> Option<String> {
    let (target, init) = match request {
        PagingRequest::Graphql { url, headers, body } => {
            let mut pairs = form_pairs(body);
            let mut variables = match parse(form_get(&pairs, "variables").unwrap_or("{}"))? {
                Json::Object(o) => o,
                Json::Null => Default::default(),
                _ => return None,
            };
            variables.insert("after".to_string(), string(cursor));
            form_set(
                &mut pairs,
                "variables",
                &stringify(&Json::Object(variables)),
            );
            let init = object([
                ("method", string("POST")),
                ("headers", headers_json(headers)),
                ("body", string(&form_text(&pairs))),
                ("credentials", string("include")),
            ]);
            (url.clone(), init)
        }
        PagingRequest::Rest { url, headers } => {
            let mut address = Url::parse(url).ok()?;
            let mut pairs: Vec<(String, String)> = address
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            form_set(&mut pairs, "max_id", cursor);
            address.query_pairs_mut().clear().extend_pairs(&pairs);
            let init = object([
                ("method", string("GET")),
                ("headers", headers_json(headers)),
                ("credentials", string("include")),
            ]);
            (address.to_string(), init)
        }
    };
    Some(format!(
        "fetch({}, {}).then(async (r) => ({{ status: r.status, text: await r.text() }}))",
        stringify(&string(&target)),
        stringify(&init)
    ))
}
