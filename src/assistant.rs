//! Asks Claude to write, explain or fix a query. It sees table and column names, the query and its error,
//! never a row. Nothing it writes runs by itself.

pub mod program;
pub mod session;

use std::{fmt::Write as _, fs, path::PathBuf};

use anthropic::{
    ApiErrorKind, CallError, Client,
    error::RequestError,
    types::beta::messages::{
        BetaCacheControlEphemeral, BetaEffortLevel, BetaFallbacksParam, BetaJsonOutputFormat,
        BetaMessageParam, BetaOutputConfig, BetaStopReason, BetaTextBlockParam, MessageCreateParams,
    },
};
use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;

use self::program::Agent;
use crate::{
    connections::data_folder,
    db::Engine,
    platform::THIS_COMPUTER,
    secrets::{self, Secret},
};

/// Names the key in the keychain, beside the passwords of the connections.
const KEY_NAME: &str = "claude-api-key";
const MODEL_FILE: &str = "assistant-model";
const REACH_FILE: &str = "assistant-reach";
/// Thinking counts too.
const MAX_TOKENS: i64 = 16_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Opus,
    Sonnet,
    Haiku,
}

impl Model {
    pub const ALL: [Self; 3] = [Self::Opus, Self::Sonnet, Self::Haiku];

    pub fn label(self) -> &'static str {
        match self {
            Self::Opus => "Claude Opus 5.6",
            Self::Sonnet => "Claude Sonnet 5.6",
            Self::Haiku => "Claude Haiku 5.5",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Opus => "claude-opus-5-6",
            Self::Sonnet => "claude-sonnet-5-6",
            Self::Haiku => "claude-haiku-5-5",
        }
    }

    /// The one chosen last, or the best one.
    pub fn load() -> Self {
        let saved =
            read_choice(MODEL_FILE).and_then(|id| Self::ALL.into_iter().find(|model| model.id() == id));
        saved.unwrap_or(Self::Opus)
    }

    pub fn save(self) -> Result<()> {
        save_choice(MODEL_FILE, self.id())
    }
}

/// Who is asked, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The program that the person installed and signed in to.
    Program(Agent),
    /// Claude, with a key.
    ApiKey,
}

impl Reach {
    /// The program of Claude is not offered in the published app until Anthropic allows it, see `docs/SAFETY.md`.
    pub const ALL: &[Self] = &[
        #[cfg(feature = "own-claude")]
        Self::Program(Agent::Claude),
        Self::Program(Agent::Codex),
        Self::Program(Agent::Cursor),
        Self::ApiKey,
    ];

    pub fn label(self) -> String {
        match self {
            Self::Program(agent) => {
                tr!("%{agent} on %{computer}", agent = agent.name(), computer = tr!(THIS_COMPUTER))
            }
            Self::ApiKey => tr!("Claude with an API key"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Program(Agent::Claude) => "program",
            Self::Program(Agent::Codex) => "codex",
            Self::Program(Agent::Cursor) => "cursor",
            Self::ApiKey => "key",
        }
    }

    /// The one chosen last, or else Claude. Names go to another company only when the person chose that.
    pub fn load() -> Self {
        let saved =
            read_choice(REACH_FILE).and_then(|id| Self::ALL.iter().copied().find(|reach| reach.id() == id));
        let program = Self::Program(Agent::Claude);
        let has_program = Self::ALL.contains(&program) && Agent::Claude.path().is_some();
        saved.unwrap_or(if has_program { program } else { Self::ApiKey })
    }

    pub fn save(self) -> Result<()> {
        save_choice(REACH_FILE, self.id())
    }

    /// Why it does not work yet, and what helps. None when it works. Takes a second, because it starts the program.
    pub async fn problem(self) -> Option<String> {
        match self {
            Self::Program(agent) => agent.problem().await,
            Self::ApiKey => match tokio::task::spawn_blocking(has_key).await {
                Ok(Ok(true)) => None,
                Ok(Ok(false)) => {
                    Some(tr!("There is no key yet. Swale asks for it with your first question."))
                }
                Ok(Err(error)) => Some(format!("{error:#}")),
                Err(error) => Some(error.to_string()),
            },
        }
    }
}

/// Claude, ready to be asked.
pub enum Claude {
    Program(PathBuf),
    Key(Client),
}

fn read_choice(file: &str) -> Option<String> {
    let text = fs::read_to_string(data_folder().ok()?.join(file)).ok()?;
    Some(text.trim().to_owned())
}

fn save_choice(file: &str, choice: &str) -> Result<()> {
    let folder = data_folder()?;
    fs::create_dir_all(&folder)?;
    fs::write(folder.join(file), choice).context(said!("Could not save the choice for the assistant"))
}

#[derive(Clone, Debug)]
pub struct Question {
    pub request: String,
    /// What the editor holds, which may be nothing.
    pub query: String,
    /// What the server said to that query.
    pub query_error: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct Reply {
    /// Empty when the request needs no query.
    pub query: String,
    pub explanation: String,
}

#[derive(Debug)]
pub enum AskError {
    /// There is no key, or it was refused.
    NeedsKey(String),
    Failed(anyhow::Error),
}

pub fn save_key(key: &str) -> Result<()> {
    secrets::write_item(KEY_NAME, &Secret::new(key.to_owned()))
}

pub fn has_key() -> Result<bool> {
    Ok(secrets::read_item(KEY_NAME)?.is_some())
}

pub fn remove_key() -> Result<()> {
    secrets::delete_item(KEY_NAME)
}

/// Claude in the way the person chose. Blocks while the keychain asks for permission.
pub fn claude() -> Result<Claude, AskError> {
    if Reach::load() == Reach::Program(Agent::Claude) {
        let not_found = || AskError::Failed(anyhow!(Agent::Claude.not_found()));
        let program = Agent::Claude.path().ok_or_else(not_found)?;
        return Ok(Claude::Program(program));
    }
    let key = secrets::read_item(KEY_NAME).map_err(AskError::Failed)?;
    let key = key.ok_or_else(|| AskError::NeedsKey(tr!("Claude needs an API key.")))?;
    let client = Client::new(key.expose()).map_err(|error| AskError::NeedsKey(format!("{error}.")))?;
    Ok(Claude::Key(client))
}

pub async fn ask(
    claude: &Claude,
    model: Model,
    engine: Engine,
    schema: &str,
    question: &Question,
) -> Result<Reply, AskError> {
    let shape = json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "description": "The whole new query, or an empty string if none is needed" },
            "explanation": { "type": "string", "description": "One to four short sentences of plain text" }
        },
        "required": ["query", "explanation"],
        "additionalProperties": false
    });
    let messages = vec![BetaMessageParam::user(question_text(question))];
    ask_as_json(claude, model, instructions(engine, schema), messages, shape).await
}

/// Sends a request whose answer has the given JSON shape, and reads it.
pub(crate) async fn ask_as_json<T: DeserializeOwned>(
    claude: &Claude,
    model: Model,
    instructions: String,
    messages: Vec<BetaMessageParam>,
    shape: serde_json::Value,
) -> Result<T, AskError> {
    let client = match claude {
        Claude::Key(client) => client,
        Claude::Program(program) => {
            let answer = program::ask_as_json(program, model, &instructions, &messages, &shape).await;
            return answer.map_err(AskError::Failed);
        }
    };
    let format = BetaJsonOutputFormat::new(shape);
    // The instructions, with the schema, stay the same between questions, so the next one reads it from the cache.
    let system = BetaTextBlockParam::new(instructions).cache_control(BetaCacheControlEphemeral::new());
    let mut params = MessageCreateParams::new(model.id(), messages, MAX_TOKENS)
        .system([system])
        .output_config(BetaOutputConfig::new().effort(BetaEffortLevel::Medium).format(format));
    // Haiku has no model to fall back to.
    if model != Model::Haiku {
        params = params.add_beta("server-side-fallback-2026-07-01").fallbacks(BetaFallbacksParam::Default);
    }

    let message = client.beta().messages().create(params).await.map_err(explain_failure)?;
    match message.stop_reason {
        Some(BetaStopReason::EndTurn) => {}
        Some(BetaStopReason::Refusal) => {
            return Err(AskError::Failed(anyhow!(said!("Claude declined this request"))));
        }
        Some(BetaStopReason::MaxTokens) => {
            return Err(AskError::Failed(anyhow!(said!("The answer was too long"))));
        }
        _ => {
            return Err(AskError::Failed(anyhow!(said!(
                "Claude gave no complete answer. Asking again can help."
            ))));
        }
    }
    serde_json::from_str(&message.text())
        .context(said!("Claude's answer could not be read. Asking again can help."))
        .map_err(AskError::Failed)
}

fn explain_failure(error: CallError) -> AskError {
    match &error {
        CallError::Request(RequestError::MissingCredentials { .. }) => {
            AskError::NeedsKey(tr!("Claude needs an API key."))
        }
        CallError::Api(refused) if refused.kind() == ApiErrorKind::Authentication => {
            AskError::NeedsKey(tr!("Claude did not accept the API key."))
        }
        _ => AskError::Failed(anyhow!(error).context(said!("Claude could not be asked"))),
    }
}

fn instructions(engine: Engine, schema: &str) -> String {
    let language = language(engine);
    format!(
        "You help someone work with a {engine} database inside Swale, a database browser.\n\
         A query is {language}. It runs only after the person reads it and presses Run, in a session that \
         cannot write. If they ask for a change to data or structure, write the statement and say that it has \
         to be run elsewhere.\n\
         Use only names from the schema below. If something needed is missing there, say so and leave the query \
         empty.\n\
         Write the explanation in the language of the request.\n\n\
         <schema>\n{schema}</schema>",
        engine = engine.label(),
    )
}

/// What one query is there.
fn language(engine: Engine) -> String {
    match engine {
        Engine::Postgres | Engine::MySql | Engine::ClickHouse | Engine::Sqlite | Engine::SqlServer => {
            format!("one {} statement", engine.label())
        }
        Engine::MongoDb => {
            r#"one MongoDB command as a JSON document, such as {"find": "users", "limit": 20}"#.to_owned()
        }
        Engine::Redis => "one Redis command".to_owned(),
        Engine::Cassandra => "one CQL statement".to_owned(),
        Engine::Elasticsearch => {
            "one Elasticsearch REST request: the method and path on the first line, a JSON body below"
                .to_owned()
        }
        Engine::Qdrant => {
            "one Qdrant REST request: the method and path on the first line, a JSON body below".to_owned()
        }
    }
}

fn question_text(question: &Question) -> String {
    let mut text = question.request.clone();
    if !question.query.is_empty() {
        _ = write!(text, "\n\n<current_query>\n{}\n</current_query>", question.query);
    }
    if let Some(error) = &question.query_error {
        _ = write!(text, "\n\n<error_from_server>\n{error}\n</error_from_server>");
    }
    text
}

#[cfg(test)]
mod tests {
    use anthropic::transport::mock::MockHttpClient;

    use super::*;

    fn message(stop_reason: &str, text: &str) -> String {
        json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-6",
            "content": [{ "type": "text", "text": text }],
            "stop_reason": stop_reason, "stop_sequence": null,
            "usage": { "input_tokens": 1, "output_tokens": 1 }
        })
        .to_string()
    }

    fn question() -> Question {
        Question {
            request: "Fix it".into(),
            query: "select nope".into(),
            query_error: Some("no column".into()),
        }
    }

    #[tokio::test]
    async fn sends_the_schema_and_the_error_and_reads_the_query() {
        let api = MockHttpClient::new();
        api.push_json(200, message("end_turn", r#"{"query":"select 1","explanation":"Done."}"#));
        let client = Claude::Key(api.client());
        let reply =
            ask(&client, Model::Opus, Engine::Postgres, "public.a(id bigint)\n", &question()).await.unwrap();
        assert_eq!(reply, Reply { query: "select 1".into(), explanation: "Done.".into() });

        let sent = api.last_request().json();
        assert_eq!(sent["model"], "claude-opus-5-6");
        assert_eq!(sent["fallbacks"], "default");
        assert_eq!(sent["output_config"]["effort"], "medium");
        let system = sent["system"][0]["text"].as_str().unwrap();
        assert!(system.contains("one PostgreSQL statement") && system.contains("public.a(id bigint)"));
        let asked = sent["messages"][0]["content"].to_string();
        assert!(asked.contains("select nope") && asked.contains("no column"));
    }

    #[tokio::test]
    async fn a_missing_or_refused_key_asks_for_one_and_a_cut_answer_is_an_error() {
        let without_key = Claude::Key(Client::builder().build().unwrap());
        let failure = ask(&without_key, Model::Opus, Engine::Redis, "", &question()).await;
        assert!(matches!(failure, Err(AskError::NeedsKey(_))), "{failure:?}");

        let api = MockHttpClient::new();
        let refused =
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        api.push_json(401, refused);
        let failure = ask(&Claude::Key(api.client()), Model::Haiku, Engine::Redis, "", &question()).await;
        assert!(matches!(failure, Err(AskError::NeedsKey(_))), "{failure:?}");
        assert!(api.last_request().json().get("fallbacks").is_none());

        api.push_json(200, message("max_tokens", r#"{"query":"sel"#));
        let failure = ask(&Claude::Key(api.client()), Model::Opus, Engine::Redis, "", &question()).await;
        assert!(matches!(failure, Err(AskError::Failed(_))), "{failure:?}");
    }
}
