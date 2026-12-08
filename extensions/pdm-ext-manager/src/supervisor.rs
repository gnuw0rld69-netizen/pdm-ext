//! Start each enabled extension as its own process and talk to it over a unix socket.
//!
//! The child is killed when it is disabled or when this supervisor is dropped. It never receives
//! the privileged API socket, and a crash is reported only for that extension.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Error;
use pdm_ext_abi::{CoreVersion, LoadedExtension, MAX_RESPONSE_BODY, confine};
use thiserror::Error as ThisError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::time::{Instant, timeout};

use crate::catalog::discover;
use crate::http_codec::{self, ProxyRequest, ProxyResponse, UiFile, content_type_for};
use crate::{ExtensionStatus, Paths};

const READY_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A failure that belongs to one extension. The API daemon keeps serving everything else.
#[derive(Debug, ThisError)]
pub enum ExtError {
    #[error("extension '{0}' not found")]
    NotFound(String),
    #[error("extension '{0}' is disabled")]
    Disabled(String),
    #[error("{0}")]
    Rejected(String),
    #[error("extension '{id}' is unavailable: {message}")]
    Unavailable { id: String, message: String },
}

struct Running {
    child: Child,
    socket: PathBuf,
    root: PathBuf,
}

/// Discovers manifests and owns the child processes of the extensions that have been used.
pub struct Supervisor {
    paths: Paths,
    core: CoreVersion,
    inner: tokio::sync::Mutex<HashMap<String, Running>>,
}

impl Supervisor {
    pub fn new(paths: Paths, pdm_version: &str) -> Result<Self, Error> {
        Ok(Self {
            paths,
            core: CoreVersion::parse(pdm_version)?,
            inner: tokio::sync::Mutex::new(HashMap::new()),
        })
    }

    pub fn lookup(&self, id: &str) -> Option<LoadedExtension> {
        discover(&self.paths, self.core)
            .into_iter()
            .find(|ext| ext.id == id)
    }

    /// Rescan manifests, stop anything no longer enabled, and report what is installed.
    pub async fn statuses(&self) -> Vec<ExtensionStatus> {
        self.reconcile().await;
        let running = self.inner.lock().await;
        discover(&self.paths, self.core)
            .iter()
            .map(|ext| {
                let mut status = ExtensionStatus::from(ext);
                status.running = running.contains_key(&ext.id);
                status
            })
            .collect()
    }

    pub fn read_ui(&self, ext: &LoadedExtension, relative: &str) -> Result<UiFile, ExtError> {
        let index = ext.ui_file.as_ref().ok_or_else(|| ExtError::Rejected(format!(
            "extension '{}' has no page",
            ext.id
        )))?;
        let path = if relative.is_empty() {
            index.clone()
        } else {
            let ui_dir = index.parent().ok_or_else(|| {
                ExtError::Rejected(format!("extension '{}' has no page directory", ext.id))
            })?;
            confine(ui_dir, relative).map_err(|err| ExtError::Rejected(err.to_string()))?
        };
        if !path.is_file() {
            return Err(ExtError::NotFound(format!(
                "extension '{}' has no such page",
                ext.id
            )));
        }
        let body = std::fs::read(&path).map_err(|err| ExtError::Unavailable {
            id: ext.id.clone(),
            message: err.to_string(),
        })?;
        if body.len() > MAX_RESPONSE_BODY {
            return Err(ExtError::Rejected("page is too large".into()));
        }
        Ok(UiFile {
            content_type: content_type_for(&path.display().to_string()),
            body,
        })
    }

    pub async fn proxy(
        &self,
        ext: &LoadedExtension,
        request: ProxyRequest,
    ) -> Result<ProxyResponse, ExtError> {
        if ext.command.is_none() {
            return Err(ExtError::Rejected(format!(
                "extension '{}' has no API",
                ext.id
            )));
        }
        let socket = self.ensure_started(ext).await?;
        timeout(REQUEST_TIMEOUT, exchange(&socket, &request))
            .await
            .map_err(|_| ExtError::Unavailable {
                id: ext.id.clone(),
                message: "timed out".into(),
            })?
    }

    async fn ensure_started(&self, ext: &LoadedExtension) -> Result<PathBuf, ExtError> {
        let mut guard = self.inner.lock().await;
        if let Some(running) = guard.get_mut(&ext.id) {
            let alive = matches!(running.child.try_wait(), Ok(None));
            if alive && running.root == ext.root {
                return Ok(running.socket.clone());
            }
            reap(guard.remove(&ext.id).unwrap()).await;
        }
        let socket = self.paths.socket_dir.join(format!("{}.sock", ext.id));
        std::fs::create_dir_all(&self.paths.socket_dir).map_err(|err| ExtError::Unavailable {
            id: ext.id.clone(),
            message: err.to_string(),
        })?;
        let _ = std::fs::remove_file(&socket);
        let command = ext.command.as_ref().ok_or_else(|| {
            ExtError::Rejected(format!("extension '{}' has no API", ext.id))
        })?;
        let mut child = spawn(ext, command, &socket)?;
        if let Err(err) = wait_until_ready(&ext.id, &socket, &mut child).await {
            reap_child(&mut child, &socket).await;
            return Err(err);
        }
        guard.insert(
            ext.id.clone(),
            Running {
                child,
                socket: socket.clone(),
                root: ext.root.clone(),
            },
        );
        Ok(socket)
    }

    async fn reconcile(&self) {
        let runnable: Vec<String> = discover(&self.paths, self.core)
            .into_iter()
            .filter(|ext| ext.runnable() && ext.command.is_some())
            .map(|ext| ext.id)
            .collect();
        let mut guard = self.inner.lock().await;
        let stale: Vec<String> = guard
            .keys()
            .filter(|id| !runnable.iter().any(|keep| keep == *id))
            .cloned()
            .collect();
        for id in stale {
            if let Some(running) = guard.remove(&id) {
                reap(running).await;
            }
        }
        let dead: Vec<String> = guard
            .iter_mut()
            .filter_map(|(id, running)| match running.child.try_wait() {
                Ok(Some(_)) => Some(id.clone()),
                _ => None,
            })
            .collect();
        for id in dead {
            if let Some(running) = guard.remove(&id) {
                let _ = std::fs::remove_file(&running.socket);
            }
        }
    }
}

fn spawn(ext: &LoadedExtension, command: &Path, socket: &Path) -> Result<Child, ExtError> {
    Command::new(command)
        .current_dir(&ext.root)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("PDM_EXT_SOCKET", socket)
        .env("PDM_EXT_ID", &ext.id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Inherit stderr so a chatty extension cannot block on a pipe nobody reads.
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| ExtError::Unavailable {
            id: ext.id.clone(),
            message: format!("failed to start {}: {err}", command.display()),
        })
}

async fn wait_until_ready(id: &str, socket: &Path, child: &mut Child) -> Result<(), ExtError> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if socket.exists() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(ExtError::Unavailable {
                id: id.to_string(),
                message: format!("extension exited before listening ({status})"),
            });
        }
        if Instant::now() >= deadline {
            return Err(ExtError::Unavailable {
                id: id.to_string(),
                message: "extension did not open its socket".into(),
            });
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn reap(mut running: Running) {
    reap_child(&mut running.child, &running.socket).await;
}

async fn reap_child(child: &mut Child, socket: &Path) {
    let _ = child.start_kill();
    let _ = timeout(Duration::from_secs(2), child.wait()).await;
    let _ = std::fs::remove_file(socket);
}

async fn exchange(socket: &Path, request: &ProxyRequest) -> Result<ProxyResponse, ExtError> {
    let encoded = http_codec::encode_request(request).map_err(|err| ExtError::Rejected(err.to_string()))?;
    let mut stream = UnixStream::connect(socket).await.map_err(|err| ExtError::Unavailable {
        id: request.extension_id.clone(),
        message: err.to_string(),
    })?;
    stream
        .write_all(&encoded)
        .await
        .map_err(|err| ExtError::Unavailable {
            id: request.extension_id.clone(),
            message: err.to_string(),
        })?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let read = stream.read(&mut tmp).await.map_err(|err| ExtError::Unavailable {
            id: request.extension_id.clone(),
            message: err.to_string(),
        })?;
        if read == 0 {
            break;
        }
        if buf.len().saturating_add(read) > MAX_RESPONSE_BODY + 64 * 1024 {
            return Err(ExtError::Rejected("extension response is too large".into()));
        }
        buf.extend_from_slice(&tmp[..read]);
    }
    http_codec::decode_response(&buf).map_err(|err| ExtError::Unavailable {
        id: request.extension_id.clone(),
        message: err.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn a_socket_roundtrip_returns_the_extension_body() {
        let dir = std::env::temp_dir().join(format!("pdm-ext-proxy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("ext.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await.unwrap();
            let body = b"{\"pong\":true}";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
        });
        let response = exchange(
            &socket,
            &ProxyRequest {
                method: "GET".into(),
                path: "/ping".into(),
                query: None,
                headers: Vec::new(),
                body: Vec::new(),
                auth_id: None,
                extension_id: "hello".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{\"pong\":true}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
