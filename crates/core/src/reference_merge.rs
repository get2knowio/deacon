//! How the reference CLI treats a value that is not the type the schema declares.
//!
//! The reference never types its configuration, so a property authored with the wrong
//! JSON type reaches its merge and its `docker run` argument list as written. Two of
//! JavaScript's coercions decide what happens to it there, and deacon reproduces them
//! wherever it keeps such a value instead of rejecting it (the default mode, #916):
//!
//! - `[].concat(...entries)` in `mergeConfiguration` (`imageMetadata.ts`): a scalar
//!   becomes a one-element list and a list is spliced in, after the entries that are
//!   falsy (`null`, `false`, `0`, `""`) have been dropped (#931).
//! - String interpolation (`` `${value}` ``) when the value becomes an argument or an
//!   environment entry: `null` becomes `"null"`, `7` becomes `"7"` (#932).

use serde_json::Value;

/// JavaScript truthiness of a JSON value: `null`, `false`, `0` and `""` are falsy.
pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` as JavaScript computes it, which is what `` `${value}` `` produces.
pub fn to_js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number(n),
        Value::String(s) => s.clone(),
        // `Array.prototype.toString` joins with `,` and prints `null` as nothing.
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => to_js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// A JSON number printed as JavaScript prints it: an integral float has no `.0`.
fn js_number(n: &serde_json::Number) -> String {
    if n.is_f64() {
        if let Some(f) = n.as_f64() {
            if f.fract() == 0.0 && f.abs() < 1e21 {
                return format!("{}", f as i64);
            }
        }
    }
    n.to_string()
}

/// `[].concat(...entries.filter(e => !!e))`: drop the falsy entries, splice each list
/// in one level deep, and keep every other value as one element.
pub fn concat_truthy<'a>(entries: impl IntoIterator<Item = &'a Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for entry in entries {
        if !is_truthy(entry) {
            continue;
        }
        match entry {
            Value::Array(items) => out.extend(items.iter().cloned()),
            other => out.push(other.clone()),
        }
    }
    out
}

/// `[...new Set(values)]`. A `Set` compares primitives by value and objects by
/// identity, and every object here was parsed separately, so only primitives collapse.
pub fn dedupe_like_a_set(values: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(values.len());
    for value in values {
        let primitive = !matches!(value, Value::Array(_) | Value::Object(_));
        if primitive && out.contains(&value) {
            continue;
        }
        out.push(value);
    }
    out
}

/// The reference's merge of `capAdd` / `securityOpt` across entries (`bx`):
/// concatenate, then deduplicate. `None` when nothing is left, as the reference omits
/// the property then.
pub fn merge_concatenated<'a>(entries: impl IntoIterator<Item = &'a Value>) -> Option<Value> {
    let merged = dedupe_like_a_set(concat_truthy(entries));
    (!merged.is_empty()).then_some(Value::Array(merged))
}

/// The reference's merge of `forwardPorts` across entries (`fU`): concatenate, write a
/// number `N` as `"localhost:N"`, deduplicate, then turn every string containing
/// `localhost:<digits>` back into the number after its first ten characters.
pub fn merge_forward_ports<'a>(entries: impl IntoIterator<Item = &'a Value>) -> Option<Value> {
    let spelled: Vec<Value> = concat_truthy(entries)
        .into_iter()
        .map(|value| match value {
            Value::Number(n) => Value::String(format!("localhost:{}", js_number(&n))),
            other => other,
        })
        .collect();
    let merged: Vec<Value> = dedupe_like_a_set(spelled)
        .into_iter()
        .map(|value| match value {
            Value::String(s) if contains_localhost_port(&s) => {
                js_parse_int(s.get(10..).unwrap_or_default())
            }
            other => other,
        })
        .collect();
    (!merged.is_empty()).then_some(Value::Array(merged))
}

/// `/localhost:\d+/.test(s)` (unanchored).
fn contains_localhost_port(s: &str) -> bool {
    s.match_indices("localhost:").any(|(at, needle)| {
        s[at + needle.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })
}

/// `parseInt(s)` serialized as JSON: leading whitespace and a sign are accepted, then
/// the leading digits; with no digits the result is `NaN`, which JSON writes as `null`.
fn js_parse_int(s: &str) -> Value {
    let trimmed = s.trim_start();
    let (negative, rest) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    match digits.parse::<i64>() {
        Ok(n) => Value::from(if negative { -n } else { n }),
        Err(_) => Value::Null,
    }
}

/// The reference's merge of `mounts` across entries (`hU`): concatenate, then keep only
/// the LAST mount for each target, in the order the survivors appeared. A string mount's
/// target is parsed out of it (`target`, `dst` or `destination`); any other non-object
/// value has no target, so all such values share the one "undefined" slot.
pub fn merge_mounts<'a>(entries: impl IntoIterator<Item = &'a Value>) -> Option<Value> {
    let all = concat_truthy(entries);
    let mut seen: Vec<Option<Value>> = Vec::new();
    let mut kept: Vec<Value> = Vec::new();
    for mount in all.into_iter().rev() {
        let target = mount_target(&mount);
        if seen.contains(&target) {
            continue;
        }
        seen.push(target);
        kept.push(mount);
    }
    kept.reverse();
    (!kept.is_empty()).then_some(Value::Array(kept))
}

fn mount_target(mount: &Value) -> Option<Value> {
    match mount {
        Value::String(spec) => {
            let mut target = None;
            for pair in spec.split(',') {
                let mut parts = pair.split('=');
                let key = parts.next().unwrap_or_default();
                let value = parts.next();
                if matches!(key, "target" | "dst" | "destination") {
                    target = value.map(|v| Value::String(v.to_string()));
                }
            }
            target
        }
        Value::Object(obj) => obj.get("target").cloned(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn js_string_matches_interpolation() {
        assert_eq!(to_js_string(&json!(null)), "null");
        assert_eq!(to_js_string(&json!(7)), "7");
        assert_eq!(to_js_string(&json!(7.0)), "7");
        assert_eq!(to_js_string(&json!(1.5)), "1.5");
        assert_eq!(to_js_string(&json!(true)), "true");
        assert_eq!(to_js_string(&json!("x")), "x");
        assert_eq!(to_js_string(&json!(["a", null, 1])), "a,,1");
        assert_eq!(to_js_string(&json!({"a": 1})), "[object Object]");
    }

    /// Each expectation was measured on oracle 0.93.0's `mergedConfiguration` for a
    /// configuration whose only entry authored the value (#931).
    #[test]
    fn a_single_wrongly_typed_entry_merges_as_the_reference_merges_it() {
        let fp = |v: Value| merge_forward_ports([&v]);
        assert_eq!(fp(json!("3000")), Some(json!(["3000"])));
        assert_eq!(fp(json!(3000)), Some(json!([3000])));
        assert_eq!(fp(json!("localhost:3000")), Some(json!([3000])));
        assert_eq!(fp(json!(true)), Some(json!([true])));
        assert_eq!(fp(json!("")), None);

        let cc = |v: Value| merge_concatenated([&v]);
        assert_eq!(cc(json!("SYS_PTRACE")), Some(json!(["SYS_PTRACE"])));
        assert_eq!(cc(json!(7)), Some(json!([7])));
        assert_eq!(cc(json!(true)), Some(json!([true])));
        assert_eq!(cc(json!({"a": 1})), Some(json!([{"a": 1}])));
        assert_eq!(cc(json!(["X", ["Y"]])), Some(json!(["X", ["Y"]])));
        assert_eq!(cc(json!(["X", null])), Some(json!(["X", null])));
        assert_eq!(cc(json!("")), None);

        let mm = |v: Value| merge_mounts([&v]);
        assert_eq!(
            mm(json!("type=volume,source=v,target=/v")),
            Some(json!(["type=volume,source=v,target=/v"]))
        );
        assert_eq!(
            mm(json!({"type": "volume", "source": "v", "target": "/v"})),
            Some(json!([{"type": "volume", "source": "v", "target": "/v"}]))
        );
        assert_eq!(mm(json!(7)), Some(json!([7])));
        assert_eq!(mm(json!("")), None);
    }

    #[test]
    fn merges_across_entries_deduplicate_as_the_reference_does() {
        assert_eq!(
            merge_forward_ports([&json!([3000, "db:5432"]), &json!("localhost:3000")]),
            Some(json!([3000, "db:5432"]))
        );
        assert_eq!(
            merge_concatenated([&json!(["A", "B"]), &json!("A")]),
            Some(json!(["A", "B"]))
        );
        assert_eq!(
            merge_mounts([
                &json!([
                    "type=volume,source=a,target=/x",
                    "type=volume,source=b,dst=/y"
                ]),
                &json!({"type": "volume", "source": "c", "target": "/x"}),
            ]),
            Some(json!([
                "type=volume,source=b,dst=/y",
                {"type": "volume", "source": "c", "target": "/x"}
            ]))
        );
    }
}
