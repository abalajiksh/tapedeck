//! Tool arguments checked against the tool's own `inputSchema`.
//!
//! `tools/list` publishes a schema for every tool, and the tools read their
//! arguments with forgiving helpers (`arg_i64`, `arg_str`) that answer `None`
//! for anything they cannot read — so `{"limit": "lots"}` quietly became the
//! default limit, and `{"kind": 7}` the default kind. The model was told its
//! call worked when it had asked for something else. QAmcp's bad-input check
//! found ten tools doing it (2026-12-09).
//!
//! Every call is now checked against the published schema before the tool
//! runs, and a mismatch is a tool error (`isError: true`) naming the argument
//! and what it takes — the channel the spec gives to errors a model can
//! correct. One check, read off the same schema `tools/list` sends, so the
//! promise and the enforcement cannot drift apart.
//!
//! It implements the keywords the catalogue uses and no more;
//! `every_keyword_in_the_catalogue_is_one_this_checks` fails the build when a
//! tool reaches for one it does not.

use serde_json::Value;

/// The keywords [`check`] understands. `description` and `title` are prose.
/// Read only by the test that holds the catalogue to this list.
#[cfg(test)]
const KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "enum",
    "items",
    "minItems",
    "maxItems",
    "description",
    "title",
];

/// Whether `args` is what `schema` describes; the first problem, if not.
///
/// Whole numbers sent as floats are already integers by the time this runs
/// (`protocol::parse` normalises `params`, #119).
pub fn check(schema: &Value, args: &Value) -> Result<(), String> {
    at(schema, args, "")
}

fn at(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let name = || if path.is_empty() { "The arguments".to_string() } else { format!("`{path}`") };

    if let Some(want) = schema.get("type") {
        let types: Vec<&str> = match want {
            Value::String(t) => vec![t.as_str()],
            Value::Array(ts) => ts.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        if !types.is_empty() && !types.iter().any(|t| is_type(value, t)) {
            return Err(format!("{} must be {}; got {}", name(), article(&types), shown(value)));
        }
    }

    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.contains(value) {
            let list: Vec<String> = allowed.iter().map(|v| v.to_string()).collect();
            return Err(format!(
                "{} must be one of {}; got {}",
                name(),
                list.join(", "),
                shown(value)
            ));
        }
    }

    if let Value::Object(map) = value {
        let props = schema.get("properties").and_then(Value::as_object);
        for key in schema.get("required").and_then(Value::as_array).into_iter().flatten() {
            if let Some(key) = key.as_str() {
                if !map.contains_key(key) {
                    return Err(format!("`{}` is required", join(path, key)));
                }
            }
        }
        for (key, v) in map {
            match props.and_then(|p| p.get(key)) {
                Some(sub) => at(sub, v, &join(path, key))?,
                None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                    let known: Vec<&str> =
                        props.map(|p| p.keys().map(String::as_str).collect()).unwrap_or_default();
                    return Err(if known.is_empty() {
                        format!("{} take nothing; got `{}`", name(), join(path, key))
                    } else {
                        format!(
                            "`{}` is not an argument here; the arguments are {}",
                            join(path, key),
                            known.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ")
                        )
                    });
                }
                None => {}
            }
        }
    }

    if let Value::Array(items) = value {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
            if (items.len() as u64) < min {
                return Err(format!("{} needs at least {min} item(s)", name()));
            }
        }
        if let Some(max) = schema.get("maxItems").and_then(Value::as_u64) {
            if items.len() as u64 > max {
                return Err(format!("{} takes at most {max} item(s); got {}", name(), items.len()));
            }
        }
        if let Some(item) = schema.get("items") {
            for (i, v) in items.iter().enumerate() {
                at(item, v, &format!("{}[{i}]", if path.is_empty() { "arguments" } else { path }))?;
            }
        }
    }
    Ok(())
}

fn is_type(v: &Value, t: &str) -> bool {
    match t {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "null" => v.is_null(),
        _ => true,
    }
}

fn article(types: &[&str]) -> String {
    types
        .iter()
        .map(|t| match *t {
            "integer" => "a whole number",
            "number" => "a number",
            "string" => "a string",
            "boolean" => "true or false",
            "object" => "an object",
            "array" => "a list",
            "null" => "null",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" or ")
}

/// The value as the model sent it, cut short.
fn shown(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer" },
                "kind": { "type": "string", "enum": ["artists", "albums"] },
                "social": { "type": "boolean" },
                "steps": {
                    "type": "array", "minItems": 1, "maxItems": 2,
                    "items": {
                        "type": "object",
                        "properties": { "gear": { "type": "string" } },
                        "required": ["gear"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["kind"],
            "additionalProperties": false
        })
    }

    #[test]
    fn what_the_schema_describes_passes() {
        assert_eq!(check(&schema(), &json!({ "kind": "artists" })), Ok(()));
        assert_eq!(
            check(
                &schema(),
                &json!({ "kind": "albums", "limit": 5, "social": false, "steps": [{ "gear": "DAC" }] })
            ),
            Ok(())
        );
    }

    #[test]
    fn what_qamcp_sent_is_refused_with_the_argument_named() {
        for (args, want) in [
            (
                json!({ "kind": "artists", "limit": "lots" }),
                "`limit` must be a whole number; got \"lots\"",
            ),
            (json!({ "kind": 7 }), "`kind` must be a string; got 7"),
            (
                json!({ "kind": "tracks" }),
                "`kind` must be one of \"artists\", \"albums\"; got \"tracks\"",
            ),
            (json!({ "kind": "artists", "limit": 2.5 }), "`limit` must be a whole number; got 2.5"),
            (json!({}), "`kind` is required"),
            (json!({ "kind": "artists", "colour": "red" }), "`colour` is not an argument here"),
            (json!({ "kind": "artists", "steps": [] }), "`steps` needs at least 1"),
            (json!({ "kind": "artists", "steps": [{}, {}, {}] }), "`steps` takes at most 2"),
            (
                json!({ "kind": "artists", "steps": [{ "gear": 1 }] }),
                "`steps[0].gear` must be a string",
            ),
            (json!("artists"), "The arguments must be an object"),
        ] {
            let err = check(&schema(), &args).unwrap_err();
            assert!(err.starts_with(want), "{args}: {err}");
        }
    }

    #[test]
    fn a_tool_that_takes_nothing_says_so() {
        let none = json!({ "type": "object", "additionalProperties": false });
        assert_eq!(check(&none, &json!({})), Ok(()));
        assert!(check(&none, &json!({ "x": 1 })).unwrap_err().contains("take nothing"));
    }

    #[test]
    fn every_keyword_in_the_catalogue_is_one_this_checks() {
        fn walk(schema: &Value, tool: &str, out: &mut Vec<String>) {
            let Some(map) = schema.as_object() else { return };
            for (k, v) in map {
                if !KEYWORDS.contains(&k.as_str()) {
                    out.push(format!("{tool}: {k}"));
                }
                match k.as_str() {
                    "properties" => {
                        for sub in v.as_object().into_iter().flat_map(|m| m.values()) {
                            walk(sub, tool, out);
                        }
                    }
                    "items" => walk(v, tool, out),
                    _ => {}
                }
            }
        }
        let mut unknown = Vec::new();
        for t in super::super::tools::catalogue() {
            walk(&t.schema, t.name, &mut unknown);
        }
        assert!(
            unknown.is_empty(),
            "tool schemas use keywords mcp::args does not enforce — teach it them, or the \
             schema promises a check nobody makes: {unknown:?}"
        );
    }

    #[test]
    fn every_tool_accepts_an_empty_call_unless_it_requires_something() {
        for t in super::super::tools::catalogue() {
            let required = t.schema.get("required").and_then(Value::as_array).map_or(0, Vec::len);
            assert_eq!(check(&t.schema, &json!({})).is_ok(), required == 0, "{}", t.name);
        }
    }
}
