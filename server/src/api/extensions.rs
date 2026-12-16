//! Seam for out-of-process extensions.
//!
//! The router only adds the `/ext` prefix. Discovery, process lifetime and the extension ABI live
//! in `pdm-ext-manager`, which is not part of the core workspace version. A failing extension is
//! reported on its own prefix and is never forwarded to the privileged API.

use std::sync::OnceLock;

use anyhow::Error;
use http::header;
use http::{Response, StatusCode};
use hyper::body::Incoming;
use pdm_api_types::remotes::REMOTE_ID_SCHEMA;
use pdm_api_types::{
    NODE_SCHEMA, PRIV_RESOURCE_AUDIT, PRIV_RESOURCE_CREATE, PRIV_RESOURCE_MODIFY,
    PRIV_RESOURCE_POWER_MANAGEMENT, PRIV_SYS_AUDIT, PRIV_SYS_MODIFY,
};
use pdm_ext_abi::{MAX_REQUEST_BODY, forwarded_header, header_value_safe};
use pdm_ext_manager::{ExtError, LoadedExtension, Paths, ProxyRequest, Supervisor};
use proxmox_http::Body;
use proxmox_router::{
    ApiFuture, ApiHandler, ApiMethod, ApiResponseFuture, Permission, Router, RpcEnvironment,
    SubdirMap, http_bail, http_err, list_subdirs_api_method,
};
use proxmox_schema::{ObjectSchema, Schema, StringSchema, api};
use proxmox_sortable_macro::sortable;
use serde_json::{Map, Value, json};

use crate::acl::{Access, auth_id};
use crate::context::pdm_application;

const ID_SCHEMA: Schema = StringSchema::new("Extension id.").schema();
const SEG_SCHEMA: Schema = StringSchema::new("One path segment under the extension prefix.").schema();

const LIST_SCHEMA: ObjectSchema = ObjectSchema::new("List installed extensions.", &[]);

const STATUS_SCHEMA: ObjectSchema = ObjectSchema::new(
    "Read one extension.",
    &[("id", false, &ID_SCHEMA)],
);

/// `id` plus up to six forwarded segments. The const router has no wildcard, so the depth is fixed.
/// Query arguments such as `remote` and `node` are read by the bridge from the URI. They are not
/// path properties, so the schema must allow them or every lookup is rejected before the handler.
const PATH_SCHEMA: ObjectSchema = ObjectSchema::new(
    "Path forwarded to an extension.",
    &[
        ("a", true, &SEG_SCHEMA),
        ("b", true, &SEG_SCHEMA),
        ("c", true, &SEG_SCHEMA),
        ("d", true, &SEG_SCHEMA),
        ("e", true, &SEG_SCHEMA),
        ("f", true, &SEG_SCHEMA),
        ("id", false, &ID_SCHEMA),
    ],
)
.additional_properties(true);

const API_METHOD_LIST_EXTENSIONS: ApiMethod = ApiMethod::new(
    &ApiHandler::Async(&list_extensions),
    &LIST_SCHEMA,
)
.access(
    Some("Any logged-in user. The handler still requires System.Audit or Resource.Audit."),
    &Permission::Anybody,
);

const API_METHOD_STATUS: ApiMethod = ApiMethod::new(
    &ApiHandler::Async(&status_extension),
    &STATUS_SCHEMA,
)
.access(
    Some("Any logged-in user. The handler still requires System.Audit or Resource.Audit."),
    &Permission::Anybody,
);

const API_METHOD_PROXY: ApiMethod = ApiMethod::new(
    &ApiHandler::AsyncHttp(&proxy_extension),
    &PATH_SCHEMA,
)
.access(
    Some("Any logged-in user may reach the seam. The extension's own privilege is checked again."),
    &Permission::Anybody,
);

const API_METHOD_UI: ApiMethod = ApiMethod::new(
    &ApiHandler::AsyncHttp(&serve_ui),
    &PATH_SCHEMA,
)
.access(
    Some("Any logged-in user may reach the seam. The extension's own privilege is checked again."),
    &Permission::Anybody,
);

fn list_extensions<'a>(
    _param: Value,
    _info: &'static ApiMethod,
    rpcenv: &'a mut dyn RpcEnvironment,
) -> ApiFuture<'a> {
    let allowed = may_see_extensions(rpcenv);
    Box::pin(async move {
        allowed?;
        let list = supervisor().statuses().await;
        Ok(serde_json::to_value(list)?)
    })
}

fn status_extension<'a>(
    param: Value,
    _info: &'static ApiMethod,
    rpcenv: &'a mut dyn RpcEnvironment,
) -> ApiFuture<'a> {
    let allowed = may_see_extensions(rpcenv);
    Box::pin(async move {
        allowed?;
        let id = required_id(&param)?;
        let list = supervisor().statuses().await;
        list.into_iter()
            .find(|ext| ext.id == id)
            .map(|ext| json!(ext))
            .ok_or_else(|| http_err!(NOT_FOUND, "no such extension '{id}'"))
    })
}

fn proxy_extension(
    parts: http::request::Parts,
    req_body: Incoming,
    param: Value,
    _info: &'static ApiMethod,
    rpcenv: Box<dyn RpcEnvironment>,
) -> ApiResponseFuture {
    Box::pin(async move {
        let id = required_id(&param)?;
        let ext = authorize(rpcenv.as_ref(), &id)?;
        let relative = relative_path(&param)?;
        // RpcEnvironment is not Sync. Take what the await needs before the first one, or the
        // handler future is not Send and the router refuses to compile it.
        let access = Access::new(rpcenv.as_ref(), &pdm_application())?;
        let caller = auth_id(rpcenv.as_ref()).ok().map(|id| id.to_string());
        let method = parts.method.as_str().to_string();
        let query = parts.uri.query().map(str::to_string);
        let headers = forwardable_headers(&parts);
        let body = read_limited(req_body).await?;
        if relative == "bridge" || relative.starts_with("bridge/") {
            return super::vm_bridge::handle(
                &access,
                &ext.bridge,
                &method,
                &relative,
                query.as_deref().unwrap_or(""),
                &body,
            )
            .await;
        }
        let path = if relative.is_empty() {
            "/".to_string()
        } else {
            format!("/{relative}")
        };
        let proxied = supervisor()
            .proxy(
                &ext,
                ProxyRequest {
                    method,
                    path,
                    query,
                    headers,
                    body,
                    auth_id: caller,
                    extension_id: ext.id.clone(),
                },
            )
            .await
            .map_err(map_ext)?;
        let status = StatusCode::from_u16(proxied.status).unwrap_or(StatusCode::BAD_GATEWAY);
        Ok(Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, proxied.content_type)
            .body(Body::from(proxied.body))
            .unwrap())
    })
}

fn serve_ui(
    _parts: http::request::Parts,
    _req_body: Incoming,
    param: Value,
    _info: &'static ApiMethod,
    rpcenv: Box<dyn RpcEnvironment>,
) -> ApiResponseFuture {
    Box::pin(async move {
        let id = required_id(&param)?;
        let ext = authorize(rpcenv.as_ref(), &id)?;
        let file = supervisor()
            .read_ui(&ext, &relative_path(&param)?)
            .map_err(map_ext)?;
        Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, file.content_type)
            .body(Body::from(file.body))
            .unwrap())
    })
}

fn may_see_extensions(rpcenv: &dyn RpcEnvironment) -> Result<(), Error> {
    let access = Access::new(rpcenv, &pdm_application())?;
    if access.check(&["system"], PRIV_SYS_AUDIT).is_ok()
        || access.any_below(&["resource"], PRIV_RESOURCE_AUDIT)?
    {
        return Ok(());
    }
    http_bail!(FORBIDDEN, "permission check failed")
}

fn authorize(rpcenv: &dyn RpcEnvironment, id: &str) -> Result<LoadedExtension, Error> {
    let ext = supervisor()
        .lookup(id)
        .ok_or_else(|| http_err!(NOT_FOUND, "no such extension '{id}'"))?;
    let access = Access::new(rpcenv, &pdm_application())?;
    if ext.access.is_empty() {
        access.check(&["system"], PRIV_SYS_AUDIT)?;
        http_bail!(
            CONFLICT,
            "{}",
            ext.error.as_deref().unwrap_or("extension is not usable")
        );
    }
    check_declared(&access, &ext.access)?;
    if let Some(err) = &ext.error {
        http_bail!(CONFLICT, "{err}");
    }
    if !ext.enabled {
        http_bail!(CONFLICT, "extension '{id}' is disabled");
    }
    Ok(ext)
}

fn check_declared(access: &Access, declared: &str) -> Result<(), Error> {
    match declared {
        "System.Audit" => access.check(&["system"], PRIV_SYS_AUDIT),
        "System.Modify" => access.check(&["system"], PRIV_SYS_MODIFY),
        "Resource.Audit" => {
            if access.any_below(&["resource"], PRIV_RESOURCE_AUDIT)? {
                Ok(())
            } else {
                http_bail!(FORBIDDEN, "permission check failed")
            }
        }
        "Resource.Modify" => {
            if access.any_below(&["resource"], PRIV_RESOURCE_MODIFY)? {
                Ok(())
            } else {
                http_bail!(FORBIDDEN, "permission check failed")
            }
        }
        _ => http_bail!(FORBIDDEN, "extension declares an unknown privilege"),
    }
}

fn required_id(param: &Value) -> Result<String, Error> {
    match param.get("id").and_then(Value::as_str) {
        Some(id) if pdm_ext_abi::valid_id(id) => Ok(id.to_string()),
        _ => http_bail!(BAD_REQUEST, "invalid extension id"),
    }
}

const SEGMENTS: &[&str] = &["a", "b", "c", "d", "e", "f"];

fn relative_path(param: &Value) -> Result<String, Error> {
    let mut parts = Vec::new();
    for key in SEGMENTS {
        match param.get(*key) {
            None => break,
            Some(Value::String(segment))
                if !segment.is_empty()
                    && segment != "."
                    && segment != ".."
                    && !segment.contains('/')
                    && !segment.contains('\\') =>
            {
                parts.push(segment.as_str());
            }
            _ => http_bail!(BAD_REQUEST, "invalid path segment"),
        }
    }
    Ok(parts.join("/"))
}

fn forwardable_headers(parts: &http::request::Parts) -> Vec<(String, String)> {
    parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            let name = name.as_str();
            if !forwarded_header(name) {
                return None;
            }
            let value = value.to_str().ok()?;
            header_value_safe(value).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

async fn read_limited(mut body: Incoming) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    while let Some(frame) = http_body_util::BodyExt::frame(&mut body).await {
        let frame = frame.map_err(|err| http_err!(BAD_REQUEST, "failed to read body: {err}"))?;
        let Some(data) = frame.data_ref() else {
            continue;
        };
        if buf.len().saturating_add(data.len()) > MAX_REQUEST_BODY {
            http_bail!(BAD_REQUEST, "request body too large");
        }
        buf.extend_from_slice(&data[..]);
    }
    Ok(buf)
}

fn map_ext(err: ExtError) -> Error {
    match err {
        ExtError::NotFound(message) => http_err!(NOT_FOUND, "{message}"),
        ExtError::Disabled(id) => http_err!(CONFLICT, "extension '{id}' is disabled"),
        ExtError::Rejected(message) => http_err!(BAD_REQUEST, "{message}"),
        ExtError::Unavailable { id, message } => {
            http_err!(BAD_GATEWAY, "extension '{id}' is unavailable: {message}")
        }
    }
}

fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| {
        Supervisor::new(
            Paths::system(),
            &format!(
                "{}.{}",
                pdm_buildcfg::PROXMOX_PKG_VERSION,
                pdm_buildcfg::PROXMOX_PKG_RELEASE
            ),
        )
        .expect("core version is major.minor.patch")
    })
}

fn use_bridge(rpcenv: &dyn RpcEnvironment, id: &str) -> Result<Access, Error> {
    let ext = authorize(rpcenv, id)?;
    if !ext.bridge.iter().any(|name| name == pdm_ext_abi::PVE_QEMU_CREATE) {
        http_bail!(FORBIDDEN, "this extension has no PVE create bridge");
    }
    Access::new(rpcenv, &pdm_application())
}

/// List PVE remotes this login may use for VM creation.
///
/// The extension process never receives the remote token. A remote is included when the caller has
/// `Resource.Audit` on it or on something below it.
#[api(
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
        },
    },
    returns: {
        type: Array,
        description: "PVE remotes visible to the caller. Each item has an `id`.",
        items: {
            type: Object,
            description: "One PVE remote.",
            properties: {},
            additional_properties: true,
        },
    },
    access: {
        permission: &Permission::Anybody,
        description: "Requires the extension privilege, Resource.Audit for create_vm.",
    },
)]
async fn bridge_remotes(id: String, rpcenv: &mut dyn RpcEnvironment) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    super::vm_bridge::list_pve_remotes(&access)
}

/// Read the global VM creation defaults.
#[api(
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
        },
    },
    returns: {
        type: Object,
        description: "Defaults shared by every user of this PDM.",
        properties: {},
        additional_properties: true,
    },
    access: {
        permission: &Permission::Anybody,
        description: "Requires the extension privilege, Resource.Audit for create_vm.",
    },
)]
async fn bridge_get_settings(id: String, rpcenv: &mut dyn RpcEnvironment) -> Result<Value, Error> {
    let _access = use_bridge(rpcenv, &id)?;
    Ok(super::vm_bridge::settings_value())
}

/// Store the global VM creation defaults.
#[api(
    protected: true,
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            vmid_start: {
                type: Integer,
                optional: true,
                minimum: 100,
                maximum: 999_999_999,
                description: "Lowest VMID the create page may suggest.",
            },
            disk_storage: {
                type: String,
                optional: true,
                description: "Default disk storage name, applied when that storage exists on the selected node.",
            },
            iso_storage: {
                type: String,
                optional: true,
                description: "Default ISO storage name.",
            },
            bridge: {
                type: String,
                optional: true,
                description: "Default network bridge name.",
            },
        },
    },
    access: {
        permission: &Permission::Anybody,
        description: "Requires Resource.Modify on a resource, or System.Modify.",
    },
)]
async fn bridge_put_settings(
    id: String,
    vmid_start: Option<u64>,
    disk_storage: Option<String>,
    iso_storage: Option<String>,
    bridge: Option<String>,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    let body = serde_json::to_vec(&json!({
        "vmid_start": vmid_start.unwrap_or(100),
        "disk_storage": disk_storage.unwrap_or_default(),
        "iso_storage": iso_storage.unwrap_or_default(),
        "bridge": bridge.unwrap_or_default(),
    }))?;
    super::vm_bridge::write_settings(&access, &body)
}

/// List nodes of a PVE remote.
#[api(
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
        },
    },
    returns: {
        type: Array,
        description: "Nodes reported by the remote. Each item has a `node` name.",
        items: {
            type: Object,
            description: "One PVE node.",
            properties: {},
            additional_properties: true,
        },
    },
    access: {
        permission: &Permission::Privilege(&["resource", "{remote}"], PRIV_RESOURCE_AUDIT, false),
        description: "Also requires the extension privilege.",
    },
)]
async fn bridge_nodes(
    id: String,
    remote: String,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    super::vm_bridge::list_nodes(&access, &remote).await
}

/// Suggest the next free VMID.
///
/// The suggestion is not below the configured start. Occupied ids on the cluster, and on `node`
/// when it is given, are skipped. PVE `nextid?vmid=` is not used: that parameter asserts one id
/// instead of searching upward.
#[api(
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
            node: {
                schema: NODE_SCHEMA,
                optional: true,
            },
        },
    },
    returns: {
        description: "Next free VMID, not below the configured start.",
        type: Integer,
    },
    access: {
        permission: &Permission::Privilege(&["resource", "{remote}"], PRIV_RESOURCE_AUDIT, false),
    },
)]
async fn bridge_nextid(
    id: String,
    remote: String,
    node: Option<String>,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    super::vm_bridge::nextid(&access, &remote, node.as_deref()).await
}

/// List storages on one node.
#[api(
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
            node: { schema: NODE_SCHEMA },
        },
    },
    returns: {
        type: Array,
        description: "Enabled storages. `content` says whether a storage holds images or ISOs.",
        items: {
            type: Object,
            description: "One storage.",
            properties: {},
            additional_properties: true,
        },
    },
    access: {
        permission: &Permission::Privilege(&["resource", "{remote}"], PRIV_RESOURCE_AUDIT, false),
    },
)]
async fn bridge_storages(
    id: String,
    remote: String,
    node: String,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    super::vm_bridge::storages(&access, &remote, &node).await
}

/// List network bridges on one node.
#[api(
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
            node: { schema: NODE_SCHEMA },
        },
    },
    returns: {
        type: Array,
        description: "Bridge interfaces. Each item has an `iface` name.",
        items: {
            type: Object,
            description: "One network interface.",
            properties: {},
            additional_properties: true,
        },
    },
    access: {
        permission: &Permission::Privilege(&["resource", "{remote}"], PRIV_RESOURCE_AUDIT, false),
    },
)]
async fn bridge_networks(
    id: String,
    remote: String,
    node: String,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    super::vm_bridge::networks(&access, &remote, &node).await
}

/// List ISO or template volumes on one storage.
#[api(
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
            node: { schema: NODE_SCHEMA },
            storage: {
                type: String,
                description: "Storage id on the node.",
            },
            content: {
                type: String,
                optional: true,
                description: "Volume kind: iso, vztmpl or import. Defaults to iso.",
            },
        },
    },
    returns: {
        type: Array,
        description: "Volumes. Use `volid`, for example `local:iso/image.iso`, as ide2.",
        items: {
            type: Object,
            description: "One storage volume.",
            properties: {},
            additional_properties: true,
        },
    },
    access: {
        permission: &Permission::Privilege(&["resource", "{remote}"], PRIV_RESOURCE_AUDIT, false),
    },
)]
async fn bridge_content(
    id: String,
    remote: String,
    node: String,
    storage: String,
    content: Option<String>,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    super::vm_bridge::content(
        &access,
        &remote,
        &node,
        &storage,
        content.as_deref().unwrap_or("iso"),
    )
    .await
}

/// Create a QEMU guest.
///
/// The remote token stays in PDM. Only allowlisted create parameters are forwarded. Host devices
/// and restore are rejected.
#[api(
    protected: true,
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
            node: { schema: NODE_SCHEMA },
            auto_vmid: {
                type: Boolean,
                optional: true,
                description: "Assign the next free VMID when vmid is omitted. The id is not below the configured start and is free on the cluster.",
            },
            params: {
                type: Object,
                optional: true,
                description: "Allowlisted QEMU parameters: vmid, name, memory, cores, scsi0, ide2, net0 and the other create keys. Omit vmid when auto_vmid is set. ide2 must be a volume id such as local:iso/image.iso,media=cdrom.",
                properties: {},
                additional_properties: true,
            },
        },
    },
    returns: {
        type: Object,
        description: "remote, node, vmid and the PVE UPID.",
        properties: {},
        additional_properties: true,
    },
    access: {
        permission: &Permission::Privilege(&["resource", "{remote}"], PRIV_RESOURCE_CREATE, false),
        description: "Also requires the extension privilege.",
    },
)]
async fn bridge_create(
    id: String,
    remote: String,
    node: String,
    auto_vmid: Option<bool>,
    params: Option<Value>,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    let mut params = object_params(params)?;
    if auto_vmid.unwrap_or(false) {
        super::vm_bridge::fill_free_vmid(&access, &remote, &node, &mut params, "vmid").await?;
    }
    let body = serde_json::to_vec(&json!({
        "remote": remote,
        "node": node,
        "params": params,
    }))?;
    super::vm_bridge::create(&access, &body).await
}

/// Clone a QEMU guest.
#[api(
    protected: true,
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
            node: { schema: NODE_SCHEMA },
            vmid: {
                type: Integer,
                minimum: 100,
                description: "Source guest id.",
            },
            auto_vmid: {
                type: Boolean,
                optional: true,
                description: "Assign the next free VMID as newid when newid is omitted.",
            },
            params: {
                type: Object,
                optional: true,
                description: "Allowlisted clone parameters, including newid, name, full and storage. Omit newid when auto_vmid is set.",
                properties: {},
                additional_properties: true,
            },
        },
    },
    returns: {
        type: Object,
        description: "remote, node, vmid and the PVE UPID.",
        properties: {},
        additional_properties: true,
    },
    access: {
        permission: &Permission::Privilege(&["resource", "{remote}"], PRIV_RESOURCE_CREATE, false),
    },
)]
async fn bridge_clone(
    id: String,
    remote: String,
    node: String,
    vmid: u64,
    auto_vmid: Option<bool>,
    params: Option<Value>,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    let mut params = object_params(params)?;
    if auto_vmid.unwrap_or(false) {
        super::vm_bridge::fill_free_vmid(&access, &remote, &node, &mut params, "newid").await?;
    }
    let body = serde_json::to_vec(&json!({
        "remote": remote,
        "node": node,
        "vmid": vmid,
        "params": params,
    }))?;
    super::vm_bridge::clone_vm(&access, &body).await
}

/// Start a guest after it has been created.
#[api(
    protected: true,
    input: {
        properties: {
            id: { schema: ID_SCHEMA },
            remote: { schema: REMOTE_ID_SCHEMA },
            node: { schema: NODE_SCHEMA },
            vmid: {
                type: Integer,
                minimum: 100,
                description: "Guest to start.",
            },
        },
    },
    returns: {
        type: Object,
        description: "remote, node, vmid and the PVE UPID.",
        properties: {},
        additional_properties: true,
    },
    access: {
        permission: &Permission::Privilege(
            &["resource", "{remote}", "guest", "{vmid}"],
            PRIV_RESOURCE_POWER_MANAGEMENT,
            false,
        ),
    },
)]
async fn bridge_start(
    id: String,
    remote: String,
    node: String,
    vmid: u64,
    rpcenv: &mut dyn RpcEnvironment,
) -> Result<Value, Error> {
    let access = use_bridge(rpcenv, &id)?;
    let body = serde_json::to_vec(&json!({
        "remote": remote,
        "node": node,
        "vmid": vmid,
    }))?;
    super::vm_bridge::start(&access, &body).await
}

fn object_params(params: Option<Value>) -> Result<Map<String, Value>, Error> {
    match params {
        Some(Value::Object(map)) => Ok(map),
        Some(_) => http_bail!(BAD_REQUEST, "params must be an object"),
        None => Ok(Map::new()),
    }
}

const API_LEAF: Router = Router::new()
    .get(&API_METHOD_PROXY)
    .post(&API_METHOD_PROXY)
    .put(&API_METHOD_PROXY)
    .delete(&API_METHOD_PROXY);

const API_5: Router = Router::new()
    .get(&API_METHOD_PROXY)
    .post(&API_METHOD_PROXY)
    .put(&API_METHOD_PROXY)
    .delete(&API_METHOD_PROXY)
    .match_all("f", &API_LEAF);

const API_4: Router = Router::new()
    .get(&API_METHOD_PROXY)
    .post(&API_METHOD_PROXY)
    .put(&API_METHOD_PROXY)
    .delete(&API_METHOD_PROXY)
    .match_all("e", &API_5);

const API_3: Router = Router::new()
    .get(&API_METHOD_PROXY)
    .post(&API_METHOD_PROXY)
    .put(&API_METHOD_PROXY)
    .delete(&API_METHOD_PROXY)
    .match_all("d", &API_4);

const API_2: Router = Router::new()
    .get(&API_METHOD_PROXY)
    .post(&API_METHOD_PROXY)
    .put(&API_METHOD_PROXY)
    .delete(&API_METHOD_PROXY)
    .match_all("c", &API_3);

const API_1: Router = Router::new()
    .get(&API_METHOD_PROXY)
    .post(&API_METHOD_PROXY)
    .put(&API_METHOD_PROXY)
    .delete(&API_METHOD_PROXY)
    .match_all("b", &API_2);

const API_PROXY: Router = Router::new()
    .get(&API_METHOD_PROXY)
    .post(&API_METHOD_PROXY)
    .put(&API_METHOD_PROXY)
    .delete(&API_METHOD_PROXY)
    .match_all("a", &API_1);

const UI_LEAF: Router = Router::new().get(&API_METHOD_UI);
const UI_5: Router = Router::new().get(&API_METHOD_UI).match_all("f", &UI_LEAF);
const UI_4: Router = Router::new().get(&API_METHOD_UI).match_all("e", &UI_5);
const UI_3: Router = Router::new().get(&API_METHOD_UI).match_all("d", &UI_4);
const UI_2: Router = Router::new().get(&API_METHOD_UI).match_all("c", &UI_3);
const UI_1: Router = Router::new().get(&API_METHOD_UI).match_all("b", &UI_2);
const UI_ROUTER: Router = Router::new().get(&API_METHOD_UI).match_all("a", &UI_1);

// Plugin calls are direct children, so the URL is `/ext/create_vm/<call>`. `api` and `ui` stay
// for the page and for other extensions, but docgen omits those catch-all trees.
#[sortable]
const ITEM_SUBDIRS: SubdirMap = &sorted!([
    ("api", &API_PROXY),
    ("clone", &Router::new().post(&API_METHOD_BRIDGE_CLONE)),
    ("content", &Router::new().get(&API_METHOD_BRIDGE_CONTENT)),
    ("create", &Router::new().post(&API_METHOD_BRIDGE_CREATE)),
    ("networks", &Router::new().get(&API_METHOD_BRIDGE_NETWORKS)),
    ("nextid", &Router::new().get(&API_METHOD_BRIDGE_NEXTID)),
    ("nodes", &Router::new().get(&API_METHOD_BRIDGE_NODES)),
    ("remotes", &Router::new().get(&API_METHOD_BRIDGE_REMOTES)),
    (
        "settings",
        &Router::new()
            .get(&API_METHOD_BRIDGE_GET_SETTINGS)
            .post(&API_METHOD_BRIDGE_PUT_SETTINGS)
    ),
    ("start", &Router::new().post(&API_METHOD_BRIDGE_START)),
    ("storages", &Router::new().get(&API_METHOD_BRIDGE_STORAGES)),
    ("ui", &UI_ROUTER),
]);

const ITEM_ROUTER: Router = Router::new()
    .get(&API_METHOD_STATUS)
    .subdirs(ITEM_SUBDIRS);

pub const ROUTER: Router = Router::new()
    .get(&API_METHOD_LIST_EXTENSIONS)
    .match_all("id", &ITEM_ROUTER);
