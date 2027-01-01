//! `--output-schema`: a final answer that is JSON in the caller's shape.
//!
//! Bonsai checks the answer itself, so this works with every provider. A
//! schema that uses a keyword this checker does not know is refused, because
//! an ignored rule would let a wrong answer through.

use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Map, Value};

/// How often a wrong answer goes back to the model.
pub(crate) const SHAPE_RETRIES: usize = 2;
const MAX_SCHEMA_BYTES: u64 = 64 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_PROBLEMS: usize = 10;

/// Keywords that describe a value without restricting it.
const ANNOTATIONS: [&str; 15] = [
    "$schema",
    "$id",
    "$comment",
    "$defs",
    "definitions",
    "title",
    "description",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "format",
    "contentEncoding",
    "contentMediaType",
];
const TYPES: [&str; 7] = [
    "null", "boolean", "object", "array", "number", "integer", "string",
];

/// A checked JSON Schema for the final answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputSchema {
    root: Value,
}

/// An answer that matches the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) value: Value,
    /// The JSON as the model wrote it, so its key order stays.
    pub(crate) text: String,
}

/// The answer, or everything that is wrong with it.
pub(crate) type CheckedAnswer = Result<Answer, Vec<String>>;

/// Programs get the value itself. `text` only serves the `text` format.
impl serde::Serialize for Answer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

impl OutputSchema {
    /// Read and check the schema in `path`.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or is not a schema Bonsai can check.
    pub(crate) fn load(path: &str) -> Result<Self> {
        // One line with the cause: usage errors print only the top message.
        Self::read(Path::new(path)).map_err(|error| {
            anyhow::anyhow!("Cannot use the --output-schema file {path}: {error:#}")
        })
    }

    fn read(file: &Path) -> Result<Self> {
        let size = std::fs::metadata(file)?.len();
        ensure!(size <= MAX_SCHEMA_BYTES, "it is larger than 64 KB");
        let text = std::fs::read_to_string(file)?;
        Self::new(serde_json::from_str(&text).context("it is not JSON")?)
    }

    pub(super) fn new(root: Value) -> Result<Self> {
        ensure!(root.is_object(), "a schema must be a JSON object");
        let schema = Self { root };
        schema.inspect(&schema.root, "#", 0)?;
        Ok(schema)
    }

    /// What the system prompt says about the final answer.
    pub(crate) fn system_prompt_contract(&self) -> String {
        format!(
            "A program reads your final message. It must be one JSON value that matches this JSON Schema, with no other text and no code fence. Messages before it may be normal text.\n{}",
            self.root
        )
    }

    /// The JSON in a final message, or what is wrong with it.
    pub(crate) fn check(&self, output: &str) -> CheckedAnswer {
        let (text, value) = find_json(output).map_err(|problem| vec![problem])?;
        let mut problems = Vec::new();
        self.validate(&self.root, &value, "", 0, &mut problems);
        if problems.is_empty() {
            return Ok(Answer {
                value,
                text: text.to_owned(),
            });
        }
        let more = problems.len().saturating_sub(MAX_PROBLEMS);
        problems.truncate(MAX_PROBLEMS);
        if more > 0 {
            problems.push(format!("and {more} more"));
        }
        Err(problems)
    }

    /// Refuse what [`Self::validate`] could not check.
    fn inspect(&self, schema: &Value, at: &str, depth: usize) -> Result<()> {
        ensure!(depth < MAX_DEPTH, "{at}: nested too deeply");
        let rules = match schema {
            Value::Bool(_) => return Ok(()),
            Value::Object(rules) => rules,
            _ => bail!("{at}: a schema must be an object, true or false"),
        };
        for (keyword, rule) in rules {
            let here = format!("{at}/{keyword}");
            let each = |schemas: Vec<(String, &Value)>| {
                schemas.into_iter().try_for_each(|(name, schema)| {
                    self.inspect(schema, &format!("{here}/{name}"), depth + 1)
                })
            };
            match keyword.as_str() {
                "$defs" | "definitions" | "properties" | "patternProperties" => {
                    let schemas = rule
                        .as_object()
                        .with_context(|| format!("{here}: must be an object"))?;
                    if keyword == "patternProperties" {
                        for pattern in schemas.keys() {
                            compile(pattern).with_context(|| here.clone())?;
                        }
                    }
                    each(
                        schemas
                            .iter()
                            .map(|(name, schema)| (name.clone(), schema))
                            .collect(),
                    )?;
                }
                "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                    let schemas = rule
                        .as_array()
                        .filter(|schemas| !schemas.is_empty())
                        .with_context(|| format!("{here}: must be a non-empty list"))?;
                    each(
                        schemas
                            .iter()
                            .enumerate()
                            .map(|(i, s)| (i.to_string(), s))
                            .collect(),
                    )?;
                }
                "items" | "additionalProperties" | "not" | "contains" | "propertyNames" => {
                    self.inspect(rule, &here, depth + 1)?;
                }
                "$ref" => {
                    rule.as_str()
                        .and_then(|reference| self.resolve(reference))
                        .with_context(|| format!("{here}: {rule} does not point into this file"))?;
                    self.ensure_reference_ends(schema, &here)?;
                }
                "type" => {
                    let known =
                        |name: &Value| name.as_str().is_some_and(|name| TYPES.contains(&name));
                    let valid = match rule {
                        Value::Array(names) => !names.is_empty() && names.iter().all(known),
                        name => known(name),
                    };
                    ensure!(valid, "{here}: unknown type {rule}");
                }
                "required" => ensure!(
                    rule.as_array()
                        .is_some_and(|names| names.iter().all(Value::is_string)),
                    "{here}: must be a list of names"
                ),
                "enum" => ensure!(
                    rule.as_array().is_some_and(|values| !values.is_empty()),
                    "{here}: must be a non-empty list"
                ),
                "pattern" => {
                    let pattern = rule
                        .as_str()
                        .with_context(|| format!("{here}: must be text"))?;
                    compile(pattern).with_context(|| here.clone())?;
                }
                "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties"
                | "maxProperties" => {
                    ensure!(rule.is_u64(), "{here}: must be a whole number, 0 or more");
                }
                "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
                    ensure!(rule.is_number(), "{here}: must be a number");
                }
                "multipleOf" => ensure!(
                    rule.as_f64().is_some_and(|step| step > 0.0),
                    "{here}: must be a number above 0"
                ),
                "uniqueItems" => ensure!(rule.is_boolean(), "{here}: must be true or false"),
                "const" => {}
                known if ANNOTATIONS.contains(&known) => {}
                _ => bail!("{here}: Bonsai cannot check this keyword"),
            }
        }
        Ok(())
    }

    /// `$ref` to `$ref` and back would never reach a rule.
    fn ensure_reference_ends(&self, schema: &Value, at: &str) -> Result<()> {
        let mut current = schema;
        for _ in 0..MAX_DEPTH {
            let Some(next) = current
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|reference| self.resolve(reference))
            else {
                return Ok(());
            };
            current = next;
        }
        bail!("{at}: the reference points back to itself")
    }

    fn resolve(&self, reference: &str) -> Option<&Value> {
        self.root.pointer(reference.strip_prefix('#')?)
    }

    fn validate(
        &self,
        schema: &Value,
        value: &Value,
        at: &str,
        depth: usize,
        problems: &mut Vec<String>,
    ) {
        let place = if at.is_empty() { "the answer" } else { at };
        if depth >= MAX_DEPTH {
            problems.push(format!("{place}: nested too deeply"));
            return;
        }
        let rules = match schema {
            Value::Object(rules) => rules,
            Value::Bool(false) => {
                problems.push(format!("{place}: not allowed"));
                return;
            }
            _ => return,
        };
        if let Some(target) = rules
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| self.resolve(reference))
        {
            self.validate(target, value, at, depth + 1, problems);
        }
        if let Some(expected) = rules.get("type")
            && !has_type(value, expected)
        {
            // The other rules would only repeat this.
            problems.push(format!(
                "{place}: expected {}, got {}",
                type_names(expected),
                type_name(value)
            ));
            return;
        }
        if let Some(allowed) = rules.get("enum").and_then(Value::as_array)
            && !allowed.iter().any(|allowed| same(allowed, value))
        {
            let allowed: Vec<_> = allowed.iter().map(Value::to_string).collect();
            problems.push(format!("{place}: must be one of {}", allowed.join(", ")));
        }
        if let Some(expected) = rules.get("const")
            && !same(expected, value)
        {
            problems.push(format!("{place}: must be {expected}"));
        }
        self.validate_choices(rules, value, at, depth, problems);
        match value {
            Value::Object(fields) => self.validate_object(rules, fields, at, depth, problems),
            Value::Array(items) => self.validate_array(rules, items, at, depth, problems),
            Value::String(text) => validate_string(rules, text, place, problems),
            Value::Number(number) => validate_number(rules, number, place, problems),
            Value::Null | Value::Bool(_) => {}
        }
    }

    fn matches(&self, schema: &Value, value: &Value, depth: usize) -> bool {
        let mut problems = Vec::new();
        self.validate(schema, value, "", depth + 1, &mut problems);
        problems.is_empty()
    }

    fn validate_choices(
        &self,
        rules: &Map<String, Value>,
        value: &Value,
        at: &str,
        depth: usize,
        problems: &mut Vec<String>,
    ) {
        let place = if at.is_empty() { "the answer" } else { at };
        let schemas = |keyword: &str| rules.get(keyword).and_then(Value::as_array);
        for schema in schemas("allOf").into_iter().flatten() {
            self.validate(schema, value, at, depth + 1, problems);
        }
        if let Some(choices) = schemas("anyOf")
            && !choices.iter().any(|one| self.matches(one, value, depth))
        {
            problems.push(format!("{place}: matches none of the allowed shapes"));
        }
        if let Some(choices) = schemas("oneOf") {
            let matching = choices
                .iter()
                .filter(|one| self.matches(one, value, depth))
                .count();
            if matching != 1 {
                problems.push(format!(
                    "{place}: must match exactly one of the allowed shapes, matches {matching}"
                ));
            }
        }
        if let Some(refused) = rules.get("not")
            && self.matches(refused, value, depth)
        {
            problems.push(format!("{place}: has a shape that is not allowed"));
        }
    }

    fn validate_object(
        &self,
        rules: &Map<String, Value>,
        fields: &Map<String, Value>,
        at: &str,
        depth: usize,
        problems: &mut Vec<String>,
    ) {
        let place = if at.is_empty() { "the answer" } else { at };
        for name in rules
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| !fields.contains_key(*name))
        {
            problems.push(format!("{place}: missing \"{name}\""));
        }
        check_count(rules, "Properties", "fields", fields.len(), place, problems);
        let known = rules.get("properties").and_then(Value::as_object);
        let patterns: Vec<_> = rules
            .get("patternProperties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(pattern, schema)| Some((compile(pattern).ok()?, schema)))
            .collect();
        for (name, field) in fields {
            let here = format!("{at}/{}", name.replace('~', "~0").replace('/', "~1"));
            if let Some(names) = rules.get("propertyNames")
                && !self.matches(names, &Value::String(name.clone()), depth)
            {
                problems.push(format!("{here}: this name is not allowed"));
            }
            let mut described = false;
            let named = known.and_then(|known| known.get(name));
            let by_pattern = patterns
                .iter()
                .filter(|(pattern, _)| pattern.is_match(name))
                .map(|(_, schema)| *schema);
            for schema in named.into_iter().chain(by_pattern) {
                described = true;
                self.validate(schema, field, &here, depth + 1, problems);
            }
            if !described && let Some(other) = rules.get("additionalProperties") {
                self.validate(other, field, &here, depth + 1, problems);
            }
        }
    }

    fn validate_array(
        &self,
        rules: &Map<String, Value>,
        items: &[Value],
        at: &str,
        depth: usize,
        problems: &mut Vec<String>,
    ) {
        let place = if at.is_empty() { "the answer" } else { at };
        check_count(rules, "Items", "items", items.len(), place, problems);
        let first = rules
            .get("prefixItems")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for (index, item) in items.iter().enumerate() {
            if let Some(schema) = first.get(index).or_else(|| rules.get("items")) {
                self.validate(schema, item, &format!("{at}/{index}"), depth + 1, problems);
            }
        }
        if let Some(wanted) = rules.get("contains")
            && !items.iter().any(|item| self.matches(wanted, item, depth))
        {
            problems.push(format!("{place}: no item has the required shape"));
        }
        let repeated = || {
            items
                .iter()
                .enumerate()
                .any(|(index, item)| items[..index].iter().any(|earlier| same(earlier, item)))
        };
        if rules.get("uniqueItems") == Some(&Value::Bool(true)) && repeated() {
            problems.push(format!("{place}: items must not repeat"));
        }
    }
}

/// The follow-up that sends a wrong answer back.
pub(crate) fn retry_prompt(problems: &[String]) -> String {
    format!(
        "Your final message does not match the required JSON Schema:\n- {}\n\nReply with the corrected JSON value only. Do not change any files.",
        problems.join("\n- ")
    )
}

/// One line for the error output and the saved task result.
pub(crate) fn failure_detail(problems: &[String]) -> String {
    format!(
        "the answer does not match --output-schema: {}",
        problems.join("; ")
    )
}

/// The whole message, or else its last fenced block.
fn find_json(output: &str) -> Result<(&str, Value), String> {
    let whole = output.trim();
    let problem = match serde_json::from_str(whole) {
        Ok(value) => return Ok((whole, value)),
        Err(problem) => problem,
    };
    if let Some(block) = last_fenced_block(whole)
        && let Ok(value) = serde_json::from_str(block)
    {
        return Ok((block, value));
    }
    Err(format!("the answer is not JSON ({problem})"))
}

fn last_fenced_block(text: &str) -> Option<&str> {
    let before_end = &text[..text.rfind("```")?];
    let block = &before_end[before_end.rfind("```")? + 3..];
    Some(block.split_once('\n')?.1.trim())
}

fn compile(pattern: &str) -> Result<regex::Regex> {
    regex::Regex::new(pattern).with_context(|| format!("cannot use the pattern {pattern:?}"))
}

fn has_type(value: &Value, expected: &Value) -> bool {
    match expected {
        Value::Array(names) => names.iter().any(|name| has_type(value, name)),
        name => match name.as_str() {
            Some("integer") => {
                value.is_i64()
                    || value.is_u64()
                    || value.as_f64().is_some_and(|number| number.fract() == 0.0)
            }
            Some("number") => value.is_number(),
            Some(name) => name == type_name(value),
            None => false,
        },
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn type_names(expected: &Value) -> String {
    match expected {
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" or "),
        name => name.as_str().unwrap_or_default().to_owned(),
    }
}

/// JSON Schema equality: `1` and `1.0` are the same number.
fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a == b || a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(name, a)| b.get(name).is_some_and(|b| same(a, b)))
        }
        _ => left == right,
    }
}

fn check_count(
    rules: &Map<String, Value>,
    keyword: &str,
    what: &str,
    count: usize,
    place: &str,
    problems: &mut Vec<String>,
) {
    let limit = |side: &str| {
        rules
            .get(&format!("{side}{keyword}"))
            .and_then(Value::as_u64)
    };
    let count = count as u64;
    if let Some(least) = limit("min").filter(|least| count < *least) {
        problems.push(format!(
            "{place}: has {count} {what}, needs at least {least}"
        ));
    }
    if let Some(most) = limit("max").filter(|most| count > *most) {
        problems.push(format!(
            "{place}: has {count} {what}, at most {most} allowed"
        ));
    }
}

fn validate_string(
    rules: &Map<String, Value>,
    text: &str,
    place: &str,
    problems: &mut Vec<String>,
) {
    check_count(
        rules,
        "Length",
        "characters",
        text.chars().count(),
        place,
        problems,
    );
    if let Some(pattern) = rules.get("pattern").and_then(Value::as_str)
        && !compile(pattern).is_ok_and(|compiled| compiled.is_match(text))
    {
        problems.push(format!("{place}: must match the pattern {pattern}"));
    }
}

fn validate_number(
    rules: &Map<String, Value>,
    number: &serde_json::Number,
    place: &str,
    problems: &mut Vec<String>,
) {
    let Some(number) = number.as_f64() else {
        return;
    };
    for (keyword, words, allowed) in [
        ("minimum", "at least", f64::ge as fn(&f64, &f64) -> bool),
        ("maximum", "at most", f64::le),
        ("exclusiveMinimum", "above", f64::gt),
        ("exclusiveMaximum", "below", f64::lt),
    ] {
        if let Some(limit) = rules.get(keyword)
            && limit
                .as_f64()
                .is_some_and(|limit| !allowed(&number, &limit))
        {
            problems.push(format!("{place}: must be {words} {limit}"));
        }
    }
    if let Some(step) = rules.get("multipleOf").and_then(Value::as_f64) {
        let times = number / step;
        // 0.3 / 0.1 is not exactly 3.
        if (times - times.round()).abs() > 1e-9 * times.abs().max(1.0) {
            problems.push(format!("{place}: must be a multiple of {step}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(root: Value) -> OutputSchema {
        OutputSchema::new(root).unwrap()
    }

    fn problems(root: Value, answer: Value) -> Vec<String> {
        schema(root)
            .check(&answer.to_string())
            .err()
            .unwrap_or_default()
    }

    #[test]
    fn a_wrong_answer_names_every_place_that_is_wrong() {
        let report = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": ["files", "risk"],
            "additionalProperties": false,
            "properties": {
                "files": {"type": "array", "minItems": 1, "items": {"$ref": "#/$defs/file"}},
                "risk": {"enum": ["low", "high"]}
            },
            "$defs": {"file": {
                "type": "object",
                "required": ["path"],
                "properties": {"path": {"type": "string", "minLength": 1}, "lines": {"type": "integer", "minimum": 0}}
            }}
        });
        let good = json!({"files": [{"path": "a.rs", "lines": 3.0}], "risk": "low"});
        assert!(problems(report.clone(), good).is_empty());
        assert_eq!(
            problems(
                report.clone(),
                json!({"files": [{"path": "", "lines": -1}, {"lines": "3"}], "risk": "odd", "x/y": 1})
            ),
            [
                "/files/0/path: has 0 characters, needs at least 1",
                "/files/0/lines: must be at least 0",
                "/files/1: missing \"path\"",
                "/files/1/lines: expected integer, got string",
                "/risk: must be one of \"low\", \"high\"",
                "/x~1y: not allowed",
            ]
        );
        assert_eq!(
            problems(report, json!([])),
            ["the answer: expected object, got array"]
        );
    }

    #[test]
    fn every_supported_rule_is_checked() {
        for (rules, good, bad) in [
            (json!({"const": 1}), json!(1.0), json!(2)),
            (json!({"type": ["string", "null"]}), json!(null), json!(1)),
            (json!({"maxLength": 2}), json!("żó"), json!("abc")),
            (json!({"pattern": "^v\\d+$"}), json!("v1"), json!("1")),
            (json!({"maximum": 5}), json!(5), json!(6)),
            (json!({"exclusiveMinimum": 1}), json!(2), json!(1)),
            (json!({"exclusiveMaximum": 1}), json!(0), json!(1)),
            (json!({"multipleOf": 0.1}), json!(0.3), json!(0.35)),
            (json!({"maxItems": 1}), json!([1]), json!([1, 2])),
            (json!({"uniqueItems": true}), json!([1, 2]), json!([1, 1.0])),
            (
                json!({"contains": {"type": "string"}}),
                json!([1, "a"]),
                json!([1]),
            ),
            (
                json!({"prefixItems": [{"type": "string"}], "items": false}),
                json!(["a"]),
                json!(["a", 1]),
            ),
            (
                json!({"maxProperties": 1}),
                json!({"a": 1}),
                json!({"a": 1, "b": 2}),
            ),
            (
                json!({"propertyNames": {"maxLength": 1}}),
                json!({"a": 1}),
                json!({"ab": 1}),
            ),
            (
                json!({"patternProperties": {"^n_": {"type": "number"}}, "additionalProperties": false}),
                json!({"n_a": 1}),
                json!({"n_a": "1"}),
            ),
            (
                json!({"allOf": [{"minimum": 1}, {"maximum": 3}]}),
                json!(2),
                json!(4),
            ),
            (
                json!({"anyOf": [{"type": "string"}, {"minimum": 3}]}),
                json!("a"),
                json!(1),
            ),
            (
                json!({"oneOf": [{"minimum": 1}, {"minimum": 3}]}),
                json!(2),
                json!(4),
            ),
            (json!({"not": {"type": "null"}}), json!(1), json!(null)),
        ] {
            assert!(problems(rules.clone(), good).is_empty(), "{rules}");
            assert_eq!(problems(rules.clone(), bad).len(), 1, "{rules}");
        }
    }

    #[test]
    fn a_schema_that_cannot_be_checked_is_refused() {
        for (root, expected) in [
            (json!([]), "must be a JSON object"),
            (json!({"type": "text"}), "#/type: unknown type"),
            (
                json!({"properties": {"a": {"if": {}}}}),
                "#/properties/a/if",
            ),
            (json!({"$ref": "other.json#/a"}), "does not point into"),
            (json!({"$ref": "#"}), "points back to itself"),
            (json!({"pattern": "("}), "#/pattern"),
            (json!({"minItems": -1}), "#/minItems"),
            (json!({"enum": []}), "#/enum"),
            (json!({"items": 3}), "#/items"),
        ] {
            let error = format!("{:#}", OutputSchema::new(root).unwrap_err());
            assert!(error.contains(expected), "{error}");
        }
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("s.json");
        let path = file.to_str().unwrap();
        assert!(OutputSchema::load(path).is_err());
        std::fs::write(&file, "{").unwrap();
        assert!(
            OutputSchema::load(path)
                .unwrap_err()
                .to_string()
                .contains("is not JSON")
        );
        std::fs::write(&file, r#"{"type":"object"}"#).unwrap();
        assert!(OutputSchema::load(path).is_ok());
    }

    #[test]
    fn a_recursive_schema_ends_on_deep_answers() {
        let tree = json!({"type": "array", "items": {"$ref": "#"}});
        assert!(problems(tree.clone(), json!([[], [[]]])).is_empty());
        let deep = (0..80).fold(json!([]), |inner, _| json!([inner]));
        assert_eq!(problems(tree, deep).len(), 1);
    }

    #[test]
    fn json_is_found_alone_or_in_the_last_fence() {
        let any = schema(json!({"type": "object"}));
        for output in [
            " {\"b\": 1, \"a\": 2}\n",
            "```json\n{\"b\": 1, \"a\": 2}\n```",
            "First:\n```\n{}\n```\nThe result:\n```json\n{\"b\": 1, \"a\": 2}\n```\nDone.",
        ] {
            let answer = any.check(output).unwrap();
            assert_eq!(answer.text, "{\"b\": 1, \"a\": 2}", "{output}");
        }
        for output in ["", "All done.", "Result: {\"a\": 1}", "```{}```"] {
            let problems = any.check(output).unwrap_err();
            assert!(
                problems[0].starts_with("the answer is not JSON"),
                "{output}"
            );
        }
    }
}
