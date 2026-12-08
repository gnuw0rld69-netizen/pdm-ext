//! A reader for the flat key/value subset used by extension manifests.
//!
//! Manifests stay small on purpose: one assignment per line, no tables and no arrays. That keeps
//! the contract readable and avoids a parser crate in the core build.

use anyhow::{Error, bail};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    String(String),
    Bool(bool),
    Integer(u64),
}

pub fn parse_document(text: &str) -> Result<BTreeMap<String, Value>, Error> {
    let mut values = BTreeMap::new();
    for (line_no, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| anyhow::format_err!("line {}: expected key = value", line_no + 1))?;
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            bail!("line {}: invalid key '{key}'", line_no + 1);
        }
        if values.contains_key(key) {
            bail!("line {}: duplicate key '{key}'", line_no + 1);
        }
        values.insert(key.to_string(), parse_value(value.trim(), line_no + 1)?);
    }
    Ok(values)
}

fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    let mut escaped = false;
    for (index, byte) in line.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'#' if !quoted => return &line[..index],
            _ => {}
        }
    }
    line
}

fn parse_value(text: &str, line_no: usize) -> Result<Value, Error> {
    if text == "true" {
        return Ok(Value::Bool(true));
    }
    if text == "false" {
        return Ok(Value::Bool(false));
    }
    if text.bytes().all(|b| b.is_ascii_digit()) && !text.is_empty() {
        let integer = text.parse::<u64>().map_err(|_| {
            anyhow::format_err!("line {line_no}: integer '{text}' does not fit")
        })?;
        return Ok(Value::Integer(integer));
    }
    if let Some(inner) = text.strip_prefix('"') {
        let inner = inner
            .strip_suffix('"')
            .ok_or_else(|| anyhow::format_err!("line {line_no}: unterminated string"))?;
        return Ok(Value::String(unescape(inner, line_no)?));
    }
    bail!("line {line_no}: expected a string, bool or integer");
}

fn unescape(text: &str, line_no: usize) -> Result<String, Error> {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some(other) => bail!("line {line_no}: unknown escape '\\{other}'"),
            None => bail!("line {line_no}: trailing escape"),
        }
    }
    Ok(out)
}

pub fn require_string(values: &BTreeMap<String, Value>, key: &str) -> Result<String, Error> {
    match values.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value.clone()),
        Some(Value::String(_)) => bail!("'{key}' is empty"),
        Some(_) => bail!("'{key}' must be a string"),
        None => bail!("missing '{key}'"),
    }
}

pub fn require_integer(values: &BTreeMap<String, Value>, key: &str) -> Result<u32, Error> {
    match values.get(key) {
        Some(Value::Integer(value)) => u32::try_from(*value).map_err(|_| anyhow::format_err!("'{key}' is too large")),
        Some(_) => bail!("'{key}' must be an integer"),
        None => bail!("missing '{key}'"),
    }
}

pub fn optional_string(values: &BTreeMap<String, Value>, key: &str) -> Result<Option<String>, Error> {
    match values.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(Some(value.clone())),
        Some(Value::String(_)) => bail!("'{key}' is empty"),
        Some(_) => bail!("'{key}' must be a string"),
        None => Ok(None),
    }
}

pub fn optional_bool(values: &BTreeMap<String, Value>, key: &str) -> Result<Option<bool>, Error> {
    match values.get(key) {
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => bail!("'{key}' must be a bool"),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_escapes_do_not_hide_keys() {
        let values = parse_document(
            r#"
            # a comment
            id = "hello"
            enabled = true
            abi = 1
            name = "a \"quoted\" name" # trailing
            "#,
        )
        .unwrap();
        assert_eq!(values.get("id"), Some(&Value::String("hello".into())));
        assert_eq!(values.get("enabled"), Some(&Value::Bool(true)));
        assert_eq!(values.get("abi"), Some(&Value::Integer(1)));
        assert_eq!(
            values.get("name"),
            Some(&Value::String("a \"quoted\" name".into()))
        );
    }
}
