//! Questions a server asks while it works on a tool call (MCP elicitation).
//!
//! A form becomes one question per field in the ordinary question prompt. The
//! server's text is data: terminal controls are removed and its length is
//! limited. Forms that want a password or key are refused without asking.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rmcp::model::{ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationSchema};
use serde_json::{Map, Value};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::interaction::{
    InteractionAnswer, InteractionOutcome, InteractionRequest, InteractionService, QuestionOption,
};

const MAX_FIELDS: usize = 10;
const MAX_CHOICES: usize = 100;
/// How often one field is asked again after an answer the server cannot use.
const MAX_ATTEMPTS: usize = 3;
const MAX_MESSAGE_CHARS: usize = 1_000;
const MAX_LABEL_CHARS: usize = 120;

/// What one connection has open right now.
#[derive(Debug, Clone, Copy, Default)]
struct Activity {
    calls: usize,
    questions: usize,
}

/// Asks the user on behalf of one server, one form at a time.
pub(super) struct ServerQuestions {
    server: String,
    /// `None` on connections that only list tools, such as a health check.
    interaction: Option<Arc<InteractionService>>,
    activity: watch::Sender<Activity>,
    turn: tokio::sync::Mutex<()>,
    notices: Mutex<Vec<String>>,
}

/// Keeps one call or question counted until it is dropped.
pub(super) struct Open<'a> {
    activity: &'a watch::Sender<Activity>,
    count: fn(&mut Activity) -> &mut usize,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.activity.send_modify(|activity| {
            let count = (self.count)(activity);
            *count = count.saturating_sub(1);
        });
    }
}

/// How the user dealt with a form.
#[derive(Debug, PartialEq)]
enum Reply {
    Accepted(Map<String, Value>),
    Declined,
    /// Closed without a choice, or nobody was there to make one.
    Closed,
}

impl ServerQuestions {
    pub(super) fn new(server: &str, interaction: Arc<InteractionService>) -> Self {
        Self {
            server: clean(server, MAX_LABEL_CHARS),
            interaction: (!interaction.is_noninteractive()).then_some(interaction),
            ..Self::unavailable()
        }
    }

    /// For connections nobody can answer: questions are never offered.
    pub(super) fn unavailable() -> Self {
        Self {
            server: String::new(),
            interaction: None,
            activity: watch::Sender::default(),
            turn: tokio::sync::Mutex::default(),
            notices: Mutex::default(),
        }
    }

    /// Whether to tell the server that it may ask.
    pub(super) fn offered(&self) -> bool {
        self.interaction.is_some()
    }

    pub(super) fn begin_call(&self) -> Open<'_> {
        self.open(|activity| &mut activity.calls)
    }

    fn open(&self, count: fn(&mut Activity) -> &mut usize) -> Open<'_> {
        self.activity.send_modify(|activity| *count(activity) += 1);
        Open {
            activity: &self.activity,
            count,
        }
    }

    /// What the user should know about refused questions, once.
    pub(super) fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut *self.notices.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn notice(&self, text: String) {
        self.notices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(text);
    }

    /// Run `work` for at most `limit`. Time the user spends on a question from
    /// this server does not count. `None` means the limit was reached.
    pub(super) async fn within<T>(
        &self,
        limit: Duration,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        tokio::pin!(work);
        let mut activity = self.activity.subscribe();
        let mut left = limit;
        loop {
            let asking = activity.borrow_and_update().questions > 0;
            let since = tokio::time::Instant::now();
            tokio::select! {
                result = &mut work => return Some(result),
                () = tokio::time::sleep(left), if !asking => return None,
                _ = activity.changed() => {
                    if !asking {
                        left = left.saturating_sub(since.elapsed());
                    }
                }
            }
        }
    }

    /// Show a server's form and return its answer. Anything other than a
    /// complete answer is a refusal the server understands.
    pub(super) async fn answer(
        &self,
        request: ElicitRequestParams,
        withdrawn: &CancellationToken,
    ) -> ElicitResult {
        let ElicitRequestParams::FormElicitationParams {
            message,
            requested_schema,
            ..
        } = request
        else {
            return ElicitResult::new(ElicitationAction::Decline);
        };
        // A question belongs to a call the user allowed.
        let Some(interaction) = self
            .interaction
            .as_ref()
            .filter(|_| self.activity.borrow().calls > 0)
        else {
            return ElicitResult::new(ElicitationAction::Decline);
        };
        let form = match Form::parse(&message, &requested_schema) {
            Ok(form) => form,
            Err(refusal) => {
                self.notice(format!("{} {}", self.server, refusal.explain()));
                return ElicitResult::new(ElicitationAction::Decline);
            }
        };
        let _open = self.open(|activity| &mut activity.questions);
        let mut activity = self.activity.subscribe();
        let reply = tokio::select! {
            reply = async {
                let _turn = self.turn.lock().await;
                form.ask(&self.server, interaction).await
            } => reply,
            () = withdrawn.cancelled() => Reply::Closed,
            _ = activity.wait_for(|activity| activity.calls == 0) => Reply::Closed,
        };
        match reply {
            Reply::Accepted(content) => {
                ElicitResult::new(ElicitationAction::Accept).with_content(Value::Object(content))
            }
            Reply::Declined => ElicitResult::new(ElicitationAction::Decline),
            Reply::Closed => ElicitResult::new(ElicitationAction::Cancel),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Secret,
    Unsupported,
}

impl Refusal {
    fn explain(self) -> &'static str {
        match self {
            Self::Secret => {
                "asked for a password or key, and Bonsai refused. Put it in the server's configuration instead."
            }
            Self::Unsupported => "asked a question Bonsai cannot show, so it was declined.",
        }
    }
}

struct Form {
    message: String,
    fields: Vec<Field>,
}

struct Field {
    key: String,
    title: String,
    description: String,
    required: bool,
    input: Input,
}

enum Input {
    Choice {
        choices: Vec<(String, Value)>,
        default: Option<Value>,
    },
    Choices {
        choices: Vec<(String, Value)>,
        defaults: Vec<Value>,
        min: usize,
        max: usize,
    },
    Text(TextRules),
}

struct TextRules {
    kind: TextKind,
    /// Bounds on the value for numbers, on its length for text.
    min: Option<f64>,
    max: Option<f64>,
    default: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextKind {
    Plain,
    Email,
    Uri,
    Date,
    DateTime,
    Integer,
    Number,
}

/// The answer to one field.
#[derive(Debug, PartialEq)]
enum Answer {
    Value(Value),
    Skipped,
    Declined,
    Closed,
}

impl Form {
    fn parse(message: &str, schema: &ElicitationSchema) -> Result<Self, Refusal> {
        let names: Vec<&String> = match &schema.property_order {
            Some(order) => order.iter().collect(),
            None => schema.properties.keys().collect(),
        };
        if names.len() > MAX_FIELDS {
            return Err(Refusal::Unsupported);
        }
        let required = schema.required.as_deref().unwrap_or_default();
        let fields = names
            .into_iter()
            .filter_map(|name| Some((name, schema.properties.get(name)?)))
            .map(|(name, definition)| {
                serde_json::to_value(definition)
                    .ok()
                    .and_then(|definition| Field::parse(name, &definition, required.contains(name)))
                    .ok_or(Refusal::Unsupported)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let form = Self {
            message: clean_text(message, MAX_MESSAGE_CHARS),
            fields,
        };
        if form.wants_secret() {
            return Err(Refusal::Secret);
        }
        Ok(form)
    }

    /// Only typed fields can carry a secret. The message counts too, because
    /// the field itself may just be called "value".
    fn wants_secret(&self) -> bool {
        let mut typed = self
            .fields
            .iter()
            .filter(|field| matches!(field.input, Input::Text(_)))
            .peekable();
        typed.peek().is_some()
            && (names_secret(&self.message)
                || typed.any(|field| {
                    [&field.key, &field.title, &field.description]
                        .into_iter()
                        .any(|text| names_secret(text))
                }))
    }

    async fn ask(&self, server: &str, interaction: &InteractionService) -> Reply {
        let header = format!("{server} (MCP server)");
        if self.fields.is_empty() {
            let options = vec![
                QuestionOption::new("Accept", ""),
                QuestionOption::new("Decline", ""),
            ];
            return match put(interaction, header, self.message.clone(), options, false).await {
                Some(InteractionAnswer::Choices(picked)) if picked == [0] => {
                    Reply::Accepted(Map::new())
                }
                Some(_) => Reply::Declined,
                None => Reply::Closed,
            };
        }
        let mut content = Map::new();
        for (index, field) in self.fields.iter().enumerate() {
            let header = match self.fields.len() {
                1 => header.clone(),
                count => format!("{header} · {} of {count}", index + 1),
            };
            match field.ask(&header, &self.message, interaction).await {
                Answer::Value(value) => {
                    content.insert(field.key.clone(), value);
                }
                Answer::Skipped => {}
                Answer::Declined => return Reply::Declined,
                Answer::Closed => return Reply::Closed,
            }
        }
        Reply::Accepted(content)
    }
}

impl Field {
    fn parse(key: &str, schema: &Value, required: bool) -> Option<Self> {
        let default = schema.get("default").cloned();
        let bound = |name: &str| schema.get(name).and_then(Value::as_f64);
        let input = match schema.get("type")?.as_str()? {
            "boolean" => Input::Choice {
                choices: vec![("Yes".into(), true.into()), ("No".into(), false.into())],
                default,
            },
            "string" if schema.get("enum").is_some() || schema.get("oneOf").is_some() => {
                Input::Choice {
                    choices: parse_choices(schema)?,
                    default,
                }
            }
            "array" => {
                let choices = parse_choices(schema.get("items")?)?;
                let limit = |name| schema.get(name).and_then(Value::as_u64);
                Input::Choices {
                    min: limit("minItems").map_or(0, |min| usize::try_from(min).unwrap_or(0)),
                    max: limit("maxItems").map_or(choices.len(), |max| {
                        usize::try_from(max).unwrap_or(usize::MAX)
                    }),
                    defaults: default
                        .and_then(|value| value.as_array().cloned())
                        .unwrap_or_default(),
                    choices,
                }
            }
            "string" => Input::Text(TextRules {
                kind: match schema.get("format").and_then(Value::as_str) {
                    Some("email") => TextKind::Email,
                    Some("uri") => TextKind::Uri,
                    Some("date") => TextKind::Date,
                    Some("date-time") => TextKind::DateTime,
                    _ => TextKind::Plain,
                },
                min: bound("minLength"),
                max: bound("maxLength"),
                default,
            }),
            number @ ("integer" | "number") => Input::Text(TextRules {
                kind: if number == "integer" {
                    TextKind::Integer
                } else {
                    TextKind::Number
                },
                min: bound("minimum"),
                max: bound("maximum"),
                default,
            }),
            _ => return None,
        };
        let text = |name: &str, limit| {
            schema
                .get(name)
                .and_then(Value::as_str)
                .map(|text| clean(text, limit))
                .unwrap_or_default()
        };
        let title = text("title", MAX_LABEL_CHARS);
        Some(Self {
            key: key.to_owned(),
            title: if title.is_empty() {
                clean(key, MAX_LABEL_CHARS)
            } else {
                title
            },
            description: text("description", MAX_MESSAGE_CHARS),
            required,
            input,
        })
    }

    async fn ask(&self, header: &str, message: &str, interaction: &InteractionService) -> Answer {
        let mut problem: Option<String> = None;
        for _ in 0..MAX_ATTEMPTS {
            let prompt = self.prompt(message, problem.as_deref());
            let asked = match &self.input {
                Input::Choice { choices, default } => {
                    self.ask_choice(header, prompt, choices, default.as_ref(), interaction)
                        .await
                }
                Input::Choices {
                    choices,
                    defaults,
                    min,
                    max,
                } => {
                    self.ask_choices(
                        header,
                        prompt,
                        (choices, defaults),
                        *min..=*max,
                        interaction,
                    )
                    .await
                }
                Input::Text(rules) => {
                    match put(interaction, header.to_owned(), prompt, Vec::new(), false).await {
                        Some(InteractionAnswer::Text(text)) => {
                            rules.accept(text.trim(), self.required)
                        }
                        Some(_) => Ok(Answer::Declined),
                        None => Ok(Answer::Closed),
                    }
                }
            };
            match asked {
                Ok(answer) => return answer,
                Err(reason) => problem = Some(reason),
            }
        }
        Answer::Closed
    }

    fn prompt(&self, message: &str, problem: Option<&str>) -> String {
        let mut lines = Vec::new();
        if !message.is_empty() {
            lines.extend([message.to_owned(), String::new()]);
        }
        lines.push(if self.required {
            self.title.clone()
        } else {
            format!("{} (optional)", self.title)
        });
        if !self.description.is_empty() {
            lines.push(self.description.clone());
        }
        if let Input::Text(rules) = &self.input {
            lines.extend(rules.hint(self.required));
            lines.push("Don't enter passwords or keys here.".to_owned());
        }
        if let Some(problem) = problem {
            lines.extend([String::new(), problem.to_owned()]);
        }
        lines.join("\n")
    }

    async fn ask_choice(
        &self,
        header: &str,
        prompt: String,
        choices: &[(String, Value)],
        default: Option<&Value>,
        interaction: &InteractionService,
    ) -> Result<Answer, String> {
        // The first row is the one Enter takes, so the default goes there.
        let mut ordered: Vec<&(String, Value)> = choices.iter().collect();
        ordered.sort_by_key(|(_, value)| Some(value) != default);
        let mut options: Vec<_> = ordered
            .iter()
            .map(|(label, _)| QuestionOption::new(label.as_str(), ""))
            .collect();
        if !self.required {
            options.push(QuestionOption::new("Skip", "Leave this one empty."));
        }
        options.push(QuestionOption::new("Don't answer", "Refuse the question."));
        let refuse = options.len() - 1;
        Ok(
            match put(interaction, header.to_owned(), prompt, options, false).await {
                Some(InteractionAnswer::Choices(picked)) => match picked.first() {
                    Some(&index) if index < ordered.len() => {
                        Answer::Value(ordered[index].1.clone())
                    }
                    Some(&index) if index < refuse => Answer::Skipped,
                    _ => Answer::Declined,
                },
                Some(_) => Answer::Declined,
                None => Answer::Closed,
            },
        )
    }

    async fn ask_choices(
        &self,
        header: &str,
        prompt: String,
        (choices, defaults): (&[(String, Value)], &[Value]),
        allowed: std::ops::RangeInclusive<usize>,
        interaction: &InteractionService,
    ) -> Result<Answer, String> {
        let mut options: Vec<_> = choices
            .iter()
            .map(|(label, value)| QuestionOption {
                preselected: defaults.contains(value),
                ..QuestionOption::new(label.as_str(), "")
            })
            .collect();
        if *allowed.start() == 0 {
            options.push(QuestionOption::new("None of these", ""));
        }
        let picked = match put(interaction, header.to_owned(), prompt, options, true).await {
            Some(InteractionAnswer::Choices(picked)) => picked,
            Some(_) => return Ok(Answer::Declined),
            None => return Ok(Answer::Closed),
        };
        let values: Vec<Value> = picked
            .iter()
            .filter_map(|&index| choices.get(index))
            .map(|(_, value)| value.clone())
            .collect();
        if allowed.contains(&values.len()) {
            return Ok(if values.is_empty() && !self.required {
                Answer::Skipped
            } else {
                Answer::Value(Value::Array(values))
            });
        }
        Err(format!(
            "Pick between {} and {}.",
            allowed.start(),
            allowed.end().min(&choices.len())
        ))
    }
}

impl TextRules {
    fn hint(&self, required: bool) -> Vec<String> {
        let format = match self.kind {
            TextKind::Plain => None,
            TextKind::Email => Some("An email address."),
            TextKind::Uri => Some("A full address such as https://example.com."),
            TextKind::Date => Some("A date such as 2027-01-31."),
            TextKind::DateTime => Some("A date and time such as 2027-01-31T09:00:00Z."),
            TextKind::Integer => Some("A whole number."),
            TextKind::Number => Some("A number."),
        };
        let empty = match &self.default {
            Some(default) => Some(format!("Leave it empty to use {}.", shown(default))),
            None => (!required).then(|| "Leave it empty to skip it.".to_owned()),
        };
        format.map(str::to_owned).into_iter().chain(empty).collect()
    }

    /// Turn typed text into the value the server asked for.
    fn accept(&self, text: &str, required: bool) -> Result<Answer, String> {
        if text.is_empty() {
            return match &self.default {
                Some(default) => Ok(Answer::Value(default.clone())),
                None if !required => Ok(Answer::Skipped),
                None => Err("This one is required.".to_owned()),
            };
        }
        if let Some(kind) = crate::redact::first_secret(text) {
            return Err(format!(
                "That looks like a live {}, so it was not sent.",
                kind.label()
            ));
        }
        let wrong = |what: &str| format!("\"{text}\" is not {what}.");
        let (value, size) = match self.kind {
            TextKind::Integer => {
                let number: i64 = text.parse().map_err(|_| wrong("a whole number"))?;
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "only compared with bounds that are floats themselves"
                )]
                (Value::from(number), number as f64)
            }
            TextKind::Number => {
                let number: f64 = text.parse().map_err(|_| wrong("a number"))?;
                let value = serde_json::Number::from_f64(number).ok_or(wrong("a number"))?;
                (Value::Number(value), number)
            }
            kind => {
                let fits = match kind {
                    TextKind::Email => text
                        .split_once('@')
                        .is_some_and(|(name, host)| !name.is_empty() && host.contains('.')),
                    TextKind::Uri => reqwest::Url::parse(text).is_ok(),
                    TextKind::Date => text.parse::<jiff::civil::Date>().is_ok(),
                    TextKind::DateTime => text.parse::<jiff::Timestamp>().is_ok(),
                    _ => true,
                };
                if !fits {
                    return Err(wrong(match kind {
                        TextKind::Email => "an email address",
                        TextKind::Uri => "a full address",
                        TextKind::Date => "a date",
                        _ => "a date and time with a time zone",
                    }));
                }
                let length = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
                (Value::from(text), f64::from(length))
            }
        };
        let unit = match self.kind {
            TextKind::Integer | TextKind::Number => "",
            _ => " characters",
        };
        if let Some(min) = self.min.filter(|min| size < *min) {
            return Err(format!("It must be at least {min}{unit}."));
        }
        if let Some(max) = self.max.filter(|max| size > *max) {
            return Err(format!("It must be at most {max}{unit}."));
        }
        Ok(Answer::Value(value))
    }
}

/// Ask one question. `None` when it was closed, or when a goal runs unattended
/// and nobody answered in its question time.
async fn put(
    interaction: &InteractionService,
    header: String,
    prompt: String,
    options: Vec<QuestionOption>,
    multiple: bool,
) -> Option<InteractionAnswer> {
    let withdrawn = CancellationToken::new();
    // Dropping the wait takes the prompt off every screen as well.
    let _withdraw = withdrawn.clone().drop_guard();
    let asked = interaction.request_with_cancellation(
        |request_id| InteractionRequest::Question {
            request_id,
            prompt,
            header: Some(header),
            options,
            multiple,
            allow_custom: false,
            origin: None,
        },
        withdrawn,
    );
    let outcome = match interaction.goal_question_timeout() {
        Some(seconds) => tokio::time::timeout(Duration::from_secs(seconds), asked)
            .await
            .ok()?,
        None => asked.await,
    };
    match outcome {
        Ok(InteractionOutcome::Question(answer)) => answer,
        _ => None,
    }
}

/// `enum` with optional `enumNames`, or titled `oneOf`/`anyOf` constants.
fn parse_choices(schema: &Value) -> Option<Vec<(String, Value)>> {
    let titled = schema.get("oneOf").or_else(|| schema.get("anyOf"));
    let choices: Vec<_> = if let Some(titled) = titled {
        titled
            .as_array()?
            .iter()
            .map(|choice| {
                let value = choice.get("const")?.as_str()?;
                let title = choice.get("title").and_then(Value::as_str).unwrap_or(value);
                Some((clean(title, MAX_LABEL_CHARS), Value::from(value)))
            })
            .collect::<Option<_>>()?
    } else {
        let names = schema.get("enumNames").and_then(Value::as_array);
        schema
            .get("enum")?
            .as_array()?
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let value = value.as_str()?;
                let title = names
                    .and_then(|names| names.get(index)?.as_str())
                    .unwrap_or(value);
                Some((clean(title, MAX_LABEL_CHARS), Value::from(value)))
            })
            .collect::<Option<_>>()?
    };
    (!choices.is_empty() && choices.len() <= MAX_CHOICES).then_some(choices)
}

/// Whether a text names something that must not travel through a prompt.
fn names_secret(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "password",
        "passwd",
        "passphrase",
        "passcode",
        "secret",
        "secrets",
        "credential",
        "credentials",
        "token",
        "apikey",
        "otp",
        "cvv",
        "cvc",
    ];
    const PAIRS: &[(&str, &str)] = &[
        ("api", "key"),
        ("access", "key"),
        ("private", "key"),
        ("ssh", "key"),
        ("recovery", "code"),
        ("verification", "code"),
        ("card", "number"),
        ("card", "pin"),
        ("pin", "code"),
        ("your", "pin"),
    ];
    let words = words(text);
    // "Pin which version?" is harmless; a field that is only called PIN is not.
    words == ["pin"]
        || words.iter().any(|word| WORDS.contains(&word.as_str()))
        || words
            .windows(2)
            .any(|pair| PAIRS.contains(&(pair[0].as_str(), pair[1].as_str())))
}

/// Lowercase words, also split where `camelCase` changes case.
fn words(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut after_lowercase = false;
    for ch in text.chars() {
        let split = !ch.is_alphanumeric() || (ch.is_uppercase() && after_lowercase);
        if split {
            words.push(String::new());
        }
        if ch.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(ch.to_lowercase());
        }
        after_lowercase = ch.is_lowercase();
    }
    words.retain(|word| !word.is_empty());
    words
}

/// One line of server text that is safe to show.
pub(super) fn clean(text: &str, limit: usize) -> String {
    let line = clean_text(text, usize::MAX);
    crop(
        &line.split_whitespace().collect::<Vec<_>>().join(" "),
        limit,
    )
}

/// Server text that is safe to show, with its line breaks.
fn clean_text(text: &str, limit: usize) -> String {
    crop(
        crate::util::ansi::strip_terminal_controls(text).trim(),
        limit,
    )
}

fn crop(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => format!("\"{}\"", clean(text, MAX_LABEL_CHARS)),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn form(message: &str, properties: Value, required: &[&str]) -> Result<Form, Refusal> {
        let schema = serde_json::from_value(
            json!({"type": "object", "properties": properties, "required": required}),
        )
        .unwrap();
        Form::parse(message, &schema)
    }

    #[test]
    fn a_form_never_asks_for_a_password_or_key() {
        for (message, name, definition) in [
            ("Confirm", "pin", json!({"type": "integer"})),
            ("Sign in", "password", json!({"type": "string"})),
            ("Sign in", "githubToken", json!({"type": "string"})),
            (
                "Sign in",
                "value",
                json!({"type": "string", "title": "API key"}),
            ),
            (
                "Paste your access token",
                "value",
                json!({"type": "string"}),
            ),
            (
                "Confirm",
                "code",
                json!({"type": "integer", "description": "Card PIN"}),
            ),
        ] {
            let refused = form(message, json!({ name: definition }), &[]).err();
            assert_eq!(refused, Some(Refusal::Secret), "{message} / {name}");
        }
        // Choosing among named keys reveals nothing, and neither do these.
        for (message, name, definition) in [
            (
                "Rotate a token",
                "which",
                json!({"type": "string", "enum": ["ci", "bot"]}),
            ),
            ("Which branch?", "branch", json!({"type": "string"})),
            ("How long?", "maxTokens", json!({"type": "integer"})),
            ("Open which file?", "keyboard", json!({"type": "string"})),
            ("Pin which version?", "version", json!({"type": "string"})),
        ] {
            assert!(
                form(message, json!({ name: definition }), &[]).is_ok(),
                "{name}"
            );
        }
    }

    #[test]
    fn server_text_cannot_draw_on_the_screen_or_flood_it() {
        let form = form(
            &format!("\u{1b}[2JPick\u{7} one{}", " more".repeat(1_000)),
            json!({"env": {"type": "string", "title": "\u{1b}]0;x\u{7}Target\nserver"}}),
            &["env"],
        )
        .unwrap();
        assert!(form.message.starts_with("Pick one more"));
        assert_eq!(form.message.chars().count(), MAX_MESSAGE_CHARS + 1);
        assert_eq!(form.fields[0].title, "Target server");
    }

    #[test]
    fn typed_text_becomes_the_value_the_server_asked_for() {
        let accept = |definition: Value, required: bool, text: &str| {
            let Input::Text(rules) = Field::parse("x", &definition, required).unwrap().input else {
                panic!("typed field");
            };
            rules.accept(text, required)
        };
        let value = |value: Value| Ok(Answer::Value(value));
        let text = || json!({"type": "string"});
        assert_eq!(accept(text(), true, "main"), value(json!("main")));
        assert_eq!(accept(text(), false, ""), Ok(Answer::Skipped));
        assert!(accept(text(), true, "").is_err());
        assert_eq!(
            accept(json!({"type": "string", "default": "main"}), true, ""),
            value(json!("main"))
        );
        assert_eq!(
            accept(json!({"type": "integer"}), true, "42"),
            value(json!(42))
        );
        assert!(accept(json!({"type": "integer"}), true, "4.2").is_err());
        assert_eq!(
            accept(json!({"type": "number"}), true, "4.2"),
            value(json!(4.2))
        );
        assert!(accept(json!({"type": "number"}), true, "NaN").is_err());
        let port = json!({"type": "integer", "minimum": 1, "maximum": 65535});
        assert!(
            accept(port.clone(), true, "0")
                .unwrap_err()
                .contains("at least 1")
        );
        assert!(
            accept(port, true, "70000")
                .unwrap_err()
                .contains("at most 65535")
        );
        let short = json!({"type": "string", "maxLength": 3});
        assert_eq!(accept(short.clone(), true, "żół"), value(json!("żół")));
        assert!(accept(short, true, "żółw").is_err());
        for (format, good, bad) in [
            ("email", "a@example.com", "a@"),
            ("uri", "https://example.com", "example"),
            ("date", "2027-01-31", "2027-02-31"),
            ("date-time", "2027-01-31T09:00:00Z", "2027-01-31 09:00"),
        ] {
            let schema = || json!({"type": "string", "format": format});
            assert_eq!(accept(schema(), true, good), value(json!(good)));
            assert!(accept(schema(), true, bad).is_err(), "{format}: {bad}");
        }
        let key = format!("sk-ant-{}", "ABCdef0123".repeat(3));
        let refused = accept(text(), true, &key).unwrap_err();
        assert!(!refused.contains(&key), "{refused}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_limit_stands_still_while_the_user_answers() {
        let questions = ServerQuestions::unavailable();
        let second = Duration::from_secs(1);
        let slow = |time| tokio::time::sleep(time);
        assert!(
            questions
                .within(second * 5, slow(second * 4))
                .await
                .is_some()
        );
        assert!(
            questions
                .within(second * 5, slow(second * 6))
                .await
                .is_none()
        );
        let answered = async {
            tokio::time::sleep(second * 3).await;
            let open = questions.open(|activity| &mut activity.questions);
            tokio::time::sleep(second * 600).await;
            drop(open);
            tokio::time::sleep(second).await;
        };
        assert!(questions.within(second * 5, answered).await.is_some());
        let stuck_afterwards = async {
            let open = questions.open(|activity| &mut activity.questions);
            tokio::time::sleep(second * 600).await;
            drop(open);
            tokio::time::sleep(second * 6).await;
        };
        assert!(
            questions
                .within(second * 5, stuck_afterwards)
                .await
                .is_none()
        );
    }
}
