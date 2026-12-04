//! Control-socket peer authorization (`ARCHITECTURE.md`, socket authorization).
//!
//! UID 0 (or the configured UID in `--dry-run`) is always allowed. When the `hyperos`
//! group exists, any peer whose primary or supplementary groups include it is also
//! allowed; membership grants every method.

use std::fs;

/// Group whose members may use the control socket.
pub const CONTROL_GROUP: &str = "hyperos";

/// Group granting access to `/dev/kvm` for unprivileged per-VM `crosvm` children (A2).
pub const KVM_GROUP: &str = "kvm";

/// Base UID/GID for per-VM unprivileged `crosvm` execution (`ARCHITECTURE.md` A2: 61000..=61254).
pub const CROSVM_UID_BASE: u32 = 61_000;
/// Maximum inclusive UID/GID for per-VM unprivileged `crosvm` execution.
pub const CROSVM_UID_MAX: u32 = 61_254;

/// Look up the `kvm` group GID from `/etc/group`.
pub fn lookup_kvm_gid() -> Option<u32> {
    fs::read_to_string("/etc/group")
        .ok()
        .and_then(|text| lookup_group_gid(&text, KVM_GROUP))
}

/// Allocates unique per-VM UID/GID pairs from `61000..=61254` (never 0).
#[derive(Debug, Default)]
pub struct VmUidAllocator {
    used_slots: std::collections::HashSet<u8>,
}

impl VmUidAllocator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocate the lowest available UID/GID in `61000..=61254`. Returns `None` if exhausted.
    pub fn allocate(&mut self) -> Option<u32> {
        for slot in 0u8..=254 {
            if self.used_slots.insert(slot) {
                let uid = CROSVM_UID_BASE + u32::from(slot);
                debug_assert!(uid != 0 && (CROSVM_UID_BASE..=CROSVM_UID_MAX).contains(&uid));
                return Some(uid);
            }
        }
        None
    }

    /// Release a previously allocated UID/GID back to the pool.
    pub fn release(&mut self, uid: u32) {
        if (CROSVM_UID_BASE..=CROSVM_UID_MAX).contains(&uid) {
            let slot = (uid - CROSVM_UID_BASE) as u8;
            self.used_slots.remove(&slot);
        }
    }

    pub fn active_count(&self) -> usize {
        self.used_slots.len()
    }
}

/// Who may connect to the control socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerPolicy {
    pub uid: u32,
    pub gid: Option<u32>,
}

impl PeerPolicy {
    /// Allow exactly one UID and no group.
    pub fn uid_only(uid: u32) -> Self {
        Self { uid, gid: None }
    }

    /// Production policy: root, plus members of `hyperos` if that group exists.
    pub fn production() -> Self {
        let gid = fs::read_to_string("/etc/group")
            .ok()
            .and_then(|text| lookup_group_gid(&text, CONTROL_GROUP));
        Self { uid: 0, gid }
    }

    /// Decide whether a peer with these credentials may connect.
    pub fn allows(&self, uid: u32, gid: u32, supplementary: &[u32]) -> bool {
        if uid == self.uid {
            return true;
        }
        match self.gid {
            Some(g) => gid == g || supplementary.contains(&g),
            None => false,
        }
    }
}

/// Find `name`'s GID in `/etc/group` text (`name:password:gid:members`).
pub fn lookup_group_gid(group_file: &str, name: &str) -> Option<u32> {
    group_file.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != name {
            return None;
        }
        fields.next()?;
        fields.next()?.parse().ok()
    })
}

/// Parse the `Groups:` line of `/proc/<pid>/status` (supplementary GIDs).
pub fn parse_status_groups(status: &str) -> Vec<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Groups:"))
        .map(|rest| {
            rest.split_whitespace()
                .filter_map(|g| g.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Read a live process's supplementary groups; empty if the process is gone.
pub fn process_groups(pid: i32) -> Vec<u32> {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .map(|s| parse_status_groups(&s))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_group_and_parses_proc_groups() {
        let group = "root:x:0:\nkvm:x:78:\nhyperos:x:970:alice,bob\nhyperos2:x:971:\n";
        assert_eq!(lookup_group_gid(group, "hyperos"), Some(970));
        assert_eq!(lookup_group_gid(group, "kvm"), Some(78));
        assert_eq!(lookup_group_gid(group, "hyper"), None);
        assert_eq!(lookup_group_gid("hyperos:x:notanumber:\n", "hyperos"), None);

        let status =
            "Name:\tslint\nUid:\t1000\t1000\t1000\t1000\nGroups:\t10 970 1000 \nNgid:\t0\n";
        assert_eq!(parse_status_groups(status), vec![10, 970, 1000]);
        assert!(parse_status_groups("Groups:\t\n").is_empty());
        assert!(parse_status_groups("Name:\tx\n").is_empty());
    }

    #[test]
    fn allows_root_and_group_members_only() {
        let with_group = PeerPolicy {
            uid: 0,
            gid: Some(970),
        };
        assert!(with_group.allows(0, 0, &[]));
        assert!(with_group.allows(1000, 970, &[]));
        assert!(with_group.allows(1000, 1000, &[10, 970]));
        assert!(!with_group.allows(1000, 1000, &[10, 971]));

        let root_only = PeerPolicy::uid_only(0);
        assert!(root_only.allows(0, 0, &[]));
        assert!(!root_only.allows(1000, 970, &[970]));
    }

    #[test]
    fn vm_uid_allocator_uses_unprivileged_range_and_reclaims() {
        let mut alloc = VmUidAllocator::new();
        let mut seen = std::collections::HashSet::new();
        for expected in CROSVM_UID_BASE..=CROSVM_UID_MAX {
            let uid = alloc.allocate().expect("slot available");
            assert_eq!(uid, expected);
            assert_ne!(uid, 0);
            assert!(seen.insert(uid));
        }
        assert_eq!(alloc.active_count(), 255);
        assert_eq!(alloc.allocate(), None);

        alloc.release(61_010);
        assert_eq!(alloc.active_count(), 254);
        assert_eq!(alloc.allocate(), Some(61_010));
    }
}
