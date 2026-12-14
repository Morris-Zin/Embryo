use std::fmt::Write;

use serde_json::Value;

pub(crate) fn compact_ascii(value: &Value) -> String {
    let json = value.to_string();
    if json.bytes().all(|b| b < 0x7f) {
        return json;
    }
    let mut ascii = String::with_capacity(json.len());
    for ch in json.chars() {
        if ch < '\u{7f}' {
            ascii.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                write!(ascii, "\\u{unit:04x}").expect("writing to String");
            }
        }
    }
    ascii
}
