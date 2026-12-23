//! What an engine tells its wizard. NSIS reads either UTF-16 or the code page of Windows, and only
//! UTF-16 has every character of a file name or of an error from Windows in another language.
use std::io::{Write, stdout};

pub fn reply(message: &str) {
    let text = if message.is_ascii() || cfg!(not(windows)) {
        message.as_bytes().to_vec()
    } else {
        message.encode_utf16().flat_map(u16::to_le_bytes).collect()
    };
    let mut out = stdout();
    let _ = out.write_all(&text).and_then(|()| out.flush());
}
