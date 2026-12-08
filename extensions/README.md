# PDM extensions

Out-of-process extensions for Proxmox Datacenter Manager. These crates are not members of the root
workspace and do not share its package version.

| Crate | Role |
| --- | --- |
| `pdm-ext-abi` | Manifest schema, compatibility range, path rules. Version `0.1.0`, ABI `1`. |
| `pdm-ext-manager` | Discovery, process lifetime, HTTP proxy. |
| `pdm-ext-cli` | `pdm-ext` root tool: `list`, `check`, `enable`, `disable`. |
| `examples/hello` | Sample extension. |
| `vm-create` | Page-only QEMU create wizard. Uses the `pve-qemu-create` bridge; no binary. |

See [docs/dev/extensions.md](../docs/dev/extensions.md).

```
cargo test --manifest-path extensions/pdm-ext-abi/Cargo.toml
cargo test --manifest-path extensions/pdm-ext-manager/Cargo.toml
cargo build --manifest-path extensions/pdm-ext-cli/Cargo.toml
cargo build --manifest-path extensions/examples/hello/Cargo.toml
```
