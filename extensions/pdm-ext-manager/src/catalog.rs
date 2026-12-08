//! Find packaged extensions and apply root-owned drop-ins on top of them.
//!
//! A drop-in can add a local extension or turn a packaged one off. It cannot change the privilege
//! the extension declared, and it is the only file the `pdm-ext` tool writes.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Error, bail};
use pdm_ext_abi::{
    CoreVersion, DropIn, ExtensionManifest, LoadedExtension, confine, relative_inside,
};

use crate::Paths;

/// Read every extension the paths can see. A broken manifest is reported in `error` instead of
/// failing the whole scan, so one bad drop-in cannot hide the others.
pub fn discover(paths: &Paths, core: CoreVersion) -> Vec<LoadedExtension> {
    let mut found = Vec::new();
    if let Ok(entries) = fs::read_dir(&paths.packaged_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            found.push(load_directory(&path, id, "packaged", core));
        }
    }

    if let Ok(entries) = fs::read_dir(&paths.dropin_dir) {
        let mut dropins: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        dropins.sort();
        for path in dropins {
            if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            apply_dropin(&mut found, &path, id, core);
        }
    }

    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

fn apply_dropin(found: &mut Vec<LoadedExtension>, path: &Path, id: &str, core: CoreVersion) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            push_broken(found, id, format!("drop-in {}: {err}", path.display()));
            return;
        }
    };
    let drop_in = match DropIn::parse(id, &text) {
        Ok(drop_in) => drop_in,
        Err(err) => {
            push_broken(found, id, format!("drop-in {}: {err}", path.display()));
            return;
        }
    };
    if let Some(root) = &drop_in.root {
        let mut loaded = load_directory(root, id, "drop-in", core);
        if let Some(enabled) = drop_in.enabled {
            loaded.enabled = enabled;
        }
        replace_or_push(found, loaded);
        return;
    }
    let Some(existing) = found.iter_mut().find(|ext| ext.id == id) else {
        push_broken(
            found,
            id,
            format!("drop-in {} does not name a root and no packaged extension has this id", path.display()),
        );
        return;
    };
    if let Some(enabled) = drop_in.enabled {
        existing.enabled = enabled;
    }
}

fn load_directory(root: &Path, id: &str, source: &str, core: CoreVersion) -> LoadedExtension {
    match load_directory_inner(root, id, source, core) {
        Ok(loaded) => loaded,
        Err(err) => broken(id, source, root, err.to_string()),
    }
}

fn load_directory_inner(
    root: &Path,
    id: &str,
    source: &str,
    core: CoreVersion,
) -> Result<LoadedExtension, Error> {
    let text = fs::read_to_string(root.join("extension.toml"))?;
    let manifest = ExtensionManifest::parse(&text)?;
    if manifest.id != id {
        bail!(
            "manifest id '{}' does not match directory name '{id}'",
            manifest.id
        );
    }
    let compatible = manifest.compatible_with(core)?;
    let command = match &manifest.command {
        Some(relative) => Some(confine(root, relative)?),
        None => {
            let default = format!("bin/{id}");
            if relative_inside(&default) && root.join(&default).is_file() {
                Some(confine(root, &default)?)
            } else {
                None
            }
        }
    };
    let ui_file = match &manifest.ui {
        Some(relative) => Some(confine(root, relative)?),
        None => None,
    };
    let mut error = None;
    if manifest.abi != pdm_ext_abi::ABI_VERSION {
        error = Some(format!(
            "abi {} is not supported (this manager speaks {})",
            manifest.abi,
            pdm_ext_abi::ABI_VERSION
        ));
    } else if !compatible {
        error = Some(format!(
            "not compatible with core {} ({})",
            format_version(core),
            manifest.pdm_compat
        ));
    }
    Ok(LoadedExtension {
        id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        enabled: manifest.enabled,
        access: manifest.access,
        ui: ui_file.is_some(),
        compatible: error.is_none(),
        source: source.to_string(),
        root: root.to_path_buf(),
        command,
        ui_file,
        bridge: manifest.bridge,
        error,
    })
}

fn broken(id: &str, source: &str, root: &Path, message: String) -> LoadedExtension {
    LoadedExtension {
        id: id.to_string(),
        name: id.to_string(),
        version: String::new(),
        enabled: false,
        access: String::new(),
        ui: false,
        compatible: false,
        source: source.to_string(),
        root: root.to_path_buf(),
        command: None,
        ui_file: None,
        bridge: Vec::new(),
        error: Some(message),
    }
}

fn push_broken(found: &mut Vec<LoadedExtension>, id: &str, message: String) {
    replace_or_push(found, broken(id, "drop-in", Path::new(""), message));
}

fn replace_or_push(found: &mut Vec<LoadedExtension>, loaded: LoadedExtension) {
    if let Some(existing) = found.iter_mut().find(|ext| ext.id == loaded.id) {
        *existing = loaded;
    } else {
        found.push(loaded);
    }
}

fn format_version(version: CoreVersion) -> String {
    format!("{}.{}.{}", version.major, version.minor, version.patch)
}

/// Write a drop-in that enables `id` from `root`. Refuses a root whose manifest does not match.
pub fn enable(paths: &Paths, id: &str, root: &Path, core: CoreVersion) -> Result<(), Error> {
    let loaded = load_directory_inner(root, id, "drop-in", core)?;
    if let Some(err) = &loaded.error {
        bail!("{err}");
    }
    let root = root.canonicalize()?;
    write_dropin(paths, id, Some(&root), true)?;
    Ok(())
}

/// Write a drop-in that disables `id`, keeping a previously recorded root.
pub fn disable(paths: &Paths, id: &str) -> Result<(), Error> {
    if !pdm_ext_abi::valid_id(id) {
        bail!("invalid extension id '{id}'");
    }
    let existing = read_dropin(paths, id)?;
    let root = existing.as_ref().and_then(|drop_in| drop_in.root.as_deref());
    write_dropin(paths, id, root, false)?;
    Ok(())
}

fn read_dropin(paths: &Paths, id: &str) -> Result<Option<DropIn>, Error> {
    let path = dropin_path(paths, id)?;
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)?;
    Ok(Some(DropIn::parse(id, &text)?))
}

fn write_dropin(
    paths: &Paths,
    id: &str,
    root: Option<&Path>,
    enabled: bool,
) -> Result<(), Error> {
    fs::create_dir_all(&paths.dropin_dir)?;
    let path = dropin_path(paths, id)?;
    let mut body = String::from(
        "# Written by pdm-ext. This does not change the core configuration.\n",
    );
    if let Some(root) = root {
        let text = root
            .to_str()
            .ok_or_else(|| anyhow::format_err!("root path is not utf-8"))?;
        body.push_str(&format!("root = \"{}\"\n", escape_toml(text)));
    }
    body.push_str(&format!("enabled = {enabled}\n"));
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, body)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

fn dropin_path(paths: &Paths, id: &str) -> Result<PathBuf, Error> {
    if !pdm_ext_abi::valid_id(id) {
        bail!("invalid extension id '{id}'");
    }
    Ok(paths.dropin_dir.join(format!("{id}.toml")))
}

fn escape_toml(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "pdm-ext-catalog-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn manifest(id: &str) -> String {
        format!(
            r#"
            id = "{id}"
            name = "Name"
            version = "0.1.0"
            abi = 1
            pdm_compat = ">=1.2,<1.3"
            access = "System.Audit"
            "#
        )
    }

    #[test]
    fn a_drop_in_disables_a_packaged_extension_without_replacing_it() {
        let root = scratch();
        let packaged = root.join("pkg/hello");
        fs::create_dir_all(&packaged).unwrap();
        fs::write(packaged.join("extension.toml"), manifest("hello")).unwrap();
        let dropin = root.join("dropins");
        fs::create_dir_all(&dropin).unwrap();
        fs::write(dropin.join("hello.toml"), "enabled = false\n").unwrap();
        let paths = Paths {
            packaged_root: root.join("pkg"),
            dropin_dir: dropin,
            socket_dir: root.join("run"),
        };
        let found = discover(&paths, CoreVersion::parse("1.2.1").unwrap());
        assert_eq!(found.len(), 1);
        assert!(!found[0].enabled);
        assert_eq!(found[0].source, "packaged");
        assert!(found[0].error.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn enable_refuses_a_directory_without_a_matching_manifest() {
        let root = scratch();
        let ext = root.join("ext");
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("extension.toml"), manifest("other")).unwrap();
        let paths = Paths {
            packaged_root: root.join("pkg"),
            dropin_dir: root.join("dropins"),
            socket_dir: root.join("run"),
        };
        assert!(enable(&paths, "hello", &ext, CoreVersion::parse("1.2.1").unwrap()).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
