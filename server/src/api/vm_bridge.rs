//! Allowlisted PVE QEMU create calls for an extension.
//!
//! The extension process never sees the remote token. The seam performs the call with the token
//! PDM already has, and only after the caller's privilege covers that remote. A privilege on one
//! existing guest does not allow creating a guest on the remote.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Error;
use http::{Response, StatusCode};
use pdm_api_types::{
    PRIV_RESOURCE_AUDIT, PRIV_RESOURCE_CREATE, PRIV_RESOURCE_MODIFY, PRIV_RESOURCE_POWER_MANAGEMENT,
    PRIV_SYS_MODIFY,
};
use pdm_api_types::remotes::RemoteType;
use pdm_ext_abi::{
    PVE_QEMU_CREATE, qemu_clone_param_allowed, qemu_create_param_allowed, qemu_param_value_allowed,
};
use proxmox_client::HttpApiClient;
use proxmox_http::Body;
use proxmox_router::{http_bail, http_err};
use serde_json::{Map, Value, json};

use crate::acl::Access;
use crate::api::pve::get_remote;

/// Handle `/ext/{id}/api/bridge/...` when the extension opted into the create bridge.
pub async fn handle(
    access: &Access,
    bridge: &[String],
    method: &str,
    relative: &str,
    query: &str,
    body: &[u8],
) -> Result<Response<Body>, Error> {
    if !bridge.iter().any(|name| name == PVE_QEMU_CREATE) {
        http_bail!(FORBIDDEN, "this extension has no PVE create bridge");
    }
    let action = relative
        .strip_prefix("bridge/")
        .filter(|action| !action.is_empty() && !action.contains('/'))
        .ok_or_else(|| http_err!(NOT_FOUND, "unknown create-bridge action"))?;
    let result = match (method, action) {
        ("GET", "remotes") => list_pve_remotes(access)?,
        ("GET", "settings") => serde_json::to_value(read_settings())?,
        ("POST", "settings") => write_settings(access, body)?,
        ("GET", "nodes") => list_nodes(access, &query_one(query, "remote")?).await?,
        ("GET", "nextid") => {
            let query = query_map(query);
            nextid(
                access,
                required(&query, "remote")?,
                query.get("node").map(String::as_str),
            )
            .await?
        }
        ("GET", "storages") => {
            let query = query_map(query);
            storages(
                &access,
                required(&query, "remote")?,
                required(&query, "node")?,
            )
            .await?
        }
        ("GET", "networks") => {
            let query = query_map(query);
            networks(
                &access,
                required(&query, "remote")?,
                required(&query, "node")?,
            )
            .await?
        }
        ("GET", "content") => {
            let query = query_map(query);
            content(
                &access,
                required(&query, "remote")?,
                required(&query, "node")?,
                required(&query, "storage")?,
                query.get("content").map(String::as_str).unwrap_or("iso"),
            )
            .await?
        }
        ("POST", "create") => create(&access, body).await?,
        ("POST", "clone") => clone_vm(&access, body).await?,
        ("POST", "start") => start(&access, body).await?,
        _ => http_bail!(NOT_FOUND, "unknown create-bridge action '{action}'"),
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&result)?))
        .unwrap())
}

pub(crate) async fn list_nodes(access: &Access, remote: &str) -> Result<Value, Error> {
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(&remote, "/api2/extjs/nodes").await
}

pub(crate) async fn nextid(access: &Access, remote: &str, node: Option<&str>) -> Result<Value, Error> {
    let start = read_settings().vmid_start.clamp(100, 999_999_999);
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    // PVE `nextid?vmid=N` asserts that N itself is free. It does not search upward, so an
    // occupied start such as 100 is a 400, not the next free id.
    let mut used = match pve_get(&remote, "/api2/extjs/cluster/resources?type=vm").await {
        Ok(data) => collect_vmids(&data),
        Err(_) => HashSet::new(),
    };
    if let Some(node) = node {
        let node = pve_name(node, "node")?;
        for kind in ["qemu", "lxc"] {
            if let Ok(guests) = pve_get(&remote, &format!("/api2/extjs/nodes/{node}/{kind}")).await {
                used.extend(collect_vmids(&guests));
            }
        }
    }
    Ok(Value::from(first_free(start, &used)?))
}

/// Put the next free cluster VMID into `params[key]` when that key was omitted.
pub(crate) async fn fill_free_vmid(
    access: &Access,
    remote: &str,
    node: &str,
    params: &mut Map<String, Value>,
    key: &str,
) -> Result<(), Error> {
    if params.contains_key(key) {
        return Ok(());
    }
    let assigned = nextid(access, remote, Some(node)).await?;
    let number = match &assigned {
        Value::String(text) => text
            .parse::<u64>()
            .map_err(|_| http_err!(BAD_GATEWAY, "remote did not return a VMID"))?,
        Value::Number(number) => number
            .as_u64()
            .ok_or_else(|| http_err!(BAD_GATEWAY, "remote did not return a VMID"))?,
        _ => http_bail!(BAD_GATEWAY, "remote did not return a VMID"),
    };
    params.insert(key.to_string(), Value::from(vmid_in_range(number)?));
    Ok(())
}

pub(crate) fn list_pve_remotes(access: &Access) -> Result<Value, Error> {
    let mut remotes = Vec::new();
    for (id, remote) in access.remotes()? {
        if remote.ty != RemoteType::Pve || remote.is_disabled() {
            continue;
        }
        let on_remote = access.check(&["resource", id], PRIV_RESOURCE_AUDIT).is_ok();
        let below = access.any_below(&["resource", id], PRIV_RESOURCE_AUDIT)?;
        if !on_remote && !below {
            continue;
        }
        remotes.push(json!({ "id": id }));
    }
    remotes.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    Ok(Value::Array(remotes))
}

pub(crate) async fn storages(access: &Access, remote: &str, node: &str) -> Result<Value, Error> {
    let node = pve_name(node, "node")?;
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(
        &remote,
        &format!("/api2/extjs/nodes/{node}/storage?enabled=1"),
    )
    .await
}

pub(crate) async fn networks(access: &Access, remote: &str, node: &str) -> Result<Value, Error> {
    let node = pve_name(node, "node")?;
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(
        &remote,
        &format!("/api2/extjs/nodes/{node}/network?type=any_bridge"),
    )
    .await
}

pub(crate) async fn content(
    access: &Access,
    remote: &str,
    node: &str,
    storage: &str,
    content: &str,
) -> Result<Value, Error> {
    let node = pve_name(node, "node")?;
    let storage = pve_name(storage, "storage")?;
    if !matches!(content, "iso" | "vztmpl" | "import") {
        http_bail!(BAD_REQUEST, "content must be iso, vztmpl or import");
    }
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(
        &remote,
        &format!("/api2/extjs/nodes/{node}/storage/{storage}/content?content={content}"),
    )
    .await
}

pub(crate) async fn create(access: &Access, body: &[u8]) -> Result<Value, Error> {
    let request: BridgeWrite = serde_json::from_slice(body)
        .map_err(|err| http_err!(BAD_REQUEST, "invalid create request: {err}"))?;
    let node = pve_name(&request.node, "node")?;
    let params = checked_params(&request.params, qemu_create_param_allowed)?;
    let vmid = required_vmid(&params)?;
    // Create is on the remote, not on an existing guest. A guest-scoped privilege must not match.
    let remote = pve_remote(access, &request.remote, PRIV_RESOURCE_CREATE)?;
    let upid = pve_post(
        &remote,
        &format!("/api2/extjs/nodes/{node}/qemu"),
        &Value::Object(params),
    )
    .await?;
    crate::api::resources::refresh_cached_resources(&remote);
    Ok(json!({
        "remote": request.remote,
        "node": node,
        "vmid": vmid,
        "upid": upid,
    }))
}

pub(crate) async fn clone_vm(access: &Access, body: &[u8]) -> Result<Value, Error> {
    let request: BridgeWrite = serde_json::from_slice(body)
        .map_err(|err| http_err!(BAD_REQUEST, "invalid clone request: {err}"))?;
    let node = pve_name(&request.node, "node")?;
    let source = request
        .vmid
        .ok_or_else(|| http_err!(BAD_REQUEST, "clone requires the source vmid"))?;
    let source = vmid_in_range(source)?;
    let params = checked_params(&request.params, qemu_clone_param_allowed)?;
    let newid = required_vmid(&params)?;
    access.check(
        &["resource", &request.remote, "guest", &source.to_string()],
        PRIV_RESOURCE_AUDIT,
    )?;
    let remote = pve_remote(access, &request.remote, PRIV_RESOURCE_CREATE)?;
    let upid = pve_post(
        &remote,
        &format!("/api2/extjs/nodes/{node}/qemu/{source}/clone"),
        &Value::Object(params),
    )
    .await?;
    crate::api::resources::refresh_cached_resources(&remote);
    Ok(json!({
        "remote": request.remote,
        "node": node,
        "vmid": newid,
        "upid": upid,
    }))
}

pub(crate) async fn start(access: &Access, body: &[u8]) -> Result<Value, Error> {
    let request: BridgeWrite = serde_json::from_slice(body)
        .map_err(|err| http_err!(BAD_REQUEST, "invalid start request: {err}"))?;
    let node = pve_name(&request.node, "node")?;
    let vmid = request
        .vmid
        .ok_or_else(|| http_err!(BAD_REQUEST, "start requires vmid"))?;
    let vmid = vmid_in_range(vmid)?;
    // The new guest may not be in a cache yet. The check is still on its ACL path, so a privilege
    // on the remote covers it and a privilege on a different guest does not.
    access.check(
        &[
            "resource",
            &request.remote,
            "guest",
            &vmid.to_string(),
        ],
        PRIV_RESOURCE_POWER_MANAGEMENT,
    )?;
    let remote = remote_config(access, &request.remote)?;
    let upid = pve_post(
        &remote,
        &format!("/api2/extjs/nodes/{node}/qemu/{vmid}/status/start"),
        &json!({}),
    )
    .await?;
    Ok(json!({ "remote": request.remote, "node": node, "vmid": vmid, "upid": upid }))
}

#[derive(serde::Deserialize)]
struct BridgeWrite {
    remote: String,
    node: String,
    vmid: Option<u64>,
    #[serde(default)]
    params: Map<String, Value>,
}

fn checked_params(
    params: &Map<String, Value>,
    allowed: fn(&str) -> bool,
) -> Result<Map<String, Value>, Error> {
    if params.is_empty() {
        http_bail!(BAD_REQUEST, "missing parameters");
    }
    let mut out = Map::new();
    for (key, value) in params {
        if !allowed(key) {
            http_bail!(BAD_REQUEST, "parameter '{key}' is not part of VM creation");
        }
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => {
                if *flag {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
            _ => http_bail!(BAD_REQUEST, "parameter '{key}' must be a string, number or bool"),
        };
        if !qemu_param_value_allowed(key, &text) {
            http_bail!(BAD_REQUEST, "parameter '{key}' has a value that cannot be forwarded");
        }
        // PVE accepts 0/1 more reliably than a JSON bool.
        let forwarded = match value {
            Value::Bool(flag) => Value::from(u8::from(*flag)),
            other => other.clone(),
        };
        out.insert(key.clone(), forwarded);
    }
    Ok(out)
}

fn required_vmid(params: &Map<String, Value>) -> Result<u64, Error> {
    let key = if params.contains_key("newid") {
        "newid"
    } else {
        "vmid"
    };
    let value = params
        .get(key)
        .ok_or_else(|| http_err!(BAD_REQUEST, "missing {key}"))?;
    let number = match value {
        Value::Number(number) => number
            .as_u64()
            .ok_or_else(|| http_err!(BAD_REQUEST, "{key} is not an integer"))?,
        Value::String(text) => text
            .parse()
            .map_err(|_| http_err!(BAD_REQUEST, "{key} is not an integer"))?,
        _ => http_bail!(BAD_REQUEST, "{key} is not an integer"),
    };
    vmid_in_range(number)
}

fn vmid_in_range(vmid: u64) -> Result<u64, Error> {
    if (100..=999_999_999).contains(&vmid) {
        Ok(vmid)
    } else {
        http_bail!(BAD_REQUEST, "vmid must be between 100 and 999999999");
    }
}

fn pve_remote(
    access: &Access,
    id: &str,
    privilege: u64,
) -> Result<pdm_api_types::remotes::Remote, Error> {
    let id = pve_name(id, "remote")?;
    access.check(&["resource", id], privilege)?;
    remote_config(access, id)
}

fn remote_config(
    access: &Access,
    id: &str,
) -> Result<pdm_api_types::remotes::Remote, Error> {
    let id = pve_name(id, "remote")?;
    Ok(get_remote(access.remotes()?, id)?.clone())
}

fn pve_name<'a>(value: &'a str, what: &str) -> Result<&'a str, Error> {
    let ok = (1..=64).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if ok {
        Ok(value)
    } else {
        http_bail!(BAD_REQUEST, "invalid {what}");
    }
}

async fn pve_get(remote: &pdm_api_types::remotes::Remote, path: &str) -> Result<Value, Error> {
    let client = crate::connection::make_raw_client(remote)?;
    let data = client
        .get(path)
        .await
        .map_err(|err| http_err!(BAD_GATEWAY, "remote request failed: {err}"))?
        .expect_json::<Value>()
        .map_err(|err| http_err!(BAD_GATEWAY, "remote response was not JSON: {err}"))?
        .data;
    Ok(data)
}

async fn pve_post(
    remote: &pdm_api_types::remotes::Remote,
    path: &str,
    body: &Value,
) -> Result<Value, Error> {
    let client = crate::connection::make_raw_client(remote)?;
    let data = client
        .post(path, body)
        .await
        .map_err(|err| http_err!(BAD_GATEWAY, "remote request failed: {err}"))?
        .expect_json::<Value>()
        .map_err(|err| http_err!(BAD_GATEWAY, "remote response was not JSON: {err}"))?
        .data;
    Ok(data)
}

fn query_map(query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

fn query_one(query: &str, key: &str) -> Result<String, Error> {
    required(&query_map(query), key).map(str::to_string)
}

fn required<'a>(query: &'a HashMap<String, String>, key: &str) -> Result<&'a str, Error> {
    query
        .get(key)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| http_err!(BAD_REQUEST, "missing {key}"))
}

const SETTINGS_PATH: &str = pdm_buildcfg::statedir!("/vm-create.json");

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct CreateSettings {
    #[serde(default = "default_vmid_start")]
    vmid_start: u64,
    #[serde(default)]
    disk_storage: String,
    #[serde(default)]
    iso_storage: String,
    #[serde(default)]
    bridge: String,
}

fn default_vmid_start() -> u64 {
    100
}

impl Default for CreateSettings {
    fn default() -> Self {
        Self {
            vmid_start: default_vmid_start(),
            disk_storage: String::new(),
            iso_storage: String::new(),
            bridge: String::new(),
        }
    }
}

impl CreateSettings {
    fn validate(&self) -> Result<(), Error> {
        if !(100..=999_999_999).contains(&self.vmid_start) {
            http_bail!(BAD_REQUEST, "vmid start must be between 100 and 999999999");
        }
        for (value, what) in [
            (self.disk_storage.as_str(), "disk storage"),
            (self.iso_storage.as_str(), "iso storage"),
            (self.bridge.as_str(), "bridge"),
        ] {
            if !value.is_empty() {
                pve_name(value, what)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn settings_value() -> Value {
    serde_json::to_value(read_settings()).unwrap_or(Value::Null)
}

pub(crate) fn read_settings() -> CreateSettings {
    std::fs::read(SETTINGS_PATH)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(crate) fn write_settings(access: &Access, body: &[u8]) -> Result<Value, Error> {
    if access.check(&["system"], PRIV_SYS_MODIFY).is_err()
        && !access.any_below(&["resource"], PRIV_RESOURCE_MODIFY)?
    {
        http_bail!(FORBIDDEN, "permission check failed");
    }
    let settings: CreateSettings = serde_json::from_slice(body)
        .map_err(|err| http_err!(BAD_REQUEST, "invalid settings: {err}"))?;
    settings.validate()?;
    let path = Path::new(SETTINGS_PATH);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| http_err!(BAD_GATEWAY, "cannot create settings directory: {err}"))?;
    }
    let text = serde_json::to_vec_pretty(&settings)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &text)
        .map_err(|err| http_err!(BAD_GATEWAY, "cannot write settings: {err}"))?;
    std::fs::rename(&tmp, path)
        .map_err(|err| http_err!(BAD_GATEWAY, "cannot store settings: {err}"))?;
    Ok(serde_json::to_value(settings)?)
}

fn collect_vmids(value: &Value) -> HashSet<u64> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(vmid_of)
        .collect()
}

/// Lowest id at or above `start` that is not already a guest.
fn first_free(start: u64, used: &HashSet<u64>) -> Result<u64, Error> {
    let mut candidate = start.clamp(100, 999_999_999);
    while used.contains(&candidate) {
        if candidate == 999_999_999 {
            http_bail!(BAD_REQUEST, "no free VMID at or above the configured start");
        }
        candidate += 1;
    }
    Ok(candidate)
}

fn vmid_of(item: &Value) -> Option<u64> {
    let vmid = item.get("vmid")?;
    vmid.as_u64()
        .or_else(|| vmid.as_str().and_then(|text| text.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_free_skips_ids_already_in_use() {
        let used = HashSet::from([100, 101, 150]);
        assert_eq!(first_free(100, &used).unwrap(), 102);
        assert_eq!(first_free(200, &used).unwrap(), 200);
        assert_eq!(first_free(1, &used).unwrap(), 102);
    }
}
