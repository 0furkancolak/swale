//! What the engines that speak JSON over HTTP have in common.

use std::{cmp::Reverse, collections::BTreeMap, error::Error as _, time::Duration};

use anyhow::{Context as _, Result, anyhow, bail};
use reqwest::{Client, Method, RequestBuilder, redirect};
use serde_json::Value;
use tokio::sync::Notify;
use url::Url;

use super::{Column, QueryResult, Row};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// Stops a huge answer before it fills the memory.
pub const MAX_ANSWER_BYTES: usize = 64 * 1024 * 1024;

/// Finds the server's own words in an answer that reports a failure.
type ReadError = fn(&Value) -> Option<String>;

/// How every request proves who asks. Taken from the connection URL and the password kept apart from it.
pub enum Login {
    Nobody,
    User {
        name: String,
        password: String,
    },
    /// The name and the value of a header.
    Header(&'static str, String),
}

impl Login {
    /// None without a password. The user name is empty when the URL has none.
    pub fn user_and_password(url: &Url, password: Option<&str>) -> Option<(String, String)> {
        let password = password.map(str::to_owned).or_else(|| url.password().map(percent_decode));
        password
            .filter(|password| !password.is_empty())
            .map(|password| (percent_decode(url.username()), password))
    }
}

pub struct JsonServer {
    client: Client,
    base: Url,
    login: Login,
    read_error: ReadError,
    cancelled: Notify,
}

/// Asking for fewer rows can help, unlike with other failures.
#[derive(Debug)]
pub struct AnswerTooLarge;

impl std::fmt::Display for AnswerTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = MAX_ANSWER_BYTES / 1024 / 1024;
        formatter.write_str(&tr!("The answer is larger than %{size} MB. Ask for less", size))
    }
}

impl std::error::Error for AnswerTooLarge {}

impl JsonServer {
    /// `url` is the connection URL. It says `?secure=true` for HTTPS.
    pub fn new(url: &Url, default_port: u16, login: Login, read_error: ReadError) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(ANSWER_TIMEOUT)
            // A redirect would carry the login to another host.
            .redirect(redirect::Policy::none())
            .build()
            .map_err(describe)?;
        Ok(Self { client, base: base_url(url, default_port)?, login, read_error, cancelled: Notify::new() })
    }

    pub async fn get(&self, path: &[&str], options: &[(&str, &str)]) -> Result<Value> {
        self.send(self.client.get(self.address(path, options)?)).await
    }

    pub async fn post(&self, path: &[&str], options: &[(&str, &str)], body: &Value) -> Result<Value> {
        self.send(self.client.post(self.address(path, options)?).json(body)).await
    }

    pub async fn send_typed(&self, typed: TypedRequest) -> Result<Value> {
        let address = self.typed_address(&typed);
        let request = self.client.request(typed.method, address);
        self.send(match typed.body {
            Some(body) => request.json(&body),
            None => request,
        })
        .await
    }

    /// Hangs up on the running requests.
    pub fn cancel(&self) {
        self.cancelled.notify_waiters();
    }

    /// Only the path of the server's own address changes, so the login cannot reach another host.
    fn typed_address(&self, typed: &TypedRequest) -> Url {
        let mut url = self.base.clone();
        url.set_path(&typed.path);
        url.set_query(typed.options.as_deref());
        url
    }

    fn address(&self, path: &[&str], options: &[(&str, &str)]) -> Result<Url> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| anyhow!(said!("This URL cannot have a path")))?
            .clear()
            .extend(path);
        if !options.is_empty() {
            url.query_pairs_mut().extend_pairs(options);
        }
        Ok(url)
    }

    async fn send(&self, request: RequestBuilder) -> Result<Value> {
        tokio::select! {
            answer = self.receive(request) => answer,
            () = self.cancelled.notified() => bail!(said!("Cancelled")),
        }
    }

    async fn receive(&self, request: RequestBuilder) -> Result<Value> {
        let request = match &self.login {
            Login::Nobody => request,
            Login::User { name, password } => request.basic_auth(name, Some(password)),
            Login::Header(name, value) => request.header(*name, value),
        };
        let mut response = request.send().await.map_err(describe)?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(describe)? {
            if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                return Err(AnswerTooLarge.into());
            }
            body.extend_from_slice(&chunk);
        }
        // Some endpoints and refusals answer in plain text.
        let answer = serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
        if status.is_success() {
            return Ok(answer);
        }
        let plain_text = answer.as_str().filter(|text| !text.trim().is_empty()).map(str::to_owned);
        match (self.read_error)(&answer).or(plain_text) {
            Some(reason) => bail!("{reason}"),
            None => bail!(said!("The server answered %{status}", status)),
        }
    }
}

pub struct TypedRequest {
    method: Method,
    path: String,
    /// What follows the question mark.
    options: Option<String>,
    body: Option<Value>,
}

impl TypedRequest {
    /// Reads `POST /path {"a": 1}`. The guard decides which requests only read.
    pub fn parse(statement: &str) -> Result<Self> {
        let (method, rest) = first_word(statement);
        let (address, body) = first_word(rest);
        if address.is_empty() {
            bail!(said!("Type a method and a path, for example GET /"));
        }
        let (path, options) =
            address.split_once('?').map_or((address, None), |(path, options)| (path, Some(options)));
        let method = method.to_ascii_uppercase().parse().context(said!("This is not an HTTP method"))?;
        let body = if body.is_empty() {
            None
        } else {
            Some(serde_json::from_str(body).context(said!("The body is not valid JSON"))?)
        };
        Ok(Self { method, path: path.into(), options: options.map(str::to_owned), body })
    }
}

/// The word and what follows it, without the spaces around them.
fn first_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (word, rest.trim_start())
}

fn base_url(url: &Url, default_port: u16) -> Result<Url> {
    let is_secure = url.query_pairs().any(|(name, value)| name == "secure" && value == "true");
    let scheme = if is_secure { "https" } else { "http" };
    let host = url.host_str().context(said!("The URL has no host"))?;
    let port = url.port().unwrap_or(default_port);
    Url::parse(&format!("{scheme}://{host}:{port}")).context(said!("This is not a valid connection URL"))
}

pub fn percent_decode(encoded: &str) -> String {
    // A form value decodes "+" as a space, which a URL does not.
    let form_value = format!("value={}", encoded.replace('+', "%2B").replace('&', "%26"));
    let decoded = url::form_urlencoded::parse(form_value.as_bytes()).next();
    decoded.map(|(_, value)| value.into_owned()).unwrap_or_default()
}

/// The innermost cause says most. The address is left out because it repeats what the person typed.
fn describe(error: reqwest::Error) -> anyhow::Error {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(inner) = cause {
        message = inner.to_string();
        cause = inner.source();
    }
    anyhow!("{message}")
}

pub fn column(name: &str, data_type: &str) -> Column {
    Column { name: name.into(), data_type: data_type.into(), is_numeric: false }
}

pub fn cell_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// The fields that most documents have, the most common one first. Each field comes with whether all its values are
/// numbers. This decides the columns of engines that have no schema.
pub fn common_fields<'a>(
    documents: impl Iterator<Item = (String, &'a Value)>,
    max_fields: usize,
) -> Vec<(String, bool)> {
    #[derive(Default)]
    struct Uses {
        count: usize,
        numbers: usize,
    }
    let mut fields: BTreeMap<String, Uses> = BTreeMap::new();
    for (name, value) in documents.filter(|(_, value)| !value.is_null()) {
        let uses = fields.entry(name).or_default();
        uses.count += 1;
        uses.numbers += usize::from(value.is_number());
    }
    let mut fields: Vec<_> = fields.into_iter().collect();
    fields.sort_by_key(|(_, uses)| Reverse(uses.count));
    fields.truncate(max_fields);
    fields.into_iter().map(|(name, uses)| (name, uses.numbers == uses.count)).collect()
}

/// One row per item, with a column for every name that any of them uses. Plain text gives a row per line.
pub fn rows_of(items: Vec<Value>, max_rows: usize) -> QueryResult {
    let items = match <[Value; 1]>::try_from(items) {
        Ok([Value::String(text)]) => text.lines().map(Value::from).collect(),
        Ok([single]) => vec![single],
        Err(items) => items,
    };
    let is_cut = items.len() > max_rows;
    let shown = &items[..items.len().min(max_rows)];

    let mut names: Vec<&str> = Vec::new();
    for (name, _) in shown.iter().filter_map(Value::as_object).flatten().filter(|(_, value)| !value.is_null())
    {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    if names.is_empty() {
        let rows = shown.iter().map(|item| vec![cell_text(item)]).collect();
        return QueryResult { columns: vec![column("value", "")], rows, is_cut };
    }
    let read_row = |item: &Value| -> Row { names.iter().map(|name| cell_text(&item[*name])).collect() };
    QueryResult {
        columns: names.iter().map(|name| column(name, "")).collect(),
        rows: shown.iter().map(read_row).collect(),
        is_cut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_request_stays_on_the_server() {
        let url = Url::parse("elasticsearch://db.example?secure=true").unwrap();
        let server = JsonServer::new(&url, 9200, Login::Nobody, |_| None).unwrap();
        assert_eq!(server.base.as_str(), "https://db.example:9200/");
        for path in ["//evil.example/x", "@evil.example/x", "https://evil.example/", "/a?x=1"] {
            let address = server.typed_address(&TypedRequest::parse(&format!("GET {path}")).unwrap());
            assert_eq!((address.host_str(), address.username()), (Some("db.example"), ""), "{path}");
        }
        let typed = TypedRequest::parse("post /a/_search?q=b\n {\"size\": 1}").unwrap();
        assert_eq!(typed.method, Method::POST);
        assert_eq!(server.typed_address(&typed).as_str(), "https://db.example:9200/a/_search?q=b");
        assert_eq!(typed.body.unwrap()["size"], 1);
        for broken in ["", "GET", "GET /a {", "G=T /a"] {
            assert!(TypedRequest::parse(broken).is_err(), "{broken}");
        }
    }
}
