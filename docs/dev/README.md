# Developer Documentation

Notes for developing Proxmox Datacenter Manager. The administrator documentation is the Sphinx
source in the parent `docs/` directory.

- [Feature scope](feature-scope.md): what belongs in the Datacenter Manager and what stays in the
  products it manages.
- [Permission system](pdm-permission-system.md): ACL paths and the privileges checked on them.
- [Fake remotes](fake-remotes.md): build with simulated remotes for testing without real ones.
- [Extensions](extensions.md): how an out-of-process extension is loaded without changing the core
  version.
- [create_vm API](../create-vm-api.rst): every call of the VM create module, with parameters and
  privileges.
- [Building](build.md): how to build the core packages and the extensions.
- [Build on an installed stand](build-stand.md): replace the packages of a running PDM and enable
  the VM create extension.
