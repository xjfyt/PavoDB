use super::{Result, syntax};

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Kind {
    Word,
    Quoted,
    String,
    Number,
    Symbol,
    End,
}

pub(super) struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

fn decimal(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_digit).count()
}

// Keep the two dots in a path interval separate from the decimal point.
fn number(s: &str, start: usize) -> Result<usize> {
    if s.starts_with("0x") || s.starts_with("0o") {
        let hex = s.starts_with("0x");
        let n = 2 + s.as_bytes()[2..]
            .iter()
            .take_while(|&&b| {
                if hex {
                    b.is_ascii_hexdigit()
                } else {
                    matches!(b, b'0'..=b'7')
                }
            })
            .count();
        if n == 2 || s.as_bytes().get(n).is_some_and(u8::is_ascii_alphanumeric) {
            return Err(syntax(start + n, "invalid integer literal"));
        }
        return Ok(n);
    }
    let mut n = decimal(s);
    if s[n..].starts_with('.') && s.as_bytes().get(n + 1).is_some_and(u8::is_ascii_digit) {
        n += 1;
        n += decimal(&s[n..]);
    }
    if matches!(s.as_bytes().get(n), Some(b'e' | b'E')) {
        n += 1;
        if matches!(s.as_bytes().get(n), Some(b'+' | b'-')) {
            n += 1;
        }
        let digits = decimal(&s[n..]);
        if digits == 0 {
            return Err(syntax(start + n, "expected exponent"));
        }
        n += digits;
    }
    Ok(n)
}

fn quoted(s: &str, delimiter: char, start: usize) -> Result<usize> {
    let mut chars = s.char_indices().skip(1).peekable();
    while let Some((i, c)) = chars.next() {
        if c == delimiter {
            if chars.next_if(|&(_, next)| next == c).is_none() {
                return Ok(i + 1);
            }
        } else if c == '\\' && delimiter != '`' {
            chars.next();
        }
    }
    Err(syntax(start, "unterminated quote"))
}

pub(super) fn unquote(raw: &str, start: usize) -> Result<String> {
    let quote = raw.as_bytes()[0] as char;
    let mut chars = raw[1..raw.len() - 1].char_indices();
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            chars.next(); // doubled delimiter
            out.push(c);
        } else if c == '\\' && quote != '`' {
            let bad = || syntax(start + i + 1, "invalid escape sequence");
            out.push(match chars.next().ok_or_else(bad)?.1 {
                '\\' => '\\',
                '\'' => '\'',
                '"' => '"',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'b' => '\x08',
                'f' => '\x0c',
                kind @ ('u' | 'U') => {
                    let mut value = 0;
                    for _ in 0..if kind == 'u' { 4 } else { 8 } {
                        value = value * 16
                            + chars
                                .next()
                                .and_then(|(_, c)| c.to_digit(16))
                                .ok_or_else(bad)?;
                    }
                    char::from_u32(value).ok_or_else(bad)?
                }
                _ => return Err(bad()),
            });
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

pub(super) fn lex(source: &str) -> Result<Vec<Token>> {
    // A short projection such as RETURN $x AS value needs six slots
    // including End. Avoid growing the buffer for these common statements.
    let mut tokens = Vec::with_capacity(8);
    let mut start = 0;
    while start < source.len() {
        let s = &source[start..];
        let first = s.chars().next().unwrap();
        if first.is_whitespace() {
            start += first.len_utf8();
            continue;
        }
        if s.starts_with("//") {
            start += s.find(['\r', '\n']).unwrap_or(s.len());
            continue;
        }
        if let Some(rest) = s.strip_prefix("/*") {
            start += 4 + rest
                .find("*/")
                .ok_or_else(|| syntax(start, "unterminated comment"))?;
            continue;
        }
        let (kind, len) = match first {
            '`' => (Kind::Quoted, quoted(s, first, start)?),
            '\'' | '"' => (Kind::String, quoted(s, first, start)?),
            c if c == '_' || c.is_alphabetic() => {
                let size = s
                    .find(|c: char| !(c == '_' || c.is_alphanumeric()))
                    .unwrap_or(s.len());
                (Kind::Word, size)
            }
            c if c.is_ascii_digit()
                || (c == '.' && s.as_bytes().get(1).is_some_and(u8::is_ascii_digit)) =>
            {
                (Kind::Number, number(s, start)?)
            }
            _ if ["..", "+=", "<>", "!=", "<=", ">="]
                .iter()
                .any(|v| s.starts_with(*v)) =>
            {
                (Kind::Symbol, 2)
            }
            c if "()[]{}.,;:$*+-/%=<>|^".contains(c) => (Kind::Symbol, 1),
            _ => return Err(syntax(start, "unexpected character")),
        };
        if tokens.len() >= 65_536 {
            return Err(syntax(start, "token limit exceeded"));
        }
        tokens.push(Token {
            kind,
            start,
            end: start + len,
        });
        start += len;
    }
    tokens.push(Token {
        kind: Kind::End,
        start,
        end: start,
    });
    Ok(tokens)
}
