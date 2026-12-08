//! Allowlisted PVE QEMU create calls for an extension.
//!
//! The extension process never sees the remote token. The seam performs the call with the token
//! PDM already has, and only after the caller's privilege covers that remote. A privilege on one
//! existing guest does not allow creating a guest on the remote.

use std::collections::HashMap;

use anyhow::Error;
use http::{Response, StatusCode};
use pdm_api_types::{
    PRIV_RESOURCE_AUDIT, PRIV_RESOURCE_CREATE, PRIV_RESOURCE_POWER_MANAGEMENT,
};
use pdm_ext_abi::{
    PVE_QEMU_CREATE, qemu_clone_param_allowed, qemu_create_param_allowed, qemu_param_value_allowed,
};
use proxmox_client::HttpApiClient;
use proxmox_http::Body;
use proxmox_router::{RpcEnvironment, http_bail, http_err};
use serde_json::{Map, Value, json};

use crate::acl::Access;
use crate::api::pve::get_remote;
use crate::context::pdm_application;

/// Handle `/ext/{id}/api/bridge/...` when the extension opted into the create bridge.
pub async fn handle(
    rpcenv: &dyn RpcEnvironment,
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
    let access = Access::new(rpcenv, &pdm_application())?;
    let result = match (method, action) {
        ("GET", "nodes") => list_nodes(&access, &query_one(query, "remote")?).await?,
        ("GET", "nextid") => nextid(&access, &query_one(query, "remote")?).await?,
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

async fn list_nodes(access: &Access, remote: &str) -> Result<Value, Error> {
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(&remote, "/api2/extjs/nodes").await
}

async fn nextid(access: &Access, remote: &str) -> Result<Value, Error> {
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(&remote, "/api2/extjs/cluster/nextid").await
}

async fn storages(access: &Access, remote: &str, node: &str) -> Result<Value, Error> {
    let node = pve_name(node, "node")?;
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(
        &remote,
        &format!("/api2/extjs/nodes/{node}/storage?enabled=1"),
    )
    .await
}

async fn networks(access: &Access, remote: &str, node: &str) -> Result<Value, Error> {
    let node = pve_name(node, "node")?;
    let remote = pve_remote(access, remote, PRIV_RESOURCE_AUDIT)?;
    pve_get(
        &remote,
        &format!("/api2/extjs/nodes/{node}/network?type=any_bridge"),
    )
    .await
}

async fn content(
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

async fn create(access: &Access, body: &[u8]) -> Result<Value, Error> {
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

async fn clone_vm(access: &Access, body: &[u8]) -> Result<Value, Error> {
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

async fn start(access: &Access, body: &[u8]) -> Result<Value, Error> {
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
