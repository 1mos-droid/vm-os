//! Host-side `virtio-vsock` Wayland origin bridge (`ARCHITECTURE.md`, F12/guest seamless UI).
//!
//! Binds `AF_VSOCK` (`VMADDR_CID_ANY`, port `5000`), resolves connecting peer `svm_cid` against
//! `vmm-daemon`'s `/run/hyperos/vsock-cids.json` + live `VmSummary` list, and bridges valid guest
//! streams into Smithay's `DisplayHandle` with unspoofable `WindowOrigin::Vm` + `ClipboardPolicy`
//! attached to `HyperClientData`. Unknown or stopped CIDs fail closed (connection closed).

use crate::apps::ClipboardPolicy;
use crate::compositor::HyperClientData;
use crate::origin::WindowOrigin;
use crate::vmm_bridge::VmSummary;
use serde::Deserialize;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::wayland::compositor::CompositorClientState;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::thread;

/// Linux `AF_VSOCK` address family (`<linux/vm_sockets.h>`).
pub const AF_VSOCK: c_int = 40;
/// Linux `VMADDR_CID_ANY` wildcard bind address.
pub const VMADDR_CID_ANY: u32 = 0xFFFF_FFFF;
/// Default runtime registry maintained by `vmm-daemon` (`root:hyperos 0640`).
pub const DEFAULT_VSOCK_CID_MAP_PATH: &str = "/run/hyperos/vsock-cids.json";
/// Default host vsock port where guests connect for Wayland forwarding.
pub const DEFAULT_WAYLAND_VSOCK_PORT: u32 = 5000;

const SOCK_STREAM: c_int = 1;
const SOCK_NONBLOCK: c_int = 0o4000;
const SOCK_CLOEXEC: c_int = 0o2_000_000;
const POLLIN: i16 = 0x0001;
const POLLERR: i16 = 0x0008;
const POLLHUP: i16 = 0x0010;
const POLLNVAL: i16 = 0x0020;

#[repr(C)]
#[derive(Clone, Copy)]
struct SockAddrVm {
    svm_family: u16,
    svm_reserved1: u16,
    svm_port: u32,
    svm_cid: u32,
    svm_zero: [u8; 4],
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

extern "C" {
    fn socket(domain: c_int, ty: c_int, protocol: c_int) -> c_int;
    fn bind(sockfd: c_int, addr: *const SockAddrVm, addrlen: u32) -> c_int;
    fn listen(sockfd: c_int, backlog: c_int) -> c_int;
    fn accept4(sockfd: c_int, addr: *mut SockAddrVm, addrlen: *mut u32, flags: c_int) -> c_int;
    fn poll(fds: *mut PollFd, nfds: usize, timeout: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VsockCidMapFile {
    cids: HashMap<String, String>,
}

/// Strictly parse `/run/hyperos/vsock-cids.json`, keeping only valid guest CIDs (`>= 3`)
/// mapped to canonical lowercase UUID strings.
pub fn parse_vsock_cid_map(json: &str) -> Result<HashMap<u32, String>, String> {
    if json.len() > 65_536 {
        return Err("vsock-cids.json exceeds 64 KiB cap".to_string());
    }
    let parsed: VsockCidMapFile =
        serde_json::from_str(json).map_err(|e| format!("invalid vsock-cids.json: {e}"))?;
    let mut out = HashMap::with_capacity(parsed.cids.len());
    for (cid_str, vm_id) in parsed.cids {
        let cid: u32 = cid_str
            .parse()
            .map_err(|_| format!("invalid vsock CID key '{cid_str}'"))?;
        if cid < 3 {
            return Err(format!("invalid guest vsock CID {cid} (< 3)"));
        }
        if !is_canonical_uuid(&vm_id) {
            return Err(format!("invalid vm_id UUID '{vm_id}'"));
        }
        out.insert(cid, vm_id);
    }
    Ok(out)
}

fn is_canonical_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
    })
}

/// Read `/run/hyperos/vsock-cids.json`; returns an empty map on missing or invalid data
/// so unknown guest connections fail closed.
pub fn read_vsock_cid_map(path: &Path) -> HashMap<u32, String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|txt| parse_vsock_cid_map(&txt).ok())
        .unwrap_or_default()
}

/// Attribute a connecting guest vsock peer CID to its running VM's `WindowOrigin`.
pub fn resolve_peer_cid_origin(
    peer_cid: u32,
    cid_map: &HashMap<u32, String>,
    vms: &[VmSummary],
) -> Option<WindowOrigin> {
    if peer_cid < 3 {
        return None;
    }
    let vm_id = cid_map.get(&peer_cid)?;
    let vm = vms
        .iter()
        .find(|v| &v.vm_id == vm_id && v.state == "running")?;
    Some(WindowOrigin::Vm {
        vm_id: vm.vm_id.clone(),
        vm_name: vm.name.clone(),
        network_mode: vm.network_mode.clone(),
        disposable: vm.disposable,
    })
}

/// Non-blocking `AF_VSOCK` listener accepting Wayland client connections from running guests.
pub struct VsockWaylandListener {
    fd: OwnedFd,
    port: u32,
}

impl VsockWaylandListener {
    /// Bind an `AF_VSOCK` listener on `VMADDR_CID_ANY` and `DEFAULT_WAYLAND_VSOCK_PORT` (`5000`).
    pub fn bind_default() -> Result<Self, String> {
        Self::bind_port(DEFAULT_WAYLAND_VSOCK_PORT)
    }

    pub fn bind_port(port: u32) -> Result<Self, String> {
        // SAFETY: `socket` creates a standalone kernel socket FD with non-blocking and close-on-exec flags.
        let raw_fd = unsafe { socket(AF_VSOCK, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0) };
        if raw_fd < 0 {
            return Err(format!(
                "AF_VSOCK unavailable on host: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: `raw_fd` is newly opened and uniquely owned.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let addr = SockAddrVm {
            svm_family: AF_VSOCK as u16,
            svm_reserved1: 0,
            svm_port: port,
            svm_cid: VMADDR_CID_ANY,
            svm_zero: [0; 4],
        };
        // SAFETY: `addr` matches Linux `struct sockaddr_vm` size and layout.
        if unsafe {
            bind(
                fd.as_raw_fd(),
                &addr,
                std::mem::size_of::<SockAddrVm>() as u32,
            )
        } < 0
        {
            return Err(format!(
                "failed to bind AF_VSOCK port {port}: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: valid bound stream socket FD.
        if unsafe { listen(fd.as_raw_fd(), 16) } < 0 {
            return Err(format!(
                "failed to listen on AF_VSOCK port {port}: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self { fd, port })
    }

    pub fn port(&self) -> u32 {
        self.port
    }

    /// Accept the next pending vsock peer connection without blocking, returning `(fd, peer_cid)`.
    pub fn accept_pending(&self) -> Option<(OwnedFd, u32)> {
        let mut peer = SockAddrVm {
            svm_family: 0,
            svm_reserved1: 0,
            svm_port: 0,
            svm_cid: 0,
            svm_zero: [0; 4],
        };
        let mut len = std::mem::size_of::<SockAddrVm>() as u32;
        // SAFETY: valid listening FD and aligned output sockaddr buffer.
        let client_fd = unsafe { accept4(self.fd.as_raw_fd(), &mut peer, &mut len, SOCK_CLOEXEC) };
        if client_fd < 0 {
            return None;
        }
        // SAFETY: `client_fd` is newly accepted and uniquely owned.
        Some((unsafe { OwnedFd::from_raw_fd(client_fd) }, peer.svm_cid))
    }
}

/// Bridge an incoming guest FD (attributed to `peer_cid`) into Smithay's `DisplayHandle`
/// with an unspoofable `WindowOrigin::Vm` and its configured `ClipboardPolicy`.
/// Fails closed (closing `guest_fd`) when `peer_cid` does not match a running VM.
pub fn bridge_guest_fd(
    guest_fd: OwnedFd,
    peer_cid: u32,
    cid_map: &HashMap<u32, String>,
    vms: &[VmSummary],
    vm_policies: &HashMap<String, ClipboardPolicy>,
    dh: &mut DisplayHandle,
) -> Result<WindowOrigin, String> {
    let Some(origin) = resolve_peer_cid_origin(peer_cid, cid_map, vms) else {
        drop(guest_fd);
        return Err(format!(
            "rejected vsock Wayland connection from unauthorized/stopped CID {peer_cid}"
        ));
    };

    let clipboard_policy = match &origin {
        WindowOrigin::Vm { vm_id, .. } => vm_policies.get(vm_id).copied().unwrap_or_default(),
        WindowOrigin::Host => ClipboardPolicy::Bidirectional,
    };

    let (comp_stream, relay_stream) =
        UnixStream::pair().map_err(|e| format!("failed to allocate Wayland relay pair: {e}"))?;

    let client_data = Arc::new(HyperClientData {
        compositor_state: CompositorClientState::default(),
        origin_override: Some(origin.clone()),
        clipboard_policy,
    });

    dh.insert_client(comp_stream, client_data)
        .map_err(|e| format!("failed to insert vsock Wayland client: {e}"))?;

    spawn_fd_relay(guest_fd, relay_stream);
    Ok(origin)
}

/// Accept and bridge all pending guest Wayland connections queued on `listener`.
pub fn accept_pending_vsock_clients(
    listener: &VsockWaylandListener,
    cid_map_path: &Path,
    vms: &[VmSummary],
    vm_policies: &HashMap<String, ClipboardPolicy>,
    dh: &mut DisplayHandle,
) -> usize {
    let mut accepted = 0;
    while let Some((guest_fd, peer_cid)) = listener.accept_pending() {
        let cid_map = read_vsock_cid_map(cid_map_path);
        match bridge_guest_fd(guest_fd, peer_cid, &cid_map, vms, vm_policies, dh) {
            Ok(_) => accepted += 1,
            Err(err) => eprintln!("desktop-shell: {err}"),
        }
    }
    accepted
}

fn spawn_fd_relay(guest_fd: OwnedFd, relay_stream: UnixStream) {
    let _ = thread::Builder::new()
        .name("vsock-wl-relay".to_string())
        .spawn(move || {
            let g_fd = guest_fd.as_raw_fd();
            let r_fd = relay_stream.as_raw_fd();
            let mut buf = [0u8; 16_384];
            let mut fds = [
                PollFd {
                    fd: g_fd,
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: r_fd,
                    events: POLLIN,
                    revents: 0,
                },
            ];

            loop {
                fds[0].revents = 0;
                fds[1].revents = 0;
                // SAFETY: `fds` points to 2 valid initialized `PollFd` entries.
                let rc = unsafe { poll(fds.as_mut_ptr(), 2, -1) };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if (fds[0].revents & (POLLERR | POLLNVAL)) != 0
                    || (fds[1].revents & (POLLERR | POLLNVAL)) != 0
                {
                    break;
                }
                if (fds[0].revents & POLLIN) != 0 && !forward_chunk(g_fd, r_fd, &mut buf) {
                    break;
                }
                if (fds[1].revents & POLLIN) != 0 && !forward_chunk(r_fd, g_fd, &mut buf) {
                    break;
                }
                if ((fds[0].revents & POLLHUP) != 0 && (fds[0].revents & POLLIN) == 0)
                    || ((fds[1].revents & POLLHUP) != 0 && (fds[1].revents & POLLIN) == 0)
                {
                    break;
                }
            }
            drop(guest_fd);
            drop(relay_stream);
        });
}

fn forward_chunk(src: RawFd, dst: RawFd, buf: &mut [u8]) -> bool {
    // SAFETY: valid open FDs and stack slice buffer.
    let n = unsafe { read(src, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
    if n <= 0 {
        return false;
    }
    let mut written = 0usize;
    let total = n as usize;
    while written < total {
        // SAFETY: writing the remaining unread bytes to valid open `dst` FD.
        let w = unsafe {
            write(
                dst,
                buf[written..total].as_ptr().cast::<c_void>(),
                total - written,
            )
        };
        if w <= 0 {
            return false;
        }
        written += w as usize;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::HyperShellState;
    use std::io::Write;

    fn sample_vm(vm_id: &str, state: &str) -> VmSummary {
        VmSummary {
            vm_id: vm_id.to_string(),
            name: "Science Lab".to_string(),
            base_image_id: "science-lab-virtio".to_string(),
            vcpu_count: 2,
            ram_mib: 2048,
            balloon_target_mib: 2048,
            network_mode: "nat".to_string(),
            state: state.to_string(),
            disposable: false,
        }
    }

    #[test]
    fn parses_valid_vsock_cid_map_and_rejects_invalid() {
        let valid = r#"{"cids":{"3":"10000000-0000-4000-8000-000000000001"}}"#;
        let map = parse_vsock_cid_map(valid).unwrap();
        assert_eq!(
            map.get(&3).map(String::as_str),
            Some("10000000-0000-4000-8000-000000000001")
        );

        // Unknown field rejected
        assert!(parse_vsock_cid_map(r#"{"cids":{},"extra":1}"#).is_err());
        // Host CID (< 3) rejected
        assert!(
            parse_vsock_cid_map(r#"{"cids":{"2":"10000000-0000-4000-8000-000000000001"}}"#)
                .is_err()
        );
        // Invalid UUID rejected
        assert!(parse_vsock_cid_map(r#"{"cids":{"3":"not-a-uuid"}}"#).is_err());
    }

    #[test]
    fn resolves_only_running_vm_and_bridges_stream_with_origin() {
        let vm_id = "10000000-0000-4000-8000-000000000001";
        let mut cid_map = HashMap::new();
        cid_map.insert(3, vm_id.to_string());

        // Stopped VM must be rejected (fail closed)
        let stopped_vms = vec![sample_vm(vm_id, "stopped")];
        assert!(resolve_peer_cid_origin(3, &cid_map, &stopped_vms).is_none());

        let running_vms = vec![sample_vm(vm_id, "running")];
        let origin = resolve_peer_cid_origin(3, &cid_map, &running_vms).unwrap();
        assert_eq!(origin.space_key(), vm_id);

        // Unauthorized peer CID fails closed without inserting a client into Smithay
        let (mut display, _state) = HyperShellState::new(1280, 720).unwrap();
        let mut dh = display.handle();
        let (guest_bad, _) = UnixStream::pair().unwrap();
        let mut policies = HashMap::new();
        policies.insert(vm_id.to_string(), ClipboardPolicy::PasteOnly);

        let err = bridge_guest_fd(
            OwnedFd::from(guest_bad),
            99,
            &cid_map,
            &running_vms,
            &policies,
            &mut dh,
        )
        .unwrap_err();
        assert!(err.contains("99"));

        // Authorized peer CID attaches Wayland client with WindowOrigin::Vm + PasteOnly policy
        let (guest_peer, host_fd) = UnixStream::pair().unwrap();
        let attached = bridge_guest_fd(
            OwnedFd::from(host_fd),
            3,
            &cid_map,
            &running_vms,
            &policies,
            &mut dh,
        )
        .unwrap();
        assert_eq!(attached, origin);

        // The relay thread owns the host end: guest writes must be accepted without error
        // and hang-up must not panic the compositor.
        let mut guest_peer = guest_peer;
        assert!(guest_peer.write_all(&[0u8; 4]).is_ok());
        drop(guest_peer);
        assert!(display.flush_clients().is_ok());
    }
}
