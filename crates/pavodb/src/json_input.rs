//! Additional check at text boundaries. The JSON parser still owns syntax.

/// serde_json::Value stores integral tokens in i64 or u64. Outside that
/// union it can silently produce a rounded DOUBLE, so inspect the spelling
/// before dispatch. The binder enforces the narrower Cypher INT64 domain.
/// Explicit fractions and exponents are DOUBLE, regardless of magnitude.
pub fn check_json_integers(input: &[u8]) -> Result<(), &'static str> {
    const MIN: &[u8] = b"-9223372036854775808";
    const MAX: &[u8] = b"18446744073709551615";
    let mut i = 0;
    // Both first unrepresentable integer tokens have 20 bytes.
    while i + 20 <= input.len() {
        match input[i] {
            b'"' => {
                i += 1;
                while let Some(&b) = input.get(i) {
                    i += 1;
                    match b {
                        b'"' => break,
                        b'\\' => i += 1,
                        _ => {}
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                let mut integral = true;
                while let Some(&b) = input.get(i) {
                    match b {
                        b'0'..=b'9' | b'-' | b'+' => {}
                        b'.' | b'e' | b'E' => integral = false,
                        _ => break,
                    }
                    i += 1;
                }
                if integral && i - start >= 20 {
                    let token = &input[start..i];
                    let bound = if token[0] == b'-' { MIN } else { MAX };
                    if token.len() > bound.len() || token > bound {
                        return Err("JSON integer outside exact i64/u64 range");
                    }
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_strings_escapes_and_complete_double_tokens() {
        for text in [
            r#"[-9223372036854775808,9223372036854775808,18446744073709551615]"#,
            r#"{"18446744073709551616":["\"-9223372036854775809","\\","尾"]}"#,
            r#"[-9223372036854775809.0,18446744073709551616e-1,1.00000000000000000001E+2]"#,
        ] {
            assert!(text.parse::<crate::Value>().is_ok());
            assert!(check_json_integers(text.as_bytes()).is_ok(), "{text}");
        }
    }

    #[test]
    fn integer_check_ignores_quoted_numbers_with_any_escape_parity() {
        for n in 0..=8 {
            let prefix = "\\".repeat(n);
            for suffix in ["", "\"", "\n", "\0", "尾"] {
                let key = format!("{prefix}{suffix}18446744073709551616");
                let value = format!("-9223372036854775809{prefix}{suffix}");
                let object = crate::json!({ (key): value }).to_string();
                assert!(check_json_integers(object.as_bytes()).is_ok());
                let frame = format!("[{object},-9223372036854775809]");
                assert!(check_json_integers(frame.as_bytes()).is_err());
            }
        }
    }

    #[test]
    fn reject_at_both_boundaries_including_after_escaped_strings() {
        for token in [
            "-9223372036854775809",
            "18446744073709551616",
            "1000000000000000000000",
        ] {
            let nested = format!(r#"{{"a":["\\","\"x",{{"v":{token}}}]}}"#);
            for input in [token, &nested] {
                assert!(input.parse::<crate::Value>().is_ok());
                assert!(check_json_integers(input.as_bytes()).is_err());
            }
        }
    }
}
