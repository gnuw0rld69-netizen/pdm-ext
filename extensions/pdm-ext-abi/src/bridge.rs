//! Allowlist for the PVE QEMU create bridge.
//!
//! The bridge is not a raw proxy. A parameter that is not part of creating a virtual machine,
//! including host passthrough and restore, is rejected before any remote is contacted.

/// Manifest value that opts an extension into the create bridge.
pub const PVE_QEMU_CREATE: &str = "pve-qemu-create";

/// Bridges this ABI understands. A typo in the manifest is rejected at load time.
pub const KNOWN_BRIDGES: &[&str] = &[PVE_QEMU_CREATE];

const FIXED_CREATE_KEYS: &[&str] = &[
    "agent", "balloon", "bios", "boot", "bootdisk", "cicustom", "cipassword", "citype",
    "ciupgrade", "ciuser", "cores", "cpu", "cpulimit", "cpuunits", "description", "efidisk0",
    "keyboard", "kvm", "machine", "memory", "name", "nameserver", "numa", "onboot", "ostype",
    "protection", "scsihw", "searchdomain", "sockets", "sshkeys", "startup", "storage",
    "tablet", "tags", "tpmstate0", "vga", "vmid",
];

const FIXED_CLONE_KEYS: &[&str] = &[
    "description", "format", "full", "name", "newid", "snapname", "storage", "target",
];

/// Whether `key` may be sent to `POST /nodes/{node}/qemu`.
pub fn qemu_create_param_allowed(key: &str) -> bool {
    FIXED_CREATE_KEYS.contains(&key)
        || indexed(key, "scsi", 30)
        || indexed(key, "net", 31)
        || indexed(key, "virtio", 15)
        || indexed(key, "sata", 5)
        || indexed(key, "ide", 3)
        || indexed(key, "ipconfig", 15)
}

/// Whether `key` may be sent to `POST /nodes/{node}/qemu/{vmid}/clone`.
pub fn qemu_clone_param_allowed(key: &str) -> bool {
    FIXED_CLONE_KEYS.contains(&key)
}

/// A value safe to forward as one PVE parameter. Host devices and control characters are not.
pub fn qemu_param_value_allowed(key: &str, value: &str) -> bool {
    if value.is_empty()
        || value.len() > 4096
        || value.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if lower.contains("/dev/") || lower.contains("hostpci") {
        return false;
    }
    if is_drive_key(key) && (value.starts_with('/') || value.contains("..")) {
        return false;
    }
    true
}

fn is_drive_key(key: &str) -> bool {
    indexed(key, "scsi", 30)
        || indexed(key, "virtio", 15)
        || indexed(key, "sata", 5)
        || indexed(key, "ide", 3)
        || key == "efidisk0"
        || key == "tpmstate0"
}

fn indexed(key: &str, prefix: &str, max: u32) -> bool {
    let Some(rest) = key.strip_prefix(prefix) else {
        return false;
    };
    let Ok(index) = rest.parse::<u32>() else {
        return false;
    };
    rest.chars().all(|c| c.is_ascii_digit()) && index <= max
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_accepts_a_normal_disk_and_rejects_passthrough() {
        assert!(qemu_create_param_allowed("scsi0"));
        assert!(qemu_create_param_allowed("net0"));
        assert!(qemu_create_param_allowed("ipconfig0"));
        assert!(!qemu_create_param_allowed("hostpci0"));
        assert!(!qemu_create_param_allowed("archive"));
        assert!(!qemu_create_param_allowed("args"));
        assert!(qemu_param_value_allowed("scsi0", "local-lvm:32"));
        assert!(qemu_param_value_allowed(
            "ide2",
            "local:iso/debian.iso,media=cdrom"
        ));
        assert!(!qemu_param_value_allowed("scsi0", "/dev/disk/by-id/abc"));
        assert!(!qemu_param_value_allowed("name", "bad\nname"));
    }

    #[test]
    fn clone_is_a_smaller_set() {
        assert!(qemu_clone_param_allowed("newid"));
        assert!(qemu_clone_param_allowed("full"));
        assert!(!qemu_clone_param_allowed("scsi0"));
    }
}
