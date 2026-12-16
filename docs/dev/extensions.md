# Extensions

Extensions add an API prefix and, optionally, a page. They do not replace a core handler, and they
are not part of the core package version. `Cargo.toml` still says `1.2.1`, and `debian/changelog`
is not updated for an extension release.

The core seam is the `/ext` API prefix and the Extensions menu entry. Everything else lives in
`extensions/`, which is excluded from the Cargo workspace so its crates keep their own versions.

## What an extension may do

- Serve its own API under `/api2/json/ext/<id>/api/...`. The const router forwards at most six
  path segments after `api`.
- Serve a static page from `ui`, shown in an iframe. Assets stay inside that directory.
- Require one existing privilege: `System.Audit`, `System.Modify`, `Resource.Audit` or
  `Resource.Modify`.

It may not receive the caller's cookie or CSRF token, and it is not given the privileged API
socket. A crashed or slow extension fails only its own prefix.

## Layout

A packaged extension is a directory under `/usr/lib/pdm/extensions/<id>/`:

```
extension.toml
bin/<id>
ui/index.html
```

`extension.toml` names the id, the ABI (`abi = 1`), a core range such as `>=1.2,<1.3`, and the
privilege. Paths are relative and must stay inside the directory.

Enablement is a root-owned drop-in, not a write from the `www-data` API daemon:

```
pdm-ext enable hello --root /usr/lib/pdm/extensions/hello
pdm-ext disable hello
pdm-ext list
pdm-ext check
```

`pdm-ext` writes only `/etc/proxmox-datacenter-manager/extensions.d/<id>.toml`. A drop-in may set
`root` and `enabled`. It cannot change the privilege or the command declared by the manifest.

The running core version checked against `pdm_compat` is `major.minor.patch`. Override it for a
local check with `PDM_EXT_CORE_VERSION`.

## Process

The API daemon starts the command with a cleared environment and `PDM_EXT_SOCKET` set to
`/run/proxmox-datacenter-manager/ext/<id>.sock`. The process speaks HTTP/1.1 on that socket, one
request per connection, and should send `Content-Length`. `GET /` or `GET /ping` is a reasonable
health check. See `extensions/examples/hello`.

The complete call reference is [create_vm API](../create-vm-api.rst).

`create_vm` is a page-only extension. It opts into the `pve-qemu-create` bridge, so the API daemon
creates the guest itself after checking `Resource.Create` on the target remote. The extension
process is not given the remote token. Passthrough (`hostpci`, `/dev/`) and restore (`archive`)
are rejected before the remote is contacted.

Build the sample and install it beside the core packages; do not add it to the core workspace:

```
cargo build --manifest-path extensions/pdm-ext-cli/Cargo.toml --release
cargo build --manifest-path extensions/examples/hello/Cargo.toml --release
```

Copy `extension.toml`, `ui/` and the `hello` binary to `bin/hello` in the extension directory, then
enable it. The menu entry appears for a user with `System.Audit` on `/system`.
