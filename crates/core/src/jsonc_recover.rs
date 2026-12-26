//! A faithful port of the recovering JSONC parser the reference CLI uses.
//!
//! The reference reads `devcontainer.json` with `jsonc-parser`'s `parse()`
//! (microsoft/node-jsonc-parser, bundled into `@devcontainers/cli`'s
//! `dist/spec-node/devContainersSpecCLI.js`) under its default options and
//! IGNORES the errors it collects. That parser never fails: on a syntax error it
//! records the error, skips ahead to a token it can resynchronize on (`}`, `]`
//! or `,`), and carries on, so whatever it could not parse simply goes missing
//! from the document. `"image":` with no value yields a document with no
//! `image`; an unclosed object keeps everything before the break.
//!
//! deacon parses with the `jsonc-parser` crate, which rejects such a document.
//! Since #916 the default is to recover the way the reference does — so this
//! module is only consulted once the ordinary parse has FAILED, and the
//! document it returns is the one the reference would have seen. `--strict`
//! keeps the rejection.
//!
//! Ported token for token from the bundled JavaScript (the scanner `createScanner`
//! and the `visit` / `parse` pair), including its quirks:
//!
//! - The scanner works on UTF-16 code units, as `charCodeAt` does. A `\u`
//!   escape decodes to one code unit, so an unpaired surrogate is replaced on the
//!   way back to UTF-8.
//! - Only space and tab are whitespace; any other character outside the JSON
//!   punctuation starts an "unknown" token that is reported and skipped.
//! - Numbers go through JavaScript's `Number()`: an integral value inside the
//!   safe-integer range becomes an integer, anything else a float, and a value
//!   that overflows to `Infinity` serializes as `null` (as `JSON.stringify` does).
//! - A `__proto__` key never becomes an own property of a JavaScript object, so
//!   it is absent from what the reference reports; it is dropped here too.
//!
//! One JavaScript behavior is NOT reproduced: an object's integer-like keys
//! enumerate first in JavaScript. That ordering applies to every document the
//! reference reads, valid or not, so it is a property of deacon's ordinary parse
//! as much as of this one, and is left out of a port whose job is recovery.

use serde_json::{Map, Number, Value};

/// One syntax error the recovering parse stepped over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredError {
    /// What went wrong, in the reference parser's vocabulary (`ValueExpected`, …).
    pub code: ParseErrorCode,
    /// Zero-based line of the token the error was reported at.
    pub line: usize,
    /// Zero-based column (UTF-16 code units) of that token.
    pub column: usize,
}

impl std::fmt::Display for RecoveredError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} on line {} column {}",
            self.code.describe(),
            self.line + 1,
            self.column + 1
        )
    }
}

/// The reference parser's `ParseErrorCode`, with its numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorCode {
    InvalidSymbol = 1,
    InvalidNumberFormat = 2,
    PropertyNameExpected = 3,
    ValueExpected = 4,
    ColonExpected = 5,
    CommaExpected = 6,
    CloseBraceExpected = 7,
    CloseBracketExpected = 8,
    EndOfFileExpected = 9,
    InvalidCommentToken = 10,
    UnexpectedEndOfComment = 11,
    UnexpectedEndOfString = 12,
    UnexpectedEndOfNumber = 13,
    InvalidUnicode = 14,
    InvalidEscapeCharacter = 15,
    InvalidCharacter = 16,
}

impl ParseErrorCode {
    fn describe(self) -> &'static str {
        match self {
            Self::InvalidSymbol => "invalid symbol",
            Self::InvalidNumberFormat => "invalid number format",
            Self::PropertyNameExpected => "property name expected",
            Self::ValueExpected => "value expected",
            Self::ColonExpected => "colon expected",
            Self::CommaExpected => "comma expected",
            Self::CloseBraceExpected => "closing brace expected",
            Self::CloseBracketExpected => "closing bracket expected",
            Self::EndOfFileExpected => "end of file expected",
            Self::InvalidCommentToken => "invalid comment token",
            Self::UnexpectedEndOfComment => "unexpected end of comment",
            Self::UnexpectedEndOfString => "unexpected end of string",
            Self::UnexpectedEndOfNumber => "unexpected end of number",
            Self::InvalidUnicode => "invalid unicode sequence",
            Self::InvalidEscapeCharacter => "invalid escape character",
            Self::InvalidCharacter => "invalid character",
        }
    }
}

/// What the recovering parse produced: the document the reference would have
/// seen, and every error it stepped over to get there.
#[derive(Debug, Clone, PartialEq)]
pub struct Recovered {
    /// `None` where the reference's `parse()` returns `undefined` (no value at all).
    pub value: Option<Value>,
    /// In the order they were reported.
    pub errors: Vec<RecoveredError>,
}

/// Parse `text` the way the reference CLI does, never failing.
pub fn parse_recovering(text: &str) -> Recovered {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut parser = Parser {
        scanner: Scanner::new(&units),
        builder: Builder::default(),
        errors: Vec::new(),
    };
    parser.run();
    Recovered {
        value: parser.builder.finish(),
        errors: parser.errors,
    }
}

// ---------------------------------------------------------------------------
// Scanner (`createScanner(text, ignoreTrivia = false)`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    OpenBrace,
    CloseBrace,
    OpenBracket,
    CloseBracket,
    Comma,
    Colon,
    Null,
    True,
    False,
    String,
    Number,
    LineComment,
    BlockComment,
    LineBreak,
    Trivia,
    Unknown,
    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanError {
    None,
    UnexpectedEndOfComment,
    UnexpectedEndOfString,
    UnexpectedEndOfNumber,
    InvalidUnicode,
    InvalidEscapeCharacter,
    InvalidCharacter,
}

const SPACE: u16 = 32;
const TAB: u16 = 9;
const LF: u16 = 10;
const CR: u16 = 13;

fn is_whitespace(c: Option<u16>) -> bool {
    matches!(c, Some(SPACE) | Some(TAB))
}

fn is_line_break(c: Option<u16>) -> bool {
    matches!(c, Some(LF) | Some(CR))
}

fn is_digit(c: Option<u16>) -> bool {
    matches!(c, Some(48..=57))
}

struct Scanner<'a> {
    text: &'a [u16],
    pos: usize,
    value: Vec<u16>,
    token_offset: usize,
    token: Token,
    line_number: usize,
    line_start_offset: usize,
    token_line_start_offset: usize,
    token_start_line: usize,
    scan_error: ScanError,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a [u16]) -> Self {
        Self {
            text,
            pos: 0,
            value: Vec::new(),
            token_offset: 0,
            token: Token::Unknown,
            line_number: 0,
            line_start_offset: 0,
            token_line_start_offset: 0,
            token_start_line: 0,
            scan_error: ScanError::None,
        }
    }

    fn at(&self, i: usize) -> Option<u16> {
        self.text.get(i).copied()
    }

    fn len(&self) -> usize {
        self.text.len()
    }

    fn scan_hex_digits(&mut self, count: usize) -> i64 {
        let mut digits = 0;
        let mut value: i64 = 0;
        while digits < count {
            let Some(ch) = self.at(self.pos) else { break };
            let d = match ch {
                48..=57 => ch - 48,
                65..=70 => ch - 65 + 10,
                97..=102 => ch - 97 + 10,
                _ => break,
            };
            value = value * 16 + i64::from(d);
            self.pos += 1;
            digits += 1;
        }
        if digits < count { -1 } else { value }
    }

    fn scan_number(&mut self) -> Vec<u16> {
        let start = self.pos;
        if self.at(self.pos) == Some(48) {
            self.pos += 1;
        } else {
            self.pos += 1;
            while self.pos < self.len() && is_digit(self.at(self.pos)) {
                self.pos += 1;
            }
        }
        if self.pos < self.len() && self.at(self.pos) == Some(46) {
            self.pos += 1;
            if self.pos < self.len() && is_digit(self.at(self.pos)) {
                self.pos += 1;
                while self.pos < self.len() && is_digit(self.at(self.pos)) {
                    self.pos += 1;
                }
            } else {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
                return self.text[start..self.pos].to_vec();
            }
        }
        let mut end = self.pos;
        if self.pos < self.len() && matches!(self.at(self.pos), Some(69) | Some(101)) {
            self.pos += 1;
            if self.pos < self.len() && matches!(self.at(self.pos), Some(43) | Some(45)) {
                self.pos += 1;
            }
            if self.pos < self.len() && is_digit(self.at(self.pos)) {
                self.pos += 1;
                while self.pos < self.len() && is_digit(self.at(self.pos)) {
                    self.pos += 1;
                }
                end = self.pos;
            } else {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
            }
        }
        self.text[start..end].to_vec()
    }

    fn scan_string(&mut self) -> Vec<u16> {
        let mut result = Vec::new();
        let mut start = self.pos;
        loop {
            if self.pos >= self.len() {
                result.extend_from_slice(&self.text[start..self.pos]);
                self.scan_error = ScanError::UnexpectedEndOfString;
                break;
            }
            let ch = self.text[self.pos];
            if ch == 34 {
                result.extend_from_slice(&self.text[start..self.pos]);
                self.pos += 1;
                break;
            }
            if ch == 92 {
                result.extend_from_slice(&self.text[start..self.pos]);
                self.pos += 1;
                if self.pos >= self.len() {
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    break;
                }
                let escaped = self.text[self.pos];
                self.pos += 1;
                match escaped {
                    34 => result.push(34),
                    92 => result.push(92),
                    47 => result.push(47),
                    98 => result.push(8),
                    102 => result.push(12),
                    110 => result.push(LF),
                    114 => result.push(CR),
                    116 => result.push(TAB),
                    117 => {
                        let code = self.scan_hex_digits(4);
                        if code >= 0 {
                            // Four hex digits always fit one UTF-16 code unit.
                            result.push(u16::try_from(code).unwrap_or(0xFFFD));
                        } else {
                            self.scan_error = ScanError::InvalidUnicode;
                        }
                    }
                    _ => self.scan_error = ScanError::InvalidEscapeCharacter,
                }
                start = self.pos;
                continue;
            }
            if ch <= 31 {
                if is_line_break(Some(ch)) {
                    result.extend_from_slice(&self.text[start..self.pos]);
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    break;
                } else {
                    self.scan_error = ScanError::InvalidCharacter;
                }
            }
            self.pos += 1;
        }
        result
    }

    fn is_unknown_content_character(c: Option<u16>) -> bool {
        if is_whitespace(c) || is_line_break(c) {
            return false;
        }
        !matches!(
            c,
            Some(125) | Some(93) | Some(123) | Some(91) | Some(34) | Some(58) | Some(44) | Some(47)
        )
    }

    fn scan(&mut self) -> Token {
        self.token = self.scan_next();
        self.token
    }

    fn scan_next(&mut self) -> Token {
        self.value.clear();
        self.scan_error = ScanError::None;
        self.token_offset = self.pos;
        self.token_start_line = self.line_number;
        self.token_line_start_offset = self.line_start_offset;

        if self.pos >= self.len() {
            self.token_offset = self.len();
            return Token::Eof;
        }

        let mut code = self.at(self.pos);
        if is_whitespace(code) {
            loop {
                self.pos += 1;
                if let Some(c) = code {
                    self.value.push(c);
                }
                code = self.at(self.pos);
                if !is_whitespace(code) {
                    break;
                }
            }
            return Token::Trivia;
        }

        if is_line_break(code) {
            self.pos += 1;
            if let Some(c) = code {
                self.value.push(c);
            }
            if code == Some(CR) && self.at(self.pos) == Some(LF) {
                self.pos += 1;
                self.value.push(LF);
            }
            self.line_number += 1;
            self.line_start_offset = self.pos;
            return Token::LineBreak;
        }

        match code {
            Some(123) => {
                self.pos += 1;
                Token::OpenBrace
            }
            Some(125) => {
                self.pos += 1;
                Token::CloseBrace
            }
            Some(91) => {
                self.pos += 1;
                Token::OpenBracket
            }
            Some(93) => {
                self.pos += 1;
                Token::CloseBracket
            }
            Some(58) => {
                self.pos += 1;
                Token::Colon
            }
            Some(44) => {
                self.pos += 1;
                Token::Comma
            }
            Some(34) => {
                self.pos += 1;
                self.value = self.scan_string();
                Token::String
            }
            Some(47) => {
                if self.at(self.pos + 1) == Some(47) {
                    self.pos += 2;
                    while self.pos < self.len() && !is_line_break(self.at(self.pos)) {
                        self.pos += 1;
                    }
                    return Token::LineComment;
                }
                if self.at(self.pos + 1) == Some(42) {
                    self.pos += 2;
                    let safe_length = self.len().saturating_sub(1);
                    let mut closed = false;
                    while self.pos < safe_length {
                        let ch = self.text[self.pos];
                        if ch == 42 && self.at(self.pos + 1) == Some(47) {
                            self.pos += 2;
                            closed = true;
                            break;
                        }
                        self.pos += 1;
                        if is_line_break(Some(ch)) {
                            if ch == CR && self.at(self.pos) == Some(LF) {
                                self.pos += 1;
                            }
                            self.line_number += 1;
                            self.line_start_offset = self.pos;
                        }
                    }
                    if !closed {
                        self.pos += 1;
                        self.scan_error = ScanError::UnexpectedEndOfComment;
                    }
                    return Token::BlockComment;
                }
                self.value.push(47);
                self.pos += 1;
                Token::Unknown
            }
            Some(45) => {
                self.value.push(45);
                self.pos += 1;
                if self.pos == self.len() || !is_digit(self.at(self.pos)) {
                    return Token::Unknown;
                }
                let digits = self.scan_number();
                self.value.extend(digits);
                Token::Number
            }
            Some(48..=57) => {
                let digits = self.scan_number();
                self.value.extend(digits);
                Token::Number
            }
            _ => {
                while self.pos < self.len() && Self::is_unknown_content_character(code) {
                    self.pos += 1;
                    code = self.at(self.pos);
                }
                if self.token_offset != self.pos {
                    self.value = self.text[self.token_offset..self.pos].to_vec();
                    return match String::from_utf16_lossy(&self.value).as_str() {
                        "true" => Token::True,
                        "false" => Token::False,
                        "null" => Token::Null,
                        _ => Token::Unknown,
                    };
                }
                if let Some(c) = code {
                    self.value.push(c);
                }
                self.pos += 1;
                Token::Unknown
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Builder (the callbacks `parse()` hands to `visit()`)
// ---------------------------------------------------------------------------

enum Frame {
    Object {
        map: Map<String, Value>,
        key: Option<String>,
    },
    Array(Vec<Value>),
}

/// Builds the document the way `parse()`'s visitor does. JavaScript assigns a
/// container into its parent when it OPENS; here it is attached when it closes,
/// which yields the same document because every container that opens is closed
/// (the parser unwinds at end of input) and a parent gains no key in between.
#[derive(Default)]
struct Builder {
    /// The root frame stands for `parse()`'s initial `currentParent = []`.
    root: Vec<Value>,
    stack: Vec<Frame>,
}

impl Builder {
    fn on_value(&mut self, value: Value) {
        match self.stack.last_mut() {
            None => self.root.push(value),
            Some(Frame::Array(items)) => items.push(value),
            Some(Frame::Object { map, key }) => {
                if let Some(key) = key.as_ref() {
                    // `obj["__proto__"] = v` never creates an own property.
                    if key != "__proto__" {
                        map.insert(key.clone(), value);
                    }
                }
            }
        }
    }

    fn on_object_begin(&mut self) {
        self.stack.push(Frame::Object {
            map: Map::new(),
            key: None,
        });
    }

    fn on_object_property(&mut self, name: String) {
        if let Some(Frame::Object { key, .. }) = self.stack.last_mut() {
            *key = Some(name);
        }
    }

    fn on_array_begin(&mut self) {
        self.stack.push(Frame::Array(Vec::new()));
    }

    fn on_container_end(&mut self) {
        let value = match self.stack.pop() {
            Some(Frame::Object { map, .. }) => Value::Object(map),
            Some(Frame::Array(items)) => Value::Array(items),
            None => return,
        };
        self.on_value(value);
    }

    fn finish(mut self) -> Option<Value> {
        while !self.stack.is_empty() {
            self.on_container_end();
        }
        self.root.into_iter().next()
    }
}

/// JavaScript's `Number(text)` for a scanned numeric token, as `JSON.stringify`
/// would later print it.
fn js_number(text: &str) -> Option<Value> {
    let parsed: f64 = text.parse().ok()?;
    if !parsed.is_finite() {
        return Some(Value::Null);
    }
    // `JSON.stringify` prints an integral double below 1e21 as plain digits, so
    // it reads back as an integer; keep it one where `i64` holds it exactly.
    const I64_EXACT: f64 = 9_223_372_036_854_774_784.0;
    if parsed.fract() == 0.0 && parsed.abs() < I64_EXACT {
        #[allow(clippy::cast_possible_truncation)]
        return Some(Value::Number(Number::from(parsed as i64)));
    }
    Number::from_f64(parsed).map(Value::Number)
}

// ---------------------------------------------------------------------------
// Parser (`visit(text, visitor, { allowTrailingComma: false })`)
// ---------------------------------------------------------------------------

struct Parser<'a> {
    scanner: Scanner<'a>,
    builder: Builder,
    errors: Vec<RecoveredError>,
}

impl Parser<'_> {
    fn token(&self) -> Token {
        self.scanner.token
    }

    fn scan_next(&mut self) -> Token {
        loop {
            let token = self.scanner.scan();
            match self.scanner.scan_error {
                ScanError::InvalidUnicode => {
                    self.handle_error(ParseErrorCode::InvalidUnicode, &[], &[])
                }
                ScanError::InvalidEscapeCharacter => {
                    self.handle_error(ParseErrorCode::InvalidEscapeCharacter, &[], &[])
                }
                ScanError::UnexpectedEndOfNumber => {
                    self.handle_error(ParseErrorCode::UnexpectedEndOfNumber, &[], &[])
                }
                // Comments are allowed, so an unterminated one is reported.
                ScanError::UnexpectedEndOfComment => {
                    self.handle_error(ParseErrorCode::UnexpectedEndOfComment, &[], &[])
                }
                ScanError::UnexpectedEndOfString => {
                    self.handle_error(ParseErrorCode::UnexpectedEndOfString, &[], &[])
                }
                ScanError::InvalidCharacter => {
                    self.handle_error(ParseErrorCode::InvalidCharacter, &[], &[])
                }
                ScanError::None => {}
            }
            match token {
                Token::LineComment | Token::BlockComment => {}
                Token::Unknown => self.handle_error(ParseErrorCode::InvalidSymbol, &[], &[]),
                Token::Trivia | Token::LineBreak => {}
                other => return other,
            }
        }
    }

    fn handle_error(
        &mut self,
        code: ParseErrorCode,
        skip_until_after: &[Token],
        skip_until: &[Token],
    ) {
        self.errors.push(RecoveredError {
            code,
            line: self.scanner.token_start_line,
            column: self
                .scanner
                .token_offset
                .saturating_sub(self.scanner.token_line_start_offset),
        });
        if skip_until_after.len() + skip_until.len() > 0 {
            let mut token = self.token();
            while token != Token::Eof {
                if skip_until_after.contains(&token) {
                    self.scan_next();
                    break;
                } else if skip_until.contains(&token) {
                    break;
                }
                token = self.scan_next();
            }
        }
    }

    fn token_value(&self) -> String {
        String::from_utf16_lossy(&self.scanner.value)
    }

    fn parse_string(&mut self, is_value: bool) -> bool {
        let value = self.token_value();
        if is_value {
            self.builder.on_value(Value::String(value));
        } else {
            self.builder.on_object_property(value);
        }
        self.scan_next();
        true
    }

    fn parse_literal(&mut self) -> bool {
        match self.token() {
            Token::Number => {
                let text = self.token_value();
                let value = match js_number(&text) {
                    Some(v) => v,
                    None => {
                        self.handle_error(ParseErrorCode::InvalidNumberFormat, &[], &[]);
                        Value::Number(Number::from(0))
                    }
                };
                self.builder.on_value(value);
            }
            Token::Null => self.builder.on_value(Value::Null),
            Token::True => self.builder.on_value(Value::Bool(true)),
            Token::False => self.builder.on_value(Value::Bool(false)),
            _ => return false,
        }
        self.scan_next();
        true
    }

    fn parse_property(&mut self) -> bool {
        if self.token() != Token::String {
            self.handle_error(
                ParseErrorCode::PropertyNameExpected,
                &[],
                &[Token::CloseBrace, Token::Comma],
            );
            return false;
        }
        self.parse_string(false);
        if self.token() == Token::Colon {
            self.scan_next();
            if !self.parse_value() {
                self.handle_error(
                    ParseErrorCode::ValueExpected,
                    &[],
                    &[Token::CloseBrace, Token::Comma],
                );
            }
        } else {
            self.handle_error(
                ParseErrorCode::ColonExpected,
                &[],
                &[Token::CloseBrace, Token::Comma],
            );
        }
        true
    }

    fn parse_object(&mut self) -> bool {
        self.builder.on_object_begin();
        self.scan_next();
        let mut needs_comma = false;
        while self.token() != Token::CloseBrace && self.token() != Token::Eof {
            if self.token() == Token::Comma {
                if !needs_comma {
                    self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
                }
                self.scan_next();
                // allowTrailingComma is false under the reference's options, so
                // a trailing comma is reported (and then recovered from) below.
            } else if needs_comma {
                self.handle_error(ParseErrorCode::CommaExpected, &[], &[]);
            }
            if !self.parse_property() {
                self.handle_error(
                    ParseErrorCode::ValueExpected,
                    &[],
                    &[Token::CloseBrace, Token::Comma],
                );
            }
            needs_comma = true;
        }
        self.builder.on_container_end();
        if self.token() != Token::CloseBrace {
            self.handle_error(
                ParseErrorCode::CloseBraceExpected,
                &[Token::CloseBrace],
                &[],
            );
        } else {
            self.scan_next();
        }
        true
    }

    fn parse_array(&mut self) -> bool {
        self.builder.on_array_begin();
        self.scan_next();
        let mut needs_comma = false;
        while self.token() != Token::CloseBracket && self.token() != Token::Eof {
            if self.token() == Token::Comma {
                if !needs_comma {
                    self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
                }
                self.scan_next();
            } else if needs_comma {
                self.handle_error(ParseErrorCode::CommaExpected, &[], &[]);
            }
            if !self.parse_value() {
                self.handle_error(
                    ParseErrorCode::ValueExpected,
                    &[],
                    &[Token::CloseBracket, Token::Comma],
                );
            }
            needs_comma = true;
        }
        self.builder.on_container_end();
        if self.token() != Token::CloseBracket {
            self.handle_error(
                ParseErrorCode::CloseBracketExpected,
                &[Token::CloseBracket],
                &[],
            );
        } else {
            self.scan_next();
        }
        true
    }

    fn parse_value(&mut self) -> bool {
        match self.token() {
            Token::OpenBracket => self.parse_array(),
            Token::OpenBrace => self.parse_object(),
            Token::String => self.parse_string(true),
            _ => self.parse_literal(),
        }
    }

    fn run(&mut self) {
        self.scan_next();
        if self.token() == Token::Eof {
            self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
            return;
        }
        if !self.parse_value() {
            self.handle_error(ParseErrorCode::ValueExpected, &[], &[]);
            return;
        }
        if self.token() != Token::Eof {
            self.handle_error(ParseErrorCode::EndOfFileExpected, &[], &[]);
        }
    }
}
