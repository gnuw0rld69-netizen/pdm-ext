//! A small version-range check so extensions can declare which core versions they accept.
//!
//! Only `major.minor.patch` and the operators `=`, `==`, `>`, `>=`, `<`, `<=` are accepted,
//! combined with commas. A missing component is zero, so `1.2` is `1.2.0` and `>=1.2,<1.3`
//! matches core `1.2.1` but not `1.3.0`.

use anyhow::{Error, bail};

/// A core version. This is not the extension's own version.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct CoreVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl CoreVersion {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let text = text.trim();
        if text.is_empty() {
            bail!("empty version");
        }
        let mut parts = text.split('.');
        let major = parse_component(parts.next().unwrap_or(""))?;
        let minor = match parts.next() {
            Some(part) => parse_component(part)?,
            None => 0,
        };
        let patch = match parts.next() {
            Some(part) => parse_component(part)?,
            None => 0,
        };
        if parts.next().is_some() {
            bail!("version '{text}' has more than three components");
        }
        Ok(Self {
            major,
            minor,
            patch,
        })
    }
}

fn parse_component(text: &str) -> Result<u64, Error> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid version component '{text}'");
    }
    text.parse()
        .map_err(|_| anyhow::format_err!("invalid version component '{text}'"))
}

/// Whether `version` satisfies every comma-separated clause in `range`.
pub fn compat_matches(version: CoreVersion, range: &str) -> Result<bool, Error> {
    let range = range.trim();
    if range.is_empty() {
        bail!("empty compatibility range");
    }
    for clause in range.split(',') {
        let clause = clause.trim();
        if clause.is_empty() {
            bail!("empty compatibility clause");
        }
        let (op, raw) = split_operator(clause)?;
        let bound = CoreVersion::parse(raw)?;
        let ok = match op {
            "=" | "==" => version == bound,
            ">" => version > bound,
            ">=" => version >= bound,
            "<" => version < bound,
            "<=" => version <= bound,
            _ => bail!("unknown operator '{op}'"),
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

fn split_operator(clause: &str) -> Result<(&str, &str), Error> {
    let op = ["==", ">=", "<=", ">", "<", "="]
        .into_iter()
        .find(|op| clause.starts_with(op))
        .ok_or_else(|| anyhow::format_err!("compatibility clause '{clause}' has no operator"))?;
    let rest = clause[op.len()..].trim();
    if rest.is_empty() {
        bail!("compatibility clause '{clause}' has no version");
    }
    Ok((op, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> CoreVersion {
        CoreVersion::parse(text).unwrap()
    }

    #[test]
    fn a_minor_range_accepts_the_current_patch_and_rejects_the_next_minor() {
        let current = v("1.2.1");
        assert!(compat_matches(current, ">=1.2,<1.3").unwrap());
        assert!(compat_matches(current, ">=1.2.0,<1.3.0").unwrap());
        assert!(!compat_matches(v("1.3.0"), ">=1.2,<1.3").unwrap());
        assert!(!compat_matches(v("1.1.9"), ">=1.2,<1.3").unwrap());
    }

    #[test]
    fn equality_and_broken_ranges_are_rejected() {
        assert!(compat_matches(v("1.2.1"), "=1.2.1").unwrap());
        assert!(!compat_matches(v("1.2.1"), "==1.2.0").unwrap());
        assert!(compat_matches(v("1.2"), ">=1.2").is_err() == false);
        assert!(CoreVersion::parse("1.2.1-dev").is_err());
        assert!(compat_matches(v("1.2.1"), "").is_err());
        assert!(compat_matches(v("1.2.1"), "1.2").is_err());
    }
}
