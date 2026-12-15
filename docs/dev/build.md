# Building Proxmox Datacenter Manager

The core package is built on Debian, the same way the upstream project is packaged. A macOS
checkout can edit the tree, but it cannot run `make deb`: that target needs `dpkg` and the Proxmox
Rust packages listed in `debian/control`.

Do not bump `Cargo.toml` or `debian/changelog` for an extension. `debian/rules` refuses to build
when those two versions differ.

## Core and web UI

On a Debian trixie build host, with the package repositories that provide the `librust-proxmox-*`
and `librust-pve-api-types-*` development packages:

```bash
sudo apt build-dep .
make deb
```

`make deb` builds two results:

- `deb-api` copies `debian/`, `server/`, `services/`, `cli/`, `lib/`, `docs/`, `extensions/`,
  `Makefile` and `Cargo.toml` into a package directory and runs `dpkg-buildpackage -b -uc -us`.
  `extensions/` is copied only so the API crate can compile its path dependency. Extension pages
  are not installed by that package. That is intentional: an extension release must not change the
  core package version.
- `deb-ui` builds the web interface as its own package.

The resulting `.deb` files are left next to the source tree. Install the API package and the UI
package together; the API reports the UI version from the installed `ui-version` marker.

For a host that already runs PDM, follow [build-stand.md](build-stand.md) instead of installing
into an empty system. `scripts/build-stand-packages.sh` builds the same debs and packs them,
with `pdm-ext` and the vm-create page, into an archive that can update another installed host.

To work on the UI against an already running PDM, from `ui/`:

```bash
trunk serve --proxy-backend=https://<pdm-host>:8443/api2/ --proxy-insecure
```

## Extensions

Extensions are a separate Cargo workspace. Build and test them without the core package:

```bash
cargo test --manifest-path extensions/pdm-ext-abi/Cargo.toml
cargo test --manifest-path extensions/pdm-ext-manager/Cargo.toml
cargo build --manifest-path extensions/pdm-ext-cli/Cargo.toml --release
```

`vm-create` has no binary. Its page and manifest are installed as a directory:

```text
/usr/lib/pdm/extensions/vm-create/extension.toml
/usr/lib/pdm/extensions/vm-create/ui/index.html
```

Then, as root:

```bash
pdm-ext enable vm-create --root /usr/lib/pdm/extensions/vm-create
pdm-ext list
pdm-ext check
```

The API daemon reads the drop-in on the next `/ext` request. It does not need a core package
rebuild. The Extensions menu is visible with `System.Audit` or `Resource.Audit`. Opening the
create page requires `Resource.Audit`. Creating a VM additionally requires `Resource.Create` on
that remote, and starting it requires `Resource.PowerManagement` on the new guest.
