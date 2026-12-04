//! HYP004 end to end: if a managed crosvm process runs as UID 0, the daemon
//! stops that Space and fails closed. Own process (monitor state is global).

use std::fs;
use std::path::Path;
use std::sync::Arc;
use vmm_daemon::hypervisor::MockHypervisor;
use vmm_daemon::manager::{HostResources, VmManager};
use vmm_daemon::network::MockNetworkController;
use vmm_daemon::rpc::{error_code, BaseImageManifest, CreateVmParams, NetworkMode, VmState};
use vmm_daemon::storage::{sha256_file, StorageManager};

fn seed_base_image(storage_root: &Path, image_id: &str) {
    let dir = storage_root.join("base-images").join(image_id);
    fs::create_dir_all(&dir).unwrap();
    let disk = dir.join("disk.raw");
    fs::write(&disk, b"base-disk").unwrap();
    let manifest = BaseImageManifest {
        image_id: image_id.to_string(),
        sha256: sha256_file(&disk).unwrap(),
        format: "raw".to_string(),
    };
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

fn params(name: &str, network_mode: NetworkMode) -> CreateVmParams {
    CreateVmParams {
        name: name.to_string(),
        base_image_id: "alpine".to_string(),
        vcpu_count: 1,
        ram_mib: 512,
        network_mode,
        disposable: false,
    }
}

#[tokio::test]
async fn root_uid_crosvm_stops_offending_space_and_fails_closed() {
    let base = std::env::temp_dir().join(format!("hyperos-hyp004-{}", uuid::Uuid::new_v4()));
    let storage_dir = base.join("storage");
    fs::create_dir_all(&storage_dir).unwrap();
    seed_base_image(&storage_dir, "alpine");

    let hypervisor = Arc::new(MockHypervisor::new());
    let manager = VmManager::new(
        StorageManager::new(&storage_dir, false).unwrap(),
        Arc::new(MockNetworkController::new()),
        hypervisor.clone(),
        base.join("run"),
        "/boot/bzImage",
        HostResources {
            mem_total_mib: 4096,
            online_cpus: 2,
        },
        true,
    )
    .unwrap();

    let vm1 = manager
        .create_vm(params("vault-1", NetworkMode::Isolated))
        .await
        .unwrap();
    let vm2 = manager
        .create_vm(params("vault-2", NetworkMode::Isolated))
        .await
        .unwrap();
    manager.start_vm(&vm1.vm_id).await.unwrap();
    manager.start_vm(&vm2.vm_id).await.unwrap();

    manager.check_invariants().await;
    assert!(manager
        .assurance_status()
        .monitors
        .iter()
        .all(|m| m.state == "ok"));

    // Simulate an out-of-band root-UID crosvm observation on vm1.
    hypervisor.tamper_root_uid(&vm1.vm_id);
    manager.check_invariants().await;

    let status = manager.assurance_status();
    let hyp004 = status.monitors.iter().find(|m| m.id == "HYP004").unwrap();
    assert_eq!(hyp004.state, "violated");
    assert!(status
        .monitors
        .iter()
        .filter(|m| m.id != "HYP004")
        .all(|m| m.state == "ok"));

    // The offending root-UID Space is stopped; the other Space stays running.
    let vms = manager.list_vms().await.unwrap().vms;
    let state = |id: &str| vms.iter().find(|v| v.vm_id == id).unwrap().state;
    assert_eq!(state(&vm1.vm_id), VmState::Stopped);
    assert_eq!(state(&vm2.vm_id), VmState::Running);

    // Fail closed: no new Spaces or starts until vmm-daemon restarts.
    let err = manager.start_vm(&vm1.vm_id).await.unwrap_err();
    assert_eq!(err.code, error_code::INVARIANT_VIOLATED);
    assert!(err.message.contains("HYP004"));

    let err = manager
        .create_vm(params("vault-3", NetworkMode::Isolated))
        .await
        .unwrap_err();
    assert_eq!(err.code, error_code::INVARIANT_VIOLATED);
    assert!(err.message.contains("HYP004"));

    // Read-only telemetry export & stop continue working after a violation.
    assert_eq!(
        manager.stop_vm(&vm2.vm_id).await.unwrap().state,
        VmState::Stopped
    );

    let _ = fs::remove_dir_all(&base);
}
