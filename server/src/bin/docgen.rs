use anyhow::{Error, bail};
use serde_json::Value;

use proxmox_schema::ApiType;
use proxmox_schema::format::dump_enum_properties;
use proxmox_section_config::{dump_section_config, typed::ApiSectionDataEntry};

use pdm_api_types::PRIVILEGES;

use server::api;

fn get_args() -> (String, Vec<String>) {
    let mut args = std::env::args();
    let prefix = args.next().unwrap();
    let prefix = prefix.rsplit('/').next().unwrap().to_string(); // without path
    let args: Vec<String> = args.collect();

    (prefix, args)
}

fn main() -> Result<(), Error> {
    let (_prefix, args) = get_args();

    if args.is_empty() {
        bail!("missing arguments");
    }

    for arg in args.iter() {
        let text = match arg.as_ref() {
            "apidata.js" => generate_api_tree(),
            "domains.cfg" => dump_section_config(&pdm_config::domains::CONFIG),
            //TODO: needs pub changes in proxmox-access-control
            //"user.cfg" => dump_section_config(&proxmox_access_control::user::CONFIG)
            "folders.cfg" => {
                dump_section_config(pdm_api_types::folders::FolderEntry::section_config())
            }
            "remotes.cfg" => dump_section_config(pdm_api_types::remotes::Remote::section_config()),
            "views.cfg" => {
                dump_section_config(pdm_api_types::views::ViewConfigEntry::section_config())
            }
            "config::acl::Role" => dump_enum_properties(&pdm_api_types::Role::API_SCHEMA)?,
            _ => bail!("docgen: got unknown type"),
        };
        println!("{}", text);
    }

    Ok(())
}

fn generate_api_tree() -> String {
    let mut tree = Vec::new();

    let mut data = proxmox_docgen::generate_api_tree(&api::ROUTER, ".", PRIVILEGES);
    present_create_vm(&mut data);
    data["path"] = "/".into();
    // hack: add invisible space to sort as first entry
    data["text"] = "&#x200b;Management API (HTTP)".into();
    tree.push(data);

    format!(
        "var apiSchema = {};",
        serde_json::to_string_pretty(&tree).unwrap()
    )
}

/// The viewer lists plugin calls under `/ext/create_vm/`. The `{a}`…`{f}` proxy and UI seams stay
/// reachable, but they are not part of the description.
fn present_create_vm(node: &mut Value) {
    if node.get("path").and_then(Value::as_str) == Some("/ext") {
        if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
            for child in children.iter_mut() {
                if child.get("text").and_then(Value::as_str) == Some("{id}") {
                    rewrite_plugin(child);
                }
            }
        }
    }
    if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
        for child in children {
            present_create_vm(child);
        }
    }
}

fn rewrite_plugin(node: &mut Value) {
    if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
        children.retain(|child| {
            let text = child.get("text").and_then(Value::as_str).unwrap_or("");
            text != "api" && text != "ui"
        });
    }
    rewrite_ext_paths(node);
}

fn rewrite_ext_paths(node: &mut Value) {
    if let Some(path) = node.get("path").and_then(Value::as_str) {
        if let Some(rest) = path.strip_prefix("/ext/{id}") {
            node["path"] = format!("/ext/create_vm{rest}").into();
        }
    }
    if node.get("text").and_then(Value::as_str) == Some("{id}") {
        node["text"] = "create_vm".into();
    }
    if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
        for child in children {
            rewrite_ext_paths(child);
        }
    }
}
