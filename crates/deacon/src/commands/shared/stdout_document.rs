//! Fallible writes of a command's result document to stdout.
//!
//! `println!` panics when stdout is a pipe whose reader has gone away (Rust
//! ignores `SIGPIPE`, so the write fails with `EPIPE` and `println!` turns that
//! into a panic). `deacon up --auto-forward | true` then died with exit code 101
//! and a panic message AFTER the container was up and the forwarder registered
//! (#825). Writing the document through this helper surfaces the failure as an
//! ordinary error with context instead — the same way `read-configuration`
//! (which writes through `deacon_core::io::Output`) already behaves.
//!
//! Every runtime stdout write in this crate goes through here or through a
//! renderer that takes `&mut impl Write` and is handed `io::stdout().lock()`
//! (#867). `println!` and `print!` are banned by clippy's `disallowed_macros`
//! (see `clippy.toml`) so a panicking write cannot come back unnoticed.

use std::io::{self, Write};

/// Write `document` plus a trailing newline to stdout and flush it.
///
/// A closed stdout (`EPIPE`) is returned as an error, never a panic.
pub(crate) fn write_stdout_document(document: &str) -> io::Result<()> {
    write_document_to(&mut io::stdout().lock(), document)
}

/// Write `text` to stdout exactly as given (no newline is added) and flush it.
///
/// For output that already carries its own terminator, where
/// [`write_stdout_document`] would add a second one.
pub(crate) fn write_stdout_text(text: &str) -> io::Result<()> {
    write_text_to(&mut io::stdout().lock(), text)
}

fn write_text_to<W: Write>(writer: &mut W, text: &str) -> io::Result<()> {
    writer.write_all(text.as_bytes())?;
    writer.flush()
}

fn write_document_to<W: Write>(writer: &mut W, document: &str) -> io::Result<()> {
    writer.write_all(document.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer whose reader has gone away, like a pipe into `true`.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn writes_the_document_and_a_trailing_newline() {
        let mut out = Vec::new();
        write_document_to(&mut out, r#"{"outcome":"success"}"#).unwrap();
        assert_eq!(out, b"{\"outcome\":\"success\"}\n");
    }

    #[test]
    fn text_is_written_verbatim_without_an_added_newline() {
        let mut out = Vec::new();
        write_text_to(&mut out, "{}\n").unwrap();
        assert_eq!(out, b"{}\n");
    }

    #[test]
    fn a_closed_reader_is_an_error_for_text_too() {
        let err = write_text_to(&mut ClosedPipe, "x").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn a_closed_reader_is_an_error_not_a_panic() {
        let err = write_document_to(&mut ClosedPipe, "{}").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }
}
