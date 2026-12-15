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
use pdm_api_types::{PRIV_RESOURCE_AUDIT, PRIV_RESOURCE_MODIFY, PRIV_SYS_AUDIT, PRIV_SYS_MODIFY};
use pdm_ext_abi::{MAX_REQUEST_BODY, forwarded_header, header_value_safe};
use pdm_ext_manager::{ExtError, LoadedExtension, Paths, ProxyRequest, Supervisor};
use proxmox_http::Body;
use proxmox_router::{
    ApiFuture, ApiHandler, ApiMethod, ApiResponseFuture, Permission, Router, RpcEnvironment,
    http_bail, http_err,
};
use proxmox_schema::{ObjectSchema, Schema, StringSchema};
use serde_json::{Value, json};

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

const ITEM_SUBDIRS: proxmox_router::SubdirMap = &[
    ("api", &API_PROXY),
    ("ui", &UI_ROUTER),
];

const ITEM_ROUTER: Router = Router::new()
    .get(&API_METHOD_STATUS)
    .subdirs(ITEM_SUBDIRS);

pub const ROUTER: Router = Router::new()
    .get(&API_METHOD_LIST_EXTENSIONS)
    .match_all("id", &ITEM_ROUTER);
