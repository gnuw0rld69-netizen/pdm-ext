//! Root-side tool for extension drop-ins.
//!
//! It writes only `/etc/proxmox-datacenter-manager/extensions.d`. The API daemon, which runs as
//! `www-data`, reads that directory and does not need to be able to change it.

use std::env;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Error, bail};
use pdm_ext_abi::CoreVersion;
use pdm_ext_manager::{Paths, discover, enable, disable};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "list".to_string());
    let paths = Paths::system();
    let core = core_version();
    match command.as_str() {
        "list" => list(&paths, core),
        "check" => check(&paths, core),
        "enable" => {
            let id = args.next().ok_or_else(|| anyhow::format_err!("usage: pdm-ext enable <id> --root <path>"))?;
            let flag = args.next();
            let root = args.next();
            match (flag.as_deref(), root) {
                (Some("--root"), Some(root)) => enable(&paths, &id, Path::new(&root), core),
                _ => bail!("usage: pdm-ext enable <id> --root <path>"),
            }
        }
        "disable" => {
            let id = args
                .next()
                .ok_or_else(|| anyhow::format_err!("usage: pdm-ext disable <id>"))?;
            disable(&paths, &id)
        }
        "help" | "-h" | "--help" => {
            println!(
                "usage:\n  pdm-ext list\n  pdm-ext check\n  pdm-ext enable <id> --root <path>\n  pdm-ext disable <id>"
            );
            Ok(())
        }
        other => bail!("unknown command '{other}'"),
    }
}

fn core_version() -> CoreVersion {
    // Overridable so a check against another core version does not require rebuilding this tool.
    let text = env::var("PDM_EXT_CORE_VERSION").unwrap_or_else(|_| "1.2.1".into());
    CoreVersion::parse(&text).unwrap_or_else(|err| {
        eprintln!("error: core version '{text}': {err}");
        std::process::exit(1);
    })
}

fn list(paths: &Paths, core: CoreVersion) -> Result<(), Error> {
    let found = discover(paths, core);
    if found.is_empty() {
        println!("no extensions");
        return Ok(());
    }
    for ext in found {
        let state = if let Some(err) = &ext.error {
            format!("error: {err}")
        } else if !ext.enabled {
            "disabled".to_string()
        } else {
            "enabled".to_string()
        };
        println!(
            "{}\t{}\t{}\t{}\t{}",
            ext.id, ext.version, ext.access, ext.source, state
        );
    }
    Ok(())
}

fn check(paths: &Paths, core: CoreVersion) -> Result<(), Error> {
    let found = discover(paths, core);
    let mut failed = false;
    for ext in &found {
        if ext.error.is_some() || (ext.enabled && !ext.compatible) {
            failed = true;
            println!(
                "{}: {}",
                ext.id,
                ext.error.as_deref().unwrap_or("incompatible")
            );
        }
    }
    if failed {
        bail!("one or more extensions cannot be loaded");
    }
    println!("{} extension(s) ok", found.len());
    Ok(())
}
