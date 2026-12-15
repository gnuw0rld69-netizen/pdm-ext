//! Contract between the Datacenter Manager and an out-of-process extension.
//!
//! The core package version is not this crate's version. An extension declares the core versions
//! it accepts in `pdm_compat`, and the manager refuses to run it when the running core is outside
//! that range. Extension code is not linked into the core crates.

mod bridge;
mod compat;
mod manifest;
mod parse;

pub use bridge::{
    KNOWN_BRIDGES, PVE_QEMU_CREATE, qemu_clone_param_allowed, qemu_create_param_allowed,
    qemu_param_value_allowed,
};
pub use compat::{CoreVersion, compat_matches};
pub use manifest::{DropIn, ExtensionManifest, LoadedExtension, ManifestError, confine};

/// ABI this tree speaks. A manifest with a different `abi` is not loaded.
pub const ABI_VERSION: u32 = 1;

/// Packaged extensions, one directory per id, each with an `extension.toml`.
pub const PACKAGED_ROOT: &str = "/usr/lib/pdm/extensions";

/// Root-owned drop-ins. A drop-in enables a local extension or overrides `enabled` of a packaged
/// one. The unprivileged API daemon only reads this directory.
pub const DROPIN_DIR: &str = "/etc/proxmox-datacenter-manager/extensions.d";

/// Unix sockets of running extensions. The API daemon creates this directory.
pub const SOCKET_DIR: &str = "/run/proxmox-datacenter-manager/ext";

/// Privileges an extension may require. Anything else is rejected so a manifest cannot invent a
/// privilege or ask for the privileged API.
pub const ALLOWED_ACCESS: &[&str] = &[
    "System.Audit",
    "System.Modify",
    "Resource.Audit",
    "Resource.Modify",
];

/// How many path segments the core router can forward under `/ext/{id}/api` and `/ext/{id}/ui`.
/// The router is a compile-time tree, so this is a fixed depth rather than a wildcard.
pub const MAX_PATH_SEGMENTS: usize = 6;

/// Request body the manager will read before forwarding. Larger bodies are rejected.
pub const MAX_REQUEST_BODY: usize = 1024 * 1024;

/// Response body the manager will read from an extension. Larger responses are rejected.
pub const MAX_RESPONSE_BODY: usize = 4 * 1024 * 1024;

/// An extension id: `[a-z0-9][a-z0-9_-]{0,31}`.
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    id.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// A relative path that cannot escape `root` once joined, before canonicalization.
pub fn relative_inside(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    !path
        .split(['/', '\\'])
        .any(|part| part.is_empty() || part == "." || part == "..")
}

/// Headers the manager never forwards to an extension. The extension must not see the caller's
/// cookie or CSRF token, and must not be able to act as that caller against the core.
pub fn forwarded_header(name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || name.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "cookie"
            | "authorization"
            | "proxy-authorization"
            | "csrfpreventiontoken"
            | "x-csrf-token"
            | "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "transfer-encoding"
            | "te"
            | "upgrade"
            | "content-length"
            | "trailer"
    )
}

/// A value safe to put in a single HTTP header line.
pub fn header_value_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| (0x20..0x7f).contains(&b) && b != b'\r' && b != b'\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_the_documented_pattern() {
        assert!(valid_id("hello"));
        assert!(valid_id("a"));
        assert!(valid_id("ext-1"));
        assert!(valid_id("create_vm"));
        assert!(!valid_id(""));
        assert!(!valid_id("Hello"));
        assert!(!valid_id("-hello"));
        assert!(!valid_id("hello/world"));
        assert!(!valid_id(&"a".repeat(33)));
    }

    #[test]
    fn relative_paths_cannot_climb_out() {
        assert!(relative_inside("bin/hello"));
        assert!(relative_inside("ui/index.html"));
        assert!(!relative_inside("../etc/passwd"));
        assert!(!relative_inside("/usr/bin/hello"));
        assert!(!relative_inside("ui//index.html"));
        assert!(!relative_inside("ui/./index.html"));
    }

    #[test]
    fn cookies_and_csrf_are_not_forwarded() {
        assert!(!forwarded_header("Cookie"));
        assert!(!forwarded_header("CSRFPreventionToken"));
        assert!(!forwarded_header("Authorization"));
        assert!(forwarded_header("Accept"));
        assert!(forwarded_header("Content-Type"));
        assert!(!forwarded_header("Bad\r\nName"));
    }
}
