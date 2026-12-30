//! One event, one line of the log (B366).
//!
//! An error can carry text a plugin chose (a function name in a trap's
//! backtrace, a value PostgreSQL quotes back). With a line break in it the
//! rest would read as an event of its own, from whatever it says it is from.

use std::io::{self, Write};

use tracing_subscriber::fmt::MakeWriter;

/// The writer inside, given each event with its inner line breaks written out.
pub(super) struct OneLine<W>(pub(super) W);

impl<'w, W: MakeWriter<'w>> MakeWriter<'w> for OneLine<W> {
    type Writer = Line<W::Writer>;

    fn make_writer(&'w self) -> Self::Writer {
        Line(self.0.make_writer())
    }

    fn make_writer_for(&'w self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        Line(self.0.make_writer_for(meta))
    }
}

/// The writer of one event. The `fmt` layer writes an event with one call, the
/// line break that ends it included.
pub(super) struct Line<W>(W);

impl<W: Write> Write for Line<W> {
    fn write(&mut self, event: &[u8]) -> io::Result<usize> {
        let (text, end) = match event {
            [text @ .., b'\n'] => (text, true),
            text => (text, false),
        };
        if !text.iter().any(|b| matches!(b, b'\n' | b'\r')) {
            self.0.write_all(event)?;
            return Ok(event.len());
        }
        let mut line = Vec::with_capacity(event.len() + 16);
        for byte in text {
            match byte {
                b'\n' => line.extend_from_slice(b"\\n"),
                b'\r' => line.extend_from_slice(b"\\r"),
                byte => line.push(*byte),
            }
        }
        if end {
            line.push(b'\n');
        }
        self.0.write_all(&line)?;
        Ok(event.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn an_event_is_one_line() {
        let mut out = Vec::new();
        let mut line = Line(&mut out);
        line.write_all(b"ERROR it said\nINFO all is well\r\n")
            .unwrap();
        line.write_all(b"INFO plain\n").unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "ERROR it said\\nINFO all is well\\r\nINFO plain\n"
        );
    }
}
