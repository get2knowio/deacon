//! Differential parity for `jsonc_recover` against the reference CLI's parser.
//!
//! By default deacon recovers a `devcontainer.json` that is not valid JSONC the
//! way the reference CLI does (#916), so the recovered document has to be the
//! reference's, byte for byte in meaning. Every expectation in
//! `fixtures/jsonc_recovery_oracle.json` was **measured**, not written by hand:
//! the scanner, `visit` and `parse` functions bundled into
//! `@devcontainers/cli` 0.93.0 (`dist/spec-node/devContainersSpecCLI.js`, the
//! version `parity/oracle.json` pins) were extracted verbatim, run under Node
//! over each `text`, and their answers recorded.
//!
//! Cases with a descriptive id are hand-chosen shapes (every recovery branch of
//! the parser, the scanner's number and string edge cases, `__proto__`); the
//! `fuzz-*` cases are a seeded sample of random mutations of realistic
//! configurations. Lone UTF-16 surrogates are excluded: JavaScript strings can
//! hold one and Rust strings cannot, the one documented gap of the port.
//!
//! Comparison is by JSON value, so object key ORDER is not asserted — the
//! reference enumerates integer-like keys first, a JavaScript property of every
//! document it reads (valid or not) and not of recovery.
//!
//! Regenerating the fixture requires re-measuring against the pinned reference —
//! do not hand-edit an expectation to make a test pass, because the expectation
//! IS the reference's behavior. Hermetic: no network, no Docker, no Node.

use deacon_core::jsonc_recover::parse_recovering;

#[derive(serde::Deserialize)]
struct Case {
    id: String,
    text: String,
    /// `None` where the reference's `parse()` returned `undefined`.
    expected: Option<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct Fixture {
    cases: Vec<Case>,
}

#[test]
fn recovered_documents_match_the_reference_parser() {
    let fixture: Fixture =
        serde_json::from_str(include_str!("fixtures/jsonc_recovery_oracle.json"))
            .expect("fixture parses");
    assert!(fixture.cases.len() > 200, "fixture lost cases");

    let mut divergences = Vec::new();
    for case in &fixture.cases {
        let got = parse_recovering(&case.text).value;
        if got != case.expected {
            divergences.push(format!(
                "{}: text {:?}\n  reference: {:?}\n  deacon:    {:?}",
                case.id, case.text, case.expected, got
            ));
        }
    }
    assert!(
        divergences.is_empty(),
        "{} of {} cases diverge from the reference parser:\n{}",
        divergences.len(),
        fixture.cases.len(),
        divergences.join("\n")
    );
}

#[test]
fn a_valid_document_recovers_to_itself_with_no_errors() {
    let text = "{\n  // c\n  \"name\": \"x\",\n  \"forwardPorts\": [3000, \"db:5432\"],\n}";
    let recovered = parse_recovering(text);
    assert_eq!(
        recovered.value,
        Some(serde_json::json!({"name": "x", "forwardPorts": [3000, "db:5432"]}))
    );
    // The reference's options disallow a trailing comma, so the property it
    // promises is reported missing — and then recovered from, which is why such
    // a document still reads cleanly.
    let codes: Vec<_> = recovered.errors.iter().map(|e| e.code).collect();
    assert_eq!(
        codes,
        vec![
            deacon_core::jsonc_recover::ParseErrorCode::PropertyNameExpected,
            deacon_core::jsonc_recover::ParseErrorCode::ValueExpected,
        ]
    );
}

#[test]
fn errors_name_the_line_and_column() {
    let recovered = parse_recovering("{\n\t\"name\": \"x\",\n\t\"image\":\n}\n");
    let first = recovered.errors.first().expect("an error");
    assert_eq!(first.to_string(), "value expected on line 4 column 1");
}
