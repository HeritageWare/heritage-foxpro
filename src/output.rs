//! Byte escaping for tab-separated output and traces.

use std::io::{self, Write};

pub(crate) fn write_escaped(bytes: &[u8], output: &mut impl Write) -> io::Result<()> {
    for &byte in bytes {
        match byte {
            b'\\' => output.write_all(b"\\\\")?,
            b' '..=b'~' => output.write_all(&[byte])?,
            _ => write!(output, "\\x{byte:02x}")?,
        }
    }
    Ok(())
}
