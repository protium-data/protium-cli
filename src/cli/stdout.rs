//! Standard output, where commands print their results.

use std::io::{self, BufWriter, ErrorKind, Write};

/// Standard output cannot be written.
#[derive(Debug, thiserror::Error)]
#[error("writing to standard output")]
struct StdoutError(#[source] io::Error);

/// Print what `write` writes. An error says that it is one of standard output, see
/// [`is_closed`].
pub fn print(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> anyhow::Result<()> {
    let mut out = BufWriter::new(io::stdout().lock());
    let written = write(&mut out).and_then(|()| out.flush());
    Ok(written.map_err(StdoutError)?)
}

/// Whether a command failed because the program that reads its output has ended, as `head`
/// does when it has its lines. A closed pipe as the output file is something else.
pub fn is_closed(error: &anyhow::Error) -> bool {
    let error = error.downcast_ref::<StdoutError>();
    error.is_some_and(|StdoutError(e)| e.kind() == ErrorKind::BrokenPipe)
}
