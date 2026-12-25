//! Zero-dependency JSON top-level `"identifier"` extractor shared by `build.rs` and unit tests
//! to keep `KIVIO_APP_IDENTIFIER` and `KIVIO_IS_DEV_CHANNEL` strictly aligned with `src-tauri/build.rs`.

pub(crate) fn resolve_app_identifier(
    base_json: Option<&str>,
    overlay_json: Option<&str>,
) -> &'static str {
    let identifier = overlay_json
        .and_then(|raw| extract_top_level_string_field(raw, "identifier"))
        .or_else(|| base_json.and_then(|raw| extract_top_level_string_field(raw, "identifier")))
        .unwrap_or_else(|| "com.zmair.kivio".to_owned());
    match identifier.as_str() {
        "com.zmair.kivio" => "com.zmair.kivio",
        "com.zmair.kivio.dev" => "com.zmair.kivio.dev",
        "com.zmair.kivio.test" => "com.zmair.kivio.test",
        other => panic!("unsupported Kivio identity: {other}"),
    }
}

pub(crate) fn is_dev_identifier(identifier: &str) -> bool {
    matches!(identifier, "com.zmair.kivio.dev" | "com.zmair.kivio.test")
}

#[cfg(test)]
pub(crate) fn resolve_is_dev_channel(base_json: Option<&str>, overlay_json: Option<&str>) -> bool {
    is_dev_identifier(resolve_app_identifier(base_json, overlay_json))
}

pub(crate) fn extract_top_level_string_field(json: &str, target_key: &str) -> Option<String> {
    let mut parser = JsonCursor::new(json);
    parser.skip_ws();
    if parser.peek()? != b'{' {
        return None;
    }
    parser.pos += 1;
    loop {
        parser.skip_ws();
        match parser.peek()? {
            b'}' => return None,
            b',' => {
                parser.pos += 1;
                continue;
            }
            b'"' => {
                let key = parser.parse_string()?;
                parser.skip_ws();
                if parser.peek()? != b':' {
                    return None;
                }
                parser.pos += 1;
                parser.skip_ws();
                if key == target_key && parser.peek() == Some(b'"') {
                    return parser.parse_string();
                }
                parser.skip_value()?;
            }
            _ => return None,
        }
    }
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.peek()? != b'"' {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self.bytes.get(self.pos..self.pos + 4)?;
                            self.pos += 4;
                            let code =
                                u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                        _ => return None,
                    }
                }
                _ => {
                    let start = self.pos - 1;
                    let rest = std::str::from_utf8(&self.bytes[start..]).ok()?;
                    let ch = rest.chars().next()?;
                    self.pos = start + ch.len_utf8();
                    out.push(ch);
                }
            }
        }
        None
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Some(())
            }
            b'{' => self.skip_composite(b'{', b'}'),
            b'[' => self.skip_composite(b'[', b']'),
            _ => {
                while let Some(b) = self.peek() {
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
                Some(())
            }
        }
    }

    fn skip_composite(&mut self, open: u8, close: u8) -> Option<()> {
        if self.peek()? != open {
            return None;
        }
        self.pos += 1;
        let mut depth = 1usize;
        while depth > 0 {
            let b = self.peek()?;
            match b {
                b'"' => {
                    self.parse_string()?;
                }
                c if c == open => {
                    depth += 1;
                    self.pos += 1;
                }
                c if c == close => {
                    depth -= 1;
                    self.pos += 1;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_channel_from_top_level_identifier_with_overlay_precedence() {
        let prod = include_str!("../../../src-tauri/tauri.conf.json");
        let dev = include_str!("../../../src-tauri/tauri.dev.conf.json");
        let test = include_str!("../../../src-tauri/tauri.test.conf.json");

        assert!(!resolve_is_dev_channel(Some(prod), None));
        assert!(resolve_is_dev_channel(Some(prod), Some(dev)));
        assert!(resolve_is_dev_channel(Some(prod), Some(test)));

        // Non-identifier fields mentioning dev identifier must never trigger dev channel
        assert!(!resolve_is_dev_channel(
            Some(prod),
            Some(r#"{"productName":"com.zmair.kivio.dev"}"#)
        ));
        // Nested object with an `identifier` field must not shadow top-level identifier
        assert!(!resolve_is_dev_channel(
            Some(prod),
            Some(r#"{"nested":{"identifier":"com.zmair.kivio.dev"}}"#)
        ));
        // Base config fallback works when TAURI_CONFIG is absent
        assert!(resolve_is_dev_channel(Some(dev), None));
        // Overlay production identifier overrides dev base
        assert!(!resolve_is_dev_channel(
            Some(dev),
            Some(r#"{"identifier":"com.zmair.kivio"}"#)
        ));
        // Escaped quotes/braces before identifier parse cleanly
        assert!(resolve_is_dev_channel(
            Some(prod),
            Some(r#"{"productName":"Kivio \"}\" Dev","identifier":"com.zmair.kivio.dev"}"#)
        ));

        // Direct identifier extraction and absent tauri.conf.json fallback
        assert_eq!(resolve_app_identifier(Some(prod), None), "com.zmair.kivio");
        assert_eq!(
            resolve_app_identifier(Some(prod), Some(dev)),
            "com.zmair.kivio.dev"
        );
        assert_eq!(
            resolve_app_identifier(Some(prod), Some(test)),
            "com.zmair.kivio.test"
        );
        assert_eq!(resolve_app_identifier(None, None), "com.zmair.kivio");
        assert_eq!(
            resolve_app_identifier(None, Some(dev)),
            "com.zmair.kivio.dev"
        );
    }

    #[test]
    #[should_panic(expected = "unsupported Kivio identity")]
    fn rejects_unknown_identifier() {
        let _ = resolve_app_identifier(None, Some(r#"{"identifier":"com.example.other"}"#));
    }
}
