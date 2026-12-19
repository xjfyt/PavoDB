//! One top-level PackStream v1 structure. Collections are bounded by a total
//! item count as well as the frame limit, even for tiny values.
use pavodb::{Params, Value};

pub(super) const MAX_REQUEST: usize = 2 * 1024 * 1024;
pub(super) const MAX_RESPONSE: usize = 8 * 1024 * 1024;
const MAX_VALUES: usize = 65_536;
const MAX_DEPTH: usize = 32;
const VERSION: [u8; 4] = [0, 0, 4, 5];

/// None means invalid magic. A valid but unmatched proposal gets four zeroes.
pub(super) fn negotiate(hello: &[u8; 20]) -> Option<[u8; 4]> {
    if hello[..4] != [0x60, 0x60, 0xb0, 0x17] {
        return None;
    }
    for &[reserved, range, minor, major] in hello[4..].as_chunks::<4>().0 {
        if reserved == 0 && major == 5 && minor >= 4 && range <= minor && minor - range <= 4 {
            return Some(VERSION);
        }
    }
    Some([0; 4])
}

#[derive(Debug, PartialEq)]
pub(super) enum Fault {
    Invalid,
    Unsupported,
    Limit,
}
use Fault::*;
type Result<T> = std::result::Result<T, Fault>;

pub(super) fn parse(bytes: &[u8]) -> Result<(u8, Vec<Value>)> {
    if bytes.len() > MAX_REQUEST {
        return Err(Limit);
    }
    let mut input = Input {
        bytes,
        left: MAX_VALUES,
    };
    let tag = input.byte()?;
    if tag >> 4 != 0xb {
        return Err(Invalid);
    }
    let signature = input.byte()?;
    let fields = input.list((tag & 15) as usize, 0)?;
    if !input.bytes.is_empty() {
        return Err(Invalid);
    }
    Ok((signature, fields))
}

struct Input<'a> {
    bytes: &'a [u8],
    left: usize,
}

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (value, rest) = self.bytes.split_at_checked(n).ok_or(Invalid)?;
        self.bytes = rest;
        Ok(value)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Invalid)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn len(&mut self, tag: u8) -> Result<usize> {
        Ok(match tag {
            0x80..=0xaf => (tag & 0x0f) as usize,
            0xd0 | 0xd4 | 0xd8 => self.byte()? as usize,
            0xd1 | 0xd5 | 0xd9 => u16::from_be_bytes(self.array()?) as usize,
            0xd2 | 0xd6 | 0xda => u32::from_be_bytes(self.array()?) as usize,
            _ => return Err(Invalid),
        })
    }

    fn list(&mut self, len: usize, depth: usize) -> Result<Vec<Value>> {
        if len > self.left || len > self.bytes.len() {
            return Err(Limit);
        }
        let mut items = Vec::new();
        for _ in 0..len {
            items.push(self.value(depth)?);
        }
        Ok(items)
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        if depth >= MAX_DEPTH || self.left == 0 {
            return Err(Limit);
        }
        self.left -= 1;
        let tag = self.byte()?;
        Ok(match tag {
            0xc0 => Value::Null,
            0xc1 => {
                let v = f64::from_be_bytes(self.array()?);
                if !v.is_finite() {
                    return Err(Unsupported);
                }
                Value::from(v)
            }
            0xc2 | 0xc3 => Value::from(tag == 0xc3),
            0x00..=0x7f | 0xf0..=0xff => Value::from(tag as i8),
            0xc8 => Value::from(self.byte()? as i8),
            0xc9 => Value::from(i16::from_be_bytes(self.array()?)),
            0xca => Value::from(i32::from_be_bytes(self.array()?)),
            0xcb => Value::from(i64::from_be_bytes(self.array()?)),
            0x80..=0x8f | 0xd0..=0xd2 => {
                let n = self.len(tag)?;
                Value::from(std::str::from_utf8(self.take(n)?).map_err(|_| Invalid)?)
            }
            0x90..=0x9f | 0xd4..=0xd6 => {
                let n = self.len(tag)?;
                Value::Array(self.list(n, depth + 1)?)
            }
            0xa0..=0xaf | 0xd8..=0xda => {
                let n = self.len(tag)?;
                if n > self.left / 2 || n > self.bytes.len() / 2 {
                    return Err(Limit);
                }
                let mut map = Params::new();
                for _ in 0..n {
                    let Value::String(key) = self.value(depth + 1)? else {
                        return Err(Invalid);
                    };
                    if map.insert(key, self.value(depth + 1)?).is_some() {
                        return Err(Invalid);
                    }
                }
                Value::Object(map)
            }
            // Byte arrays and nested structures have no lossless representation
            // in the PavoDB parameter model. Never turn them into text or lists.
            0xcc..=0xce | 0xb0..=0xbf => return Err(Unsupported),
            _ => return Err(Invalid),
        })
    }
}

struct Output {
    bytes: Vec<u8>,
    limit: usize,
}

impl Output {
    fn put(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(Limit);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn len(&mut self, tiny: u8, long: u8, n: usize) -> Result<()> {
        match n {
            0..=15 => self.put(&[tiny | n as u8]),
            16..=255 => self.put(&[long, n as u8]),
            256..=65_535 => {
                self.put(&[long + 1])?;
                self.put(&(n as u16).to_be_bytes())
            }
            _ => {
                self.put(&[long + 2])?;
                self.put(&u32::try_from(n).map_err(|_| Limit)?.to_be_bytes())
            }
        }
    }

    fn text(&mut self, value: &str) -> Result<()> {
        self.len(0x80, 0xd0, value.len())?;
        self.put(value.as_bytes())
    }

    fn value(&mut self, value: &Value, depth: usize) -> Result<()> {
        if depth >= MAX_DEPTH {
            return Err(Limit);
        }
        match value {
            Value::Null => self.put(&[0xc0]),
            Value::Bool(v) => self.put(&[0xc2 + u8::from(*v)]),
            Value::Number(n) if n.is_f64() => {
                self.put(&[0xc1])?;
                self.put(&n.as_f64().ok_or(Unsupported)?.to_be_bytes())
            }
            Value::Number(n) => {
                let i = n.as_i64().ok_or(Unsupported)?;
                match i {
                    -16..=127 => self.put(&[i as u8]),
                    -128..=-17 => self.put(&[0xc8, i as u8]),
                    -32_768..=32_767 => {
                        self.put(&[0xc9])?;
                        self.put(&(i as i16).to_be_bytes())
                    }
                    -2_147_483_648..=2_147_483_647 => {
                        self.put(&[0xca])?;
                        self.put(&(i as i32).to_be_bytes())
                    }
                    _ => {
                        self.put(&[0xcb])?;
                        self.put(&i.to_be_bytes())
                    }
                }
            }
            Value::String(v) => self.text(v),
            Value::Array(items) => {
                self.len(0x90, 0xd4, items.len())?;
                for item in items {
                    self.value(item, depth + 1)?;
                }
                Ok(())
            }
            Value::Object(map) => {
                self.len(0xa0, 0xd8, map.len())?;
                for (key, v) in map {
                    self.text(key)?;
                    self.value(v, depth + 1)?;
                }
                Ok(())
            }
        }
    }
}

/// Includes the chunk headers and zero terminator. Check this before commit.
pub(super) fn frame(tag: u8, field: Option<&Value>, available: usize) -> Result<Vec<u8>> {
    let mut out = Output {
        bytes: Vec::new(),
        limit: available.min(MAX_RESPONSE),
    };
    out.put(&[0xb0 + u8::from(field.is_some()), tag])?;
    if let Some(field) = field {
        out.value(field, 0)?;
    }
    let size = out.bytes.len() + 2 * (out.bytes.len().div_ceil(65_535) + 1);
    if size > out.limit {
        return Err(Limit);
    }
    let mut result = Vec::with_capacity(size);
    for chunk in out.bytes.chunks(65_535) {
        result.extend_from_slice(&(chunk.len() as u16).to_be_bytes());
        result.extend_from_slice(chunk);
    }
    result.extend_from_slice(&[0, 0]);
    Ok(result)
}

#[cfg(test)]
mod tests;
