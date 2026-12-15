#!/bin/bash
# Build a transferable PDM update on an already installed Debian trixie stand.
#
# The result is a directory and a .tar.gz. Copy that archive to production and
# run the install.sh that is packed inside it. This script does not install
# the packages on the stand and does not open a connection to production.
#
# What production actually needs is not one deb. The API deb carries the
# /ext seam and the create bridge. The UI deb carries the Extensions page.
# The create_vm page and the pdm-ext tool stay outside those packages so an
# extension release does not bump the core version 1.2.1.
#
# Usage, as root, from a checkout of this repository:
#   ./scripts/build-stand-packages.sh
#   ./scripts/build-stand-packages.sh --skip-api     # UI and bundle only
#   ./scripts/build-stand-packages.sh --skip-ui      # API and bundle only
#   ./scripts/build-stand-packages.sh --bundle-only  # pack debs that are already built
#
# Do not bump debian/changelog or the Cargo.toml workspace version. debian/rules
# refuses to build when those two disagree.

set -euo pipefail

SRC="$(cd "$(dirname "$0")/.." && pwd)"
DIST="${DIST:-/root/pdm-update}"
SUITE="${SUITE:-trixie}"
DEVEL_LIST="/etc/apt/sources.list.d/proxmox-devel.sources"
KEYRING="/usr/share/keyrings/proxmox-archive-keyring.gpg"
API_PKG="proxmox-datacenter-manager"
UI_PKG="proxmox-datacenter-manager-ui"
SKIP_API=0
SKIP_UI=0
BUNDLE_ONLY=0

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-api) SKIP_API=1 ;;
        --skip-ui) SKIP_UI=1 ;;
        --bundle-only) BUNDLE_ONLY=1; SKIP_API=1; SKIP_UI=1 ;;
        -h|--help) usage ;;
        *) echo "unknown argument: $1" >&2; usage ;;
    esac
    shift
done

if [[ "$(id -u)" -ne 0 ]]; then
    echo "run as root on the stand" >&2
    exit 1
fi

if [[ ! -f /etc/debian_version ]]; then
    echo "this script builds Debian packages; it does not run on macOS" >&2
    exit 1
fi

cd "$SRC"
VERSION="$(dpkg-parsechangelog -S Version)"
API_DEB="${SRC}/${API_PKG}_${VERSION}_amd64.deb"
# make deb-ui moves the UI deb next to the source tree. make -C ui deb leaves it in ui/.
if [[ -f "${SRC}/${UI_PKG}_${VERSION}_amd64.deb" ]]; then
    UI_DEB="${SRC}/${UI_PKG}_${VERSION}_amd64.deb"
else
    UI_DEB="${SRC}/ui/${UI_PKG}_${VERSION}_amd64.deb"
fi
STAGE="${DIST}/pdm-update-${VERSION}"
ARCHIVE="${DIST}/pdm-update-${VERSION}.tar.gz"

log() {
    printf '\n== %s\n' "$*" >&2
}

# The API and the UI cannot share one rustc. Current Proxmox devel crates need
# a rustup stable that is newer than Debian's compiler. The UI wasm target is
# installed only for /usr/bin/rustc, by libstd-rust-dev-wasm32. Putting the
# rustup bin directory first makes proxmox-wasm-builder fail with
# "can't find crate for core".
ensure_api_toolchain() {
    TC_BIN="/root/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
    if [[ -x "${TC_BIN}/rustc" ]]; then
        return 0
    fi
    log "install rustup stable; system cargo is left in place"
    apt-get install -y curl ca-certificates
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs \
        | sh -s -- -y --default-toolchain stable --profile minimal
    # shellcheck disable=SC1091
    . /root/.cargo/env
    rustup default stable
    TC_BIN="$(dirname "$(rustup which rustc)")"
    if [[ ! -x "${TC_BIN}/rustc" ]]; then
        echo "rustup stable is not installed at ${TC_BIN}" >&2
        exit 1
    fi
}

ensure_swap() {
    # debian/rules of the UI package forces fat LTO and codegen-units=1.
    # On an 8 GB stand the existing 4 GB swap was not enough: rustc got SIGKILL.
    if [[ ! -f /swapfile ]]; then
        log "add an 8 GB swap file for the UI link"
        fallocate -l 8G /swapfile
        chmod 600 /swapfile
        mkswap /swapfile
    fi
    swapon /swapfile || true
    swapon --show
}

ensure_devel_repo() {
    # pdm-no-subscription ships built packages only. librust-proxmox-*-dev and
    # the UI crates (yew, pwt, proxmox-wasm-builder) come from Proxmox devel.
    if [[ ! -f "$KEYRING" ]]; then
        echo "missing ${KEYRING}; install proxmox-archive-keyring first" >&2
        exit 1
    fi
    if [[ ! -f "$DEVEL_LIST" ]]; then
        log "enable the Proxmox devel repository"
        cat > "$DEVEL_LIST" << EOF
Types: deb
URIs: http://download.proxmox.com/debian/devel
Suites: ${SUITE}
Components: main
Signed-By: ${KEYRING}
EOF
    fi
    apt-get update
}

install_build_deps() {
    log "install API build dependencies"
    apt-get install -y git build-essential dh-cargo lintian pkg-config libssl-dev
    apt-get build-dep -y "$SRC"

    # apt build-dep ui fails here: the stand has no deb-src lines. Ask dpkg
    # which binary -dev packages are missing and install those names. Version
    # constraints in the checkbuilddeps line are stripped; apt picks the
    # candidate from devel.
    log "install UI build dependencies"
    local missing
    missing="$(
        cd "$SRC/ui"
        dpkg-checkbuilddeps 2>&1 \
            | sed -n 's/.*Unmet build dependencies: //p' \
            | sed -E 's/ \([^)]*\)//g' \
            || true
    )"
    if [[ -n "$missing" ]]; then
        # shellcheck disable=SC2086
        apt-get install -y $missing
    fi
    (cd "$SRC/ui" && dpkg-checkbuilddeps)
}

build_api() {
    ensure_api_toolchain
    log "build API with $( "${TC_BIN}/rustc" --version )"
    # dpkg-buildpackage replaces CARGO_HOME. A rustup proxy in ~/.cargo/bin then
    # cannot see its toolchain, so PATH must contain the toolchain bin itself.
    # The deb is the make target. A previous package would otherwise be
    # treated as up to date even after the bridge sources changed.
    rm -f "$API_DEB"
    rm -rf "${SRC}/proxmox-datacenter-manager-${VERSION%%-*}"
    (
        export PATH="${TC_BIN}:${PATH}"
        export RUSTC="${TC_BIN}/rustc"
        hash -r
        make deb-api
    )
}

build_ui() {
    ensure_swap
    log "build UI with system rustc $(/usr/bin/rustc --version)"
    if ! /usr/bin/rustc --print target-list | grep -qx 'wasm32-unknown-unknown'; then
        echo "system rustc has no wasm32-unknown-unknown target; install libstd-rust-dev-wasm32" >&2
        exit 1
    fi
    # One job. Fat LTO of proxmox-yew-comp does not fit in 8 GB with -j4.
    (
        unset RUSTC
        export PATH="/usr/bin:${PATH}"
        export DEB_BUILD_OPTIONS="${DEB_BUILD_OPTIONS:-parallel=1}"
        hash -r
        make deb-ui
    )
}

build_pdm_ext() {
    log "build pdm-ext with system cargo"
    # A standalone cargo build does not inherit tokio features from the server
    # crate. pdm-ext-manager requests the sync feature itself; without it
    # tokio::sync::Mutex is private in the Debian tokio package.
    (
        unset RUSTC CARGO_HOME
        export PATH="/usr/bin:${PATH}"
        hash -r
        cargo build --manifest-path extensions/pdm-ext-cli/Cargo.toml --release
    )
    if [[ ! -x extensions/target/release/pdm-ext ]]; then
        echo "pdm-ext binary was not produced at extensions/target/release/pdm-ext" >&2
        exit 1
    fi
}

write_install_script() {
    # Packed next to the debs so production does not need this git checkout.
    cat > "${STAGE}/install.sh" << 'EOF'
#!/bin/bash
# Install a PDM update that was built on the stand.
#
# Run as root on the production host, from the unpacked bundle directory:
#   tar -xzf pdm-update-*.tar.gz
#   cd pdm-update-*
#   ./install.sh
#
# The debs have the same version as the packages already installed from the
# Proxmox repository. Without a hold, the next apt upgrade replaces the API
# binary and the create bridge disappears. This script does not use
# dpkg --force-* and does not edit remotes.cfg or the ACL.

set -euo pipefail

cd "$(dirname "$0")"

if [[ "$(id -u)" -ne 0 ]]; then
    echo "run as root on the production host" >&2
    exit 1
fi

API_DEB="$(echo proxmox-datacenter-manager_[0-9]*.deb)"
UI_DEB="$(echo proxmox-datacenter-manager-ui_[0-9]*.deb)"
if [[ ! -f "$API_DEB" || ! -f "$UI_DEB" || ! -x pdm-ext || ! -f create_vm/extension.toml ]]; then
    echo "bundle is incomplete; expected both debs, pdm-ext and create_vm/" >&2
    exit 1
fi

installed="$(dpkg-query -W -f '${Version}' proxmox-datacenter-manager 2>/dev/null || true)"
deb_version="$(dpkg-deb -f "$API_DEB" Version)"
if [[ -z "$installed" ]]; then
    echo "proxmox-datacenter-manager is not installed; this bundle updates an existing PDM host" >&2
    exit 1
fi
if [[ "$installed" != "$deb_version" ]]; then
    echo "refusing to replace ${installed} with ${deb_version}" >&2
    echo "this bundle is a same-version rebuild, not a version upgrade" >&2
    exit 1
fi

export DEBIAN_FRONTEND=noninteractive
apt-mark hold proxmox-datacenter-manager proxmox-datacenter-manager-ui
dpkg -i "$API_DEB" "$UI_DEB"
systemctl restart proxmox-datacenter-api proxmox-datacenter-privileged-api
systemctl is-active proxmox-datacenter-api proxmox-datacenter-privileged-api

install -m755 pdm-ext /usr/local/sbin/pdm-ext
pdm-ext disable vm-create || true
rm -rf /usr/lib/pdm/extensions/vm-create
install -dm755 /usr/lib/pdm/extensions/create_vm/ui
install -m644 create_vm/extension.toml /usr/lib/pdm/extensions/create_vm/extension.toml
install -m644 create_vm/ui/index.html /usr/lib/pdm/extensions/create_vm/ui/index.html
pdm-ext enable create_vm --root /usr/lib/pdm/extensions/create_vm
pdm-ext list
pdm-ext check

echo
echo "Installed. Reload the browser without cache; the old WASM stays cached."
echo "Extensions is visible with System.Audit or Resource.Audit."
echo "Creating a guest still requires Resource.Create on that remote."
echo "/api2/json/version without a ticket returns 401. That is not a down daemon."
EOF
    chmod 755 "${STAGE}/install.sh"
}

stage_bundle() {
    log "stage ${STAGE}"
    rm -rf "$STAGE"
    mkdir -p "${STAGE}/create_vm/ui"
    cp -a "$API_DEB" "$UI_DEB" "$STAGE/"
    cp -a extensions/target/release/pdm-ext "${STAGE}/pdm-ext"
    chmod 755 "${STAGE}/pdm-ext"
    cp -a extensions/create_vm/extension.toml "${STAGE}/create_vm/extension.toml"
    cp -a extensions/create_vm/ui/index.html "${STAGE}/create_vm/ui/index.html"
    write_install_script
    cat > "${STAGE}/README.txt" << EOF
PDM update bundle ${VERSION}
Built from $(git rev-parse HEAD) on $(hostname -f) at $(date -u +%Y-%m-%dT%H:%MZ).

Copy this directory, or ${ARCHIVE}, to the production host.
Unpack it and run ./install.sh as root. Do not install the dbgsym debs.
The install script holds proxmox-datacenter-manager and
proxmox-datacenter-manager-ui so a later apt upgrade cannot revert the bridge.
EOF
    (
        cd "$STAGE"
        sha256sum \
            "$(basename "$API_DEB")" \
            "$(basename "$UI_DEB")" \
            pdm-ext \
            create_vm/extension.toml \
            create_vm/ui/index.html \
            install.sh \
            > SHA256SUMS
    )
    tar -C "$DIST" -czf "$ARCHIVE" "$(basename "$STAGE")"
    log "bundle ready"
    echo "directory: ${STAGE}"
    echo "archive:   ${ARCHIVE}"
    echo "on production: tar -xzf $(basename "$ARCHIVE") && cd $(basename "$STAGE") && ./install.sh"
}

if [[ "$BUNDLE_ONLY" -eq 0 ]]; then
    ensure_devel_repo
    install_build_deps
fi
if [[ "$SKIP_API" -eq 0 ]]; then
    build_api
fi
if [[ "$SKIP_UI" -eq 0 ]]; then
    build_ui
fi
if [[ ! -f "$API_DEB" || ! -f "$UI_DEB" ]]; then
    echo "missing deb: ${API_DEB} or ${UI_DEB}" >&2
    echo "API deb is next to the source tree. UI deb is either there or in ui/, depending on make deb-ui versus make -C ui deb" >&2
    exit 1
fi
build_pdm_ext
stage_bundle
