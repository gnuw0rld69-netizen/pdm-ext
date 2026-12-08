//! The on-disk description of one extension.
//!
//! `extension.toml` lives in the extension directory and is the source of truth. A drop-in may
//! point at that directory and may override only `enabled`, so enabling an extension never rewrites
//! the core configuration.

use std::path::{Path, PathBuf};

use anyhow::{Error, bail};
use serde::Serialize;

use crate::compat::{CoreVersion, compat_matches};
use crate::parse::{self, Value};
use crate::{ABI_VERSION, ALLOWED_ACCESS, KNOWN_BRIDGES, relative_inside, valid_id};

/// Why a manifest was not accepted. The message is safe to show to an administrator.
#[derive(Debug)]
pub struct ManifestError {
    pub message: String,
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ManifestError {}

impl From<Error> for ManifestError {
    fn from(err: Error) -> Self {
        Self {
            message: err.to_string(),
        }
    }
}

/// An `extension.toml` that passed the structural checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub abi: u32,
    pub pdm_compat: String,
    pub enabled: bool,
    pub access: String,
    /// Relative path of the static page, when the extension has one.
    pub ui: Option<String>,
    /// Relative path of the executable. Defaults to `bin/<id>` when the API is used.
    pub command: Option<String>,
    /// Optional seam bridges, for example `pve-qemu-create`. A drop-in cannot set this.
    pub bridge: Vec<String>,
}

fn parse_bridges(text: &str) -> Result<Vec<String>, Error> {
    let mut bridges = Vec::new();
    for part in text.split(',') {
        let name = part.trim();
        if name.is_empty() {
            bail!("empty bridge name");
        }
        if !KNOWN_BRIDGES.contains(&name) {
            bail!(
                "unknown bridge '{name}', known: {}",
                KNOWN_BRIDGES.join(", ")
            );
        }
        if !bridges.iter().any(|existing: &String| existing == name) {
            bridges.push(name.to_string());
        }
    }
    if bridges.is_empty() {
        bail!("bridge is empty");
    }
    Ok(bridges)
}

impl ExtensionManifest {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let values = parse::parse_document(text)?;
        let id = parse::require_string(&values, "id")?;
        if !valid_id(&id) {
            bail!("id '{id}' is not [a-z0-9][a-z0-9-]{{0,31}}");
        }
        let abi = parse::require_integer(&values, "abi")?;
        let access = parse::require_string(&values, "access")?;
        if !ALLOWED_ACCESS.contains(&access.as_str()) {
            bail!(
                "access '{access}' is not one of {}",
                ALLOWED_ACCESS.join(", ")
            );
        }
        let pdm_compat = parse::require_string(&values, "pdm_compat")?;
        // Reject a range the checker cannot understand at load time, not at the first request.
        let _ = compat_matches(CoreVersion::parse("0.0.0")?, &pdm_compat)?;
        let ui = parse::optional_string(&values, "ui")?;
        if let Some(ui) = &ui {
            if !relative_inside(ui) {
                bail!("ui path '{ui}' must stay inside the extension directory");
            }
        }
        let command = parse::optional_string(&values, "command")?;
        if let Some(command) = &command {
            if !relative_inside(command) {
                bail!("command path '{command}' must stay inside the extension directory");
            }
        }
        let bridge = match parse::optional_string(&values, "bridge")? {
            None => Vec::new(),
            Some(text) => parse_bridges(&text)?,
        };
        Ok(Self {
            id,
            name: parse::require_string(&values, "name")?,
            version: parse::require_string(&values, "version")?,
            abi,
            pdm_compat,
            enabled: parse::optional_bool(&values, "enabled")?.unwrap_or(true),
            access,
            ui,
            command,
            bridge,
        })
    }

    pub fn compatible_with(&self, core: CoreVersion) -> Result<bool, Error> {
        if self.abi != ABI_VERSION {
            return Ok(false);
        }
        Ok(compat_matches(core, &self.pdm_compat)?)
    }
}

/// A drop-in under `extensions.d`. It never replaces the manifest, it only selects a directory and
/// whether that extension is enabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropIn {
    pub id: String,
    pub root: Option<PathBuf>,
    pub enabled: Option<bool>,
}

impl DropIn {
    pub fn parse(id: &str, text: &str) -> Result<Self, Error> {
        if !valid_id(id) {
            bail!("drop-in id '{id}' is not a valid extension id");
        }
        let values = parse::parse_document(text)?;
        for key in values.keys() {
            if key != "root" && key != "enabled" {
                bail!("drop-in may only set 'root' and 'enabled', not '{key}'");
            }
        }
        let root = match values.get("root") {
            Some(Value::String(path)) if !path.is_empty() => Some(PathBuf::from(path)),
            Some(Value::String(_)) => bail!("root is empty"),
            Some(_) => bail!("root must be a string"),
            None => None,
        };
        if let Some(root) = &root {
            if !root.is_absolute() {
                bail!("root must be an absolute path");
            }
        }
        Ok(Self {
            id: id.to_string(),
            root,
            enabled: parse::optional_bool(&values, "enabled")?,
        })
    }
}

/// One extension after discovery, ready for the manager to describe or start.
#[derive(Clone, Debug, Serialize)]
pub struct LoadedExtension {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub access: String,
    pub ui: bool,
    pub compatible: bool,
    /// `packaged` or `drop-in`. Shown so an override is visible.
    pub source: String,
    pub root: PathBuf,
    /// Seam bridges this extension opted into. Not part of the public list.
    #[serde(skip)]
    pub bridge: Vec<String>,
    #[serde(skip)]
    pub command: Option<PathBuf>,
    #[serde(skip)]
    pub ui_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl LoadedExtension {
    /// Whether the manager may start this extension's process.
    pub fn runnable(&self) -> bool {
        self.enabled && self.compatible && self.error.is_none()
    }
}

/// Join `relative` onto `root` and require the canonical path to stay under `root`.
pub fn confine(root: &Path, relative: &str) -> Result<PathBuf, Error> {
    if !relative_inside(relative) {
        bail!("path '{relative}' escapes the extension directory");
    }
    let root = root
        .canonicalize()
        .map_err(|err| anyhow::format_err!("extension directory {}: {err}", root.display()))?;
    let joined = root.join(relative);
    let resolved = joined.canonicalize().map_err(|err| {
        anyhow::format_err!("path '{relative}' in {}: {err}", root.display())
    })?;
    if !resolved.starts_with(&root) {
        bail!("path '{relative}' resolves outside the extension directory");
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
        id = "hello"
        name = "Hello"
        version = "0.1.0"
        abi = 1
        pdm_compat = ">=1.2,<1.3"
        access = "System.Audit"
        ui = "ui/index.html"
        command = "bin/hello"
    "#;

    #[test]
    fn a_manifest_declares_only_the_allowed_privilege() {
        let manifest = ExtensionManifest::parse(MANIFEST).unwrap();
        assert_eq!(manifest.id, "hello");
        assert!(manifest.enabled);
        assert!(
            manifest
                .compatible_with(CoreVersion::parse("1.2.1").unwrap())
                .unwrap()
        );
        assert!(
            !manifest
                .compatible_with(CoreVersion::parse("1.3.0").unwrap())
                .unwrap()
        );
    }

    #[test]
    fn a_foreign_privilege_or_abi_is_refused() {
        let text = MANIFEST.replace("System.Audit", "Sys.Console");
        assert!(ExtensionManifest::parse(&text).is_err());
        let text = MANIFEST.replace("abi = 1", "abi = 2");
        let manifest = ExtensionManifest::parse(&text).unwrap();
        assert!(
            !manifest
                .compatible_with(CoreVersion::parse("1.2.1").unwrap())
                .unwrap()
        );
    }

    #[test]
    fn the_vm_create_manifest_opts_into_the_bridge() {
        let text = include_str!("../../vm-create/extension.toml");
        let manifest = ExtensionManifest::parse(text).unwrap();
        assert_eq!(manifest.bridge, ["pve-qemu-create"]);
        assert!(manifest.command.is_none());
    }

    #[test]
    fn the_sample_manifest_is_accepted() {
        let text = include_str!("../../examples/hello/extension.toml");
        let manifest = ExtensionManifest::parse(text).unwrap();
        assert_eq!(manifest.id, "hello");
        assert_eq!(manifest.access, "System.Audit");
        assert!(
            manifest
                .compatible_with(CoreVersion::parse("1.2.1").unwrap())
                .unwrap()
        );
    }

    #[test]
    fn a_drop_in_cannot_rewrite_the_manifest() {
        let drop_in = DropIn::parse("hello", "enabled = false\nroot = \"/opt/hello\"\n").unwrap();
        assert_eq!(drop_in.enabled, Some(false));
        assert!(DropIn::parse("hello", "access = \"System.Modify\"\n").is_err());
        assert!(DropIn::parse("hello", "root = \"relative\"\n").is_err());
    }
}
