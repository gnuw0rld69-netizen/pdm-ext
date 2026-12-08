//! Loads extension manifests and runs each extension as its own process.
//!
//! The core API daemon links this crate only to list extensions and to proxy `/ext/{id}/...`.
//! Extension code itself is never linked in, and a failed extension does not stop the daemon.
//! Enablement is a root-owned drop-in; this crate does not write remotes, views or the ACL.

mod catalog;
mod http_codec;
mod supervisor;

pub use catalog::{disable, discover, enable};
pub use http_codec::{ProxyRequest, ProxyResponse, UiFile};
pub use pdm_ext_abi::{DROPIN_DIR, LoadedExtension, PACKAGED_ROOT, SOCKET_DIR};
pub use supervisor::{ExtError, Supervisor};

use std::path::PathBuf;

/// Directories the manager reads and the socket directory it creates.
#[derive(Clone, Debug)]
pub struct Paths {
    pub packaged_root: PathBuf,
    pub dropin_dir: PathBuf,
    pub socket_dir: PathBuf,
}

impl Paths {
    /// The paths used on an installed node.
    pub fn system() -> Self {
        Self {
            packaged_root: PathBuf::from(PACKAGED_ROOT),
            dropin_dir: PathBuf::from(DROPIN_DIR),
            socket_dir: PathBuf::from(SOCKET_DIR),
        }
    }
}

/// One row of `GET /ext`. `running` is filled by the supervisor; discovery leaves it false.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ExtensionStatus {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub access: String,
    pub ui: bool,
    pub compatible: bool,
    pub running: bool,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<&LoadedExtension> for ExtensionStatus {
    fn from(ext: &LoadedExtension) -> Self {
        Self {
            id: ext.id.clone(),
            name: ext.name.clone(),
            version: ext.version.clone(),
            enabled: ext.enabled,
            access: ext.access.clone(),
            ui: ext.ui,
            compatible: ext.compatible,
            running: false,
            source: ext.source.clone(),
            error: ext.error.clone(),
        }
    }
}
