//! JSONC (JSON-with-comments) parsing adapter.
//!
//! `devcontainer.json` files are conventionally JSONC: standard JSON plus `//` and
//! `/* */` comments and optional trailing commas. This module wraps the
//! [`jsonc-parser`](https://docs.rs/jsonc-parser) crate and translates its AST into
//! [`serde_json::Value`] so the rest of the codebase can keep consuming `Value`s
//! unchanged.
//!
//! Object key order is preserved end-to-end: `jsonc-parser` is compiled with the
//! `preserve_order` feature (its `JsonObject` is backed by an `IndexMap`), and the
//! conversion inserts entries into a `serde_json::Map` in encounter order. The
//! `serde_json` crate in this workspace is built with `preserve_order`, so the
//! `Map` itself is also order-preserving.

use crate::errors::{ConfigError, DeaconError, Result};
use jsonc_parser::{JsonValue, ParseOptions, parse_to_value};
use serde_json::{Map, Number, Value};

/// Parse a JSONC string into a `serde_json::Value`.
///
/// Accepts the full set of JSONC conveniences (single-line and block comments,
/// trailing commas). JSON5-only sugar (single-quoted strings, hexadecimal
/// numbers, unary `+`, unquoted property names) is also tolerated by the
/// underlying parser's default options; real-world `devcontainer.json` files
/// do not use it, but we keep the permissive defaults to match the prior
/// `json5`-based behaviour.
///
/// Returns `ConfigError::Parsing` on malformed input or on a number literal
/// that cannot be represented as a `serde_json::Number`.
pub fn parse(text: &str) -> Result<Value> {
    let parsed = parse_to_value(text, &ParseOptions::default()).map_err(|e| {
        DeaconError::Config(ConfigError::Parsing {
            message: format!("JSONC parsing error: {}", e),
        })
    })?;

    match parsed {
        Some(value) => convert(value),
        None => Ok(Value::Null),
    }
}

/// A key that one object of a JSONC document names more than once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateKey {
    /// The keys leading to the object, outermost first; an array element is
    /// `[<index>]`. Empty for the top-level object.
    pub path: Vec<String>,
    /// The repeated key.
    pub key: String,
    /// How many times the object names it (at least 2).
    pub count: usize,
}

/// Every key that appears more than once in one object of `text`, in document
/// order (#1024).
///
/// [`parse`] keeps the LAST occurrence of a repeated key, as the reference
/// CLI's parser does, so the earlier ones are gone by the time a `Value` exists;
/// this reads the syntax tree instead, which still has every property. A
/// document that does not parse has no answer here (empty).
pub fn duplicate_keys(text: &str) -> Vec<DuplicateKey> {
    use jsonc_parser::ast::Value as Ast;

    fn walk(value: &Ast<'_>, path: &mut Vec<String>, out: &mut Vec<DuplicateKey>) {
        match value {
            Ast::Object(object) => {
                let mut counts: indexmap::IndexMap<&str, usize> = indexmap::IndexMap::new();
                for property in &object.properties {
                    *counts.entry(property.name.as_str()).or_default() += 1;
                }
                out.extend(
                    counts
                        .iter()
                        .filter(|(_, count)| **count > 1)
                        .map(|(key, count)| DuplicateKey {
                            path: path.clone(),
                            key: (*key).to_string(),
                            count: *count,
                        }),
                );
                for property in &object.properties {
                    path.push(property.name.as_str().to_string());
                    walk(&property.value, path, out);
                    path.pop();
                }
            }
            Ast::Array(array) => {
                for (index, element) in array.elements.iter().enumerate() {
                    path.push(format!("[{index}]"));
                    walk(element, path, out);
                    path.pop();
                }
            }
            _ => {}
        }
    }

    let Ok(parsed) = jsonc_parser::parse_to_ast(
        text,
        &jsonc_parser::CollectOptions::default(),
        &ParseOptions::default(),
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(value) = &parsed.value {
        walk(value, &mut Vec::new(), &mut out);
    }
    out
}

fn convert(value: JsonValue<'_>) -> Result<Value> {
    Ok(match value {
        JsonValue::Null => Value::Null,
        JsonValue::Boolean(b) => Value::Bool(b),
        JsonValue::String(s) => Value::String(s.into_owned()),
        JsonValue::Number(raw) => Value::Number(parse_number(raw)?),
        JsonValue::Array(arr) => {
            let elems = arr.take_inner();
            let mut out = Vec::with_capacity(elems.len());
            for el in elems {
                out.push(convert(el)?);
            }
            Value::Array(out)
        }
        JsonValue::Object(obj) => {
            let mut map = Map::with_capacity(obj.len());
            for (k, v) in obj.into_iter() {
                map.insert(k.into_owned(), convert(v)?);
            }
            Value::Object(map)
        }
    })
}

fn parse_number(raw: &str) -> Result<Number> {
    // Strip optional unary plus, accepted by jsonc-parser with default options.
    let stripped = raw.strip_prefix('+').unwrap_or(raw);

    // Hexadecimal: jsonc-parser tolerates `0x...` / `-0x...`. JSON itself
    // does not, but we preserve permissive semantics by converting to i64.
    let (sign, hex_body) = if let Some(rest) = stripped
        .strip_prefix("-0x")
        .or_else(|| stripped.strip_prefix("-0X"))
    {
        (-1i128, Some(rest))
    } else if let Some(rest) = stripped
        .strip_prefix("0x")
        .or_else(|| stripped.strip_prefix("0X"))
    {
        (1i128, Some(rest))
    } else {
        (1i128, None)
    };
    if let Some(body) = hex_body {
        if let Ok(magnitude) = i128::from_str_radix(body, 16) {
            let signed = sign
                .checked_mul(magnitude)
                .ok_or_else(|| number_error(raw))?;
            if let Ok(v) = i64::try_from(signed) {
                return Ok(Number::from(v));
            }
            if signed >= 0 {
                if let Ok(v) = u64::try_from(signed) {
                    return Ok(Number::from(v));
                }
            }
        }
        return Err(number_error(raw));
    }

    if let Ok(v) = stripped.parse::<i64>() {
        return Ok(Number::from(v));
    }
    if let Ok(v) = stripped.parse::<u64>() {
        return Ok(Number::from(v));
    }
    if let Ok(v) = stripped.parse::<f64>() {
        if let Some(n) = Number::from_f64(v) {
            return Ok(n);
        }
    }
    Err(number_error(raw))
}

fn number_error(raw: &str) -> DeaconError {
    DeaconError::Config(ConfigError::Parsing {
        message: format!("Invalid number literal in configuration: {}", raw),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_keys_are_found_at_every_depth_with_their_path() {
        let text = r#"{"a": 1, "a": 2, "b": {"c": [{"d": 1, "d": 2, "d": 3}]},
            // a comment
            "e": {"f": 1, "g": 2,},}"#;
        let found = duplicate_keys(text);
        assert_eq!(
            found,
            vec![
                DuplicateKey {
                    path: vec![],
                    key: "a".into(),
                    count: 2
                },
                DuplicateKey {
                    path: vec!["b".into(), "c".into(), "[0]".into()],
                    key: "d".into(),
                    count: 3
                },
            ]
        );
        // The parsed value keeps the last occurrence.
        assert_eq!(parse(text).unwrap()["a"], serde_json::json!(2));
        assert!(duplicate_keys("{\"a\": ").is_empty());
    }

    #[test]
    fn parses_basic_json() {
        let value = parse(r#"{"a": 1, "b": "two", "c": true}"#).unwrap();
        assert_eq!(value["a"], 1);
        assert_eq!(value["b"], "two");
        assert_eq!(value["c"], true);
    }

    #[test]
    fn parses_comments_and_trailing_commas() {
        let value = parse(
            r#"{
                // line comment
                "name": "demo", /* block */
                "list": [1, 2, 3,],
            }"#,
        )
        .unwrap();
        assert_eq!(value["name"], "demo");
        assert_eq!(value["list"], serde_json::json!([1, 2, 3]));
    }

    #[test]
    fn preserves_object_key_order() {
        let value = parse(r#"{"z": 1, "a": 2, "m": 3}"#).unwrap();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(|s| s.as_str())
            .collect();
        assert_eq!(keys, vec!["z", "a", "m"]);
    }

    #[test]
    fn empty_input_yields_null() {
        let value = parse("").unwrap();
        assert_eq!(value, Value::Null);
    }

    #[test]
    fn reports_parse_errors() {
        let err = parse("{not valid").unwrap_err();
        let msg = format!("{}", err);
        assert!(msg.contains("JSONC parsing error"), "got: {}", msg);
    }

    #[test]
    fn numbers_match_serde_json_for_common_shapes() {
        let cases = [
            ("0", Value::from(0u64)),
            ("-1", Value::from(-1i64)),
            ("2.5", serde_json::json!(2.5)),
            ("1e10", serde_json::json!(1e10)),
        ];
        for (input, expected) in cases {
            let got = parse(&format!("{{\"n\": {}}}", input)).unwrap();
            assert_eq!(got["n"], expected, "input: {}", input);
        }
    }
}
