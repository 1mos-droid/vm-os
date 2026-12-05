#!/usr/bin/env python3
"""Unprivileged checks for guest admission and the release runner's safe path."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import patch

REPO = Path(__file__).resolve().parent.parent
import sys
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location('guest_import', REPO / 'scripts/import-guest-image.py')
admission = importlib.util.module_from_spec(spec)
spec.loader.exec_module(admission)


class ImageTools(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.source = self.root / 'guest'
        self.source.mkdir()
        self.base = self.root / 'base-images'
        self.payload = b'guest disk fixture\0' * 100
        (self.source / 'disk.raw').write_bytes(self.payload)
        self.manifest = {'image_id': 'alpine-test', 'format': 'raw',
                         'sha256': hashlib.sha256(self.payload).hexdigest()}
        self.write_manifest()

    def write_manifest(self):
        (self.source / 'manifest.json').write_text(json.dumps(self.manifest))

    def test_publish_verified_readonly_copy_without_overwrite(self):
        self.assertEqual(admission.import_into(self.source, self.base), 'alpine-test')
        target = self.base / 'alpine-test'
        self.assertEqual((target / 'disk.raw').read_bytes(), self.payload)
        self.assertEqual((target / 'disk.raw').stat().st_mode & 0o777, 0o444)
        self.assertEqual(json.loads((target / 'manifest.json').read_text()), self.manifest)
        with self.assertRaisesRegex(ValueError, 'already exists'):
            admission.import_into(self.source, self.base)

    def test_invalid_ids_and_schema(self):
        for image_id in ('../escape', '', 'a' * 65, 'é', 7):
            self.manifest['image_id'] = image_id
            self.write_manifest()
            with self.assertRaises(ValueError):
                admission.import_into(self.source, self.base)
        self.assertFalse(self.base.exists())

    def test_corruption_does_not_publish(self):
        (self.source / 'disk.raw').write_bytes(b'corrupt')
        with self.assertRaisesRegex(ValueError, 'checksum'):
            admission.import_into(self.source, self.base)
        self.assertFalse((self.base / 'alpine-test').exists())
        self.assertFalse(list(self.base.glob('.import-*')))

    def test_copy_failure_does_not_publish(self):
        with patch.object(admission.subprocess, 'run', side_effect=OSError('disk full')):
            with self.assertRaises(OSError):
                admission.import_into(self.source, self.base)
        self.assertFalse((self.base / 'alpine-test').exists())
        self.assertFalse(list(self.base.glob('.import-*')))

    def test_symlink_source_rejected(self):
        (self.source / 'disk.raw').unlink()
        (self.root / 'outside').write_bytes(self.payload)
        (self.source / 'disk.raw').symlink_to(self.root / 'outside')
        with self.assertRaises(OSError):
            admission.import_into(self.source, self.base)

    def test_symlink_destination_rejected(self):
        self.base.symlink_to(self.source, target_is_directory=True)
        with self.assertRaises(ValueError):
            admission.import_into(self.source, self.base)

    def test_copied_data_is_reverified(self):
        def corrupt_copy(args, **kwargs):
            Path(args[-1]).write_bytes(b'changed during copy')
        with patch.object(admission.subprocess, 'run', side_effect=corrupt_copy):
            with self.assertRaisesRegex(ValueError, 'copied disk checksum'):
                admission.import_into(self.source, self.base)
        self.assertFalse((self.base / 'alpine-test').exists())

    def test_loop_and_mount_cleanup_on_import_failure(self):
        image = self.root / 'host.img'
        image.touch()
        mountpoint = self.root / 'mount'
        mountpoint.mkdir()
        calls = []

        def output(args, **kwargs):
            if args[0] == 'losetup':
                return '' if '-j' in args else '/dev/loop-test\n'
            return 'HYPEROS_DATA\n' if 'LABEL' in args else 'btrfs\n'

        with patch.object(sys, 'argv', ['import', str(self.source), str(image)]), \
                patch.object(admission.os, 'geteuid', return_value=0), \
                patch.object(admission.tempfile, 'mkdtemp', return_value=str(mountpoint)), \
                patch.object(admission.subprocess, 'check_output', side_effect=output), \
                patch.object(admission.subprocess, 'run', side_effect=lambda args, **kw: calls.append(args)), \
                patch.object(admission, 'import_into', side_effect=ValueError('test failure')):
            with self.assertRaisesRegex(ValueError, 'test failure'):
                admission.main()
        self.assertEqual(calls[-2:], [['umount', str(mountpoint)], ['losetup', '-d', '/dev/loop-test']])
        self.assertFalse(mountpoint.exists())

    def test_release_dry_run_and_invalid_arguments(self):
        script = REPO / 'scripts/test-v1-release.sh'
        result = subprocess.run([script, '--dry-run'], capture_output=True, text=True, check=True)
        self.assertIn('input image remains unchanged', result.stdout)
        for arguments in (['--image'], ['--ram', 'bad'], ['--expand-gib', '0']):
            self.assertNotEqual(subprocess.run([script, *arguments], capture_output=True).returncode, 0)

    @unittest.skipUnless(shutil.which('jq'), 'jq is needed for the installed VM command')
    def test_vm_command_uses_current_rpc_and_reports_start_failure(self):
        bin_dir = self.root / 'bin'
        bin_dir.mkdir()
        socat = bin_dir / 'socat'
        socat.write_text('''#!/usr/bin/env python3
import json, os, sys
request = json.load(sys.stdin)
if request['method'] == 'create_vm':
    assert request['params'] == {'name':'alpine-test','base_image_id':'alpine-test',
        'vcpu_count':1,'ram_mib':512,'network_mode':'isolated','disposable':False}
    response = {'result': {'vm_id':'b6f51eed-8dc7-47f6-a8e7-81b6ae783a21'}}
else:
    assert request['method'] == 'start_vm'
    assert request['params']['vm_id'] == 'b6f51eed-8dc7-47f6-a8e7-81b6ae783a21'
    response = ({'error': {'code':-32005,'message':'launch failed'}}
        if os.environ.get('TEST_START_FAILURE') else {'result':{'state':'running'}})
print(json.dumps({'jsonrpc':'2.0','id':request['id'], **response}))
''')
        socat.chmod(0o755)
        env = dict(os.environ, PATH=str(bin_dir) + os.pathsep + os.environ['PATH'])
        command = REPO / 'kernel-buildroot/rootfs-overlay/usr/bin/hyperos-vm'
        result = subprocess.run([command, 'alpine-test'], env=env, capture_output=True, text=True, check=True)
        self.assertEqual(json.loads(result.stdout), {'state': 'running'})
        result = subprocess.run([command, 'alpine-test'], env=dict(env, TEST_START_FAILURE='1'),
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('launch failed', result.stderr)

    @unittest.skipUnless(shutil.which('jq'), 'jq is needed for the installed VM command')
    def test_vm_command_standalone_subcommands(self):
        bin_dir = self.root / 'bin-sub'
        bin_dir.mkdir()
        socat = bin_dir / 'socat'
        socat.write_text('''#!/usr/bin/env python3
import json, sys
req = json.load(sys.stdin)
m = req['method']
if m == 'list_vms':
    res = {'vms': []}
elif m == 'assurance_status':
    res = {'monitors': [{'id': 'HYP001', 'requirement': 'r', 'state': 'ok'}]}
elif m == 'export_telemetry':
    res = {'export_id': '9a4b2c1d-5e6f-4a7b-8c9d-0e1f2a3b4c5d', 'vm_id': req['params']['vm_id'],
           'created_at': '2026-11-23T00:00:00Z', 'bytes': 256, 'records': 5}
elif m == 'create_vm':
    assert req['params']['disposable'] is True
    assert req['params']['network_mode'] == 'nat'
    res = {'vm_id': 'b6f51eed-8dc7-47f6-a8e7-81b6ae783a21', 'state': 'stopped'}
else:
    res = {'ok': True}
print(json.dumps({'jsonrpc': '2.0', 'id': req['id'], 'result': res}))
''')
        socat.chmod(0o755)
        env = dict(os.environ, PATH=str(bin_dir) + os.pathsep + os.environ['PATH'])
        cmd = REPO / 'kernel-buildroot/rootfs-overlay/usr/bin/hyperos-vm'

        r = subprocess.run([cmd, 'list'], env=env, capture_output=True, text=True, check=True)
        self.assertEqual(json.loads(r.stdout), {'vms': []})

        r = subprocess.run([cmd, 'assurance'], env=env, capture_output=True, text=True, check=True)
        self.assertEqual(json.loads(r.stdout)['monitors'][0]['id'], 'HYP001')

        r = subprocess.run(
            [cmd, 'create', '--name', 'lab', '--image', 'alpine-test', '--net', 'nat', '--disposable'],
            env=env, capture_output=True, text=True, check=True,
        )
        self.assertEqual(json.loads(r.stdout)['state'], 'stopped')

        r = subprocess.run(
            [cmd, 'telemetry', 'b6f51eed-8dc7-47f6-a8e7-81b6ae783a21'],
            env=env, capture_output=True, text=True, check=True,
        )
        self.assertEqual(json.loads(r.stdout)['records'], 5)

    def test_verity_ab_installer_and_research_builders_dry_run(self):
        ab = subprocess.run([REPO / 'scripts/build-verity-ab.sh', '--dry-run'],
                            capture_output=True, text=True, check=True)
        self.assertIn('dm-verity', ab.stdout)

        inst = subprocess.run([REPO / 'scripts/install-hyperos.sh', '--target', '/dev/null', '--dry-run'],
                              capture_output=True, text=True, check=True)
        self.assertIn('HYPEROS_DATA', inst.stdout)

        sci = subprocess.run([REPO / 'guest-images/build-science-lab-guest.sh', '--dry-run'],
                             capture_output=True, text=True, check=True)
        self.assertIn('DISABLED', sci.stdout)
        self.assertNotIn('NASA OPEN SOURCE AGREEMENT', sci.stdout)

        sci_nosa = subprocess.run([REPO / 'guest-images/build-science-lab-guest.sh', '--with-nosa', '--dry-run'],
                                  capture_output=True, text=True, check=True)
        self.assertIn('NASA OPEN SOURCE AGREEMENT', sci_nosa.stdout)
        self.assertIn('ENABLED', sci_nosa.stdout)

        ana = subprocess.run([REPO / 'guest-images/build-analysis-guest.sh', '--dry-run'],
                             capture_output=True, text=True, check=True)
        self.assertIn('Open MCT', ana.stdout)
        self.assertIn('ro,nofail', ana.stdout)

    def test_app_manifest_validator_and_installer(self):
        installer = REPO / 'scripts/install-app-manifest.py'
        apps_dest = self.root / 'installed-apps'
        for sample_dir in sorted((REPO / 'guest-images/apps').iterdir()):
            if sample_dir.is_dir():
                r = subprocess.run([installer, str(sample_dir), '--dry-run'],
                                   capture_output=True, text=True, check=True)
                self.assertIn('VALID app-manifest:', r.stdout)

        # Install one sample app bundle cleanly and check permissions (0750 / 0640)
        sample = REPO / 'guest-images/apps/disposable-browser'
        subprocess.run(
            [installer, str(sample), '--apps-dir', str(apps_dest)],
            capture_output=True, text=True, check=True,
        )
        installed_manifest = apps_dest / 'disposable-browser/app-manifest.json'
        self.assertTrue(installed_manifest.is_file())
        self.assertEqual((apps_dest / 'disposable-browser').stat().st_mode & 0o777, 0o750)
        self.assertEqual(installed_manifest.stat().st_mode & 0o777, 0o640)

        # Unknown key or raw host path in shared_folders must fail closed
        bad_dir = self.root / 'bad-app'
        bad_dir.mkdir()
        doc = json.loads((sample / 'app-manifest.json').read_text())
        doc['app_id'] = 'bad-app'
        doc['shared_folders'] = ['/home/user/.ssh']
        (bad_dir / 'app-manifest.json').write_text(json.dumps(doc))
        bad = subprocess.run([installer, str(bad_dir), '--dry-run'], capture_output=True, text=True)
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn('shared_folders', bad.stderr)

    @unittest.skipUnless(shutil.which('openssl'), 'openssl is needed for Ed25519 signing tests')
    def test_signed_release_catalog_and_importer_verification(self):
        cat_tool = REPO / 'scripts/release-catalog.py'
        keys_dir = self.root / 'keys'
        subprocess.run([cat_tool, 'keygen', '--out-dir', str(keys_dir)],
                       capture_output=True, text=True, check=True)
        priv = keys_dir / 'release-priv.pem'
        pub = keys_dir / 'release-pub.pem'
        self.assertTrue(priv.is_file() and pub.is_file())
        self.assertEqual(priv.stat().st_mode & 0o777, 0o600)

        cat_path = self.root / 'release-catalog.json'
        subprocess.run(
            [
                cat_tool,
                'build',
                '--out', str(cat_path),
                '--seq', '3',
                '--guest-dir', str(self.source),
                '--apps-dir', str(REPO / 'guest-images/apps'),
                '--sign-key', str(priv),
            ],
            capture_output=True, text=True, check=True,
        )
        sig_path = self.root / 'release-catalog.json.sig'
        self.assertTrue(sig_path.is_file())

        # Valid verification + monotonic seq enforcement
        ok = subprocess.run(
            [cat_tool, 'verify', '--catalog', str(cat_path), '--pubkey', str(pub), '--min-seq', '3'],
            capture_output=True, text=True, check=True,
        )
        self.assertIn('VERIFIED catalog seq=3', ok.stdout)

        # Rollback seq must fail closed
        rollback = subprocess.run(
            [cat_tool, 'verify', '--catalog', str(cat_path), '--pubkey', str(pub), '--min-seq', '4'],
            capture_output=True, text=True,
        )
        self.assertNotEqual(rollback.returncode, 0)
        self.assertIn('rollback', rollback.stderr)

        # Tampered catalog must fail Ed25519 signature check
        saved = cat_path.read_text()
        cat_path.write_text(saved.replace('"catalog_seq": 3', '"catalog_seq": 99'))
        tampered = subprocess.run(
            [cat_tool, 'verify', '--catalog', str(cat_path), '--pubkey', str(pub)],
            capture_output=True, text=True,
        )
        self.assertNotEqual(tampered.returncode, 0)
        cat_path.write_text(saved)

        # install-app-manifest.py accepts matching signed app in catalog and rejects modified one
        installer = REPO / 'scripts/install-app-manifest.py'
        sample = REPO / 'guest-images/apps/disposable-browser'
        subprocess.run(
            [installer, str(sample), '--catalog', str(cat_path), '--pubkey', str(pub), '--dry-run'],
            capture_output=True, text=True, check=True,
        )
        modified_app = self.root / 'disposable-browser'
        modified_app.mkdir()
        app_doc = json.loads((sample / 'app-manifest.json').read_text())
        app_doc['version'] = '9.9.9'
        (modified_app / 'app-manifest.json').write_text(json.dumps(app_doc))
        bad_app = subprocess.run(
            [installer, str(modified_app), '--catalog', str(cat_path), '--pubkey', str(pub), '--dry-run'],
            capture_output=True, text=True,
        )
        self.assertNotEqual(bad_app.returncode, 0)
        self.assertIn('does not match signed catalog', bad_app.stderr)

        # import-guest-image catalog check accepts matching manifest and rejects mismatched sha256
        admission.verify_guest_against_catalog(self.manifest, cat_path, pub)
        mismatched = dict(self.manifest, sha256='0' * 64)
        with self.assertRaisesRegex(ValueError, 'does not match signed catalog'):
            admission.verify_guest_against_catalog(mismatched, cat_path, pub)

    @unittest.skipUnless(shutil.which('openssl') and shutil.which('jq'),
                         'openssl and jq are needed for hyperos-update bundle verification tests')
    def test_hyperos_update_signature_and_anti_rollback_policy(self):
        updater = REPO / 'kernel-buildroot/rootfs-overlay/usr/sbin/hyperos-update'
        ab = subprocess.run(
            [REPO / 'scripts/build-verity-ab.sh', '--dry-run', '--security-version', '5'],
            capture_output=True, text=True, check=True,
        )
        self.assertIn('security_version: 5', ab.stdout)
        self.assertIn('1024-byte grubenv', ab.stdout)

        bad_sv = subprocess.run(
            [REPO / 'scripts/build-verity-ab.sh', '--dry-run', '--security-version', '0'],
            capture_output=True, text=True,
        )
        self.assertNotEqual(bad_sv.returncode, 0)

        # Generate keypair and synthetic A/B update bundle
        keys_dir = self.root / 'upd-keys'
        subprocess.run([REPO / 'scripts/release-catalog.py', 'keygen', '--out-dir', str(keys_dir)],
                       capture_output=True, text=True, check=True)
        priv = keys_dir / 'release-priv.pem'
        pub = keys_dir / 'release-pub.pem'

        bundle = self.root / 'bundle'
        bundle.mkdir()
        root_bytes = b'verity-erofs-test-block' * 16
        kernel_bytes = b'bzImage-fixture'
        initrd_bytes = b'initramfs-fixture'
        (bundle / 'rootfs-verity.img').write_bytes(root_bytes)
        (bundle / 'bzImage').write_bytes(kernel_bytes)
        (bundle / 'initramfs.cpio.zst').write_bytes(initrd_bytes)

        manifest_obj = {
            'version': '0.3.0',
            'security_version': 4,
            'arch': 'x86_64',
            'root_image': {
                'file': 'rootfs-verity.img',
                'sha256': hashlib.sha256(root_bytes).hexdigest(),
                'size_bytes': len(root_bytes),
            },
            'verity': {
                'algorithm': 'sha256',
                'root_hash': 'a' * 64,
                'hash_offset': 4096,
            },
            'kernel': {
                'file': 'bzImage',
                'sha256': hashlib.sha256(kernel_bytes).hexdigest(),
            },
            'initramfs': {
                'file': 'initramfs.cpio.zst',
                'sha256': hashlib.sha256(initrd_bytes).hexdigest(),
            },
        }
        manifest_path = bundle / 'update-manifest.json'
        manifest_path.write_text(json.dumps(manifest_obj, indent=2) + '\n')

        raw_sig = self.root / 'sig.bin'
        subprocess.run(
            ['openssl', 'pkeyutl', '-sign', '-inkey', str(priv), '-rawin',
             '-in', str(manifest_path), '-out', str(raw_sig)],
            check=True,
        )
        b64_sig = subprocess.check_output(['openssl', 'base64', '-A', '-in', str(raw_sig)], text=True).strip()
        (bundle / 'update-manifest.json.sig').write_text(b64_sig + '\n')

        policy_ok = self.root / 'policy-ok.json'
        policy_ok.write_text(json.dumps({'schema_version': 1, 'min_security_version': 4}))
        ok = subprocess.run(
            [updater, 'verify-bundle', '--pubkey', str(pub), '--require-signature',
             '--policy-file', str(policy_ok), str(bundle)],
            capture_output=True, text=True, check=True,
        )
        self.assertIn('bundle verified', ok.stdout)

        # Downgrade against min_security_version=5 must fail closed
        policy_hi = self.root / 'policy-hi.json'
        policy_hi.write_text(json.dumps({'schema_version': 1, 'min_security_version': 5}))
        downgrade = subprocess.run(
            [updater, 'verify-bundle', '--pubkey', str(pub), '--require-signature',
             '--policy-file', str(policy_hi), str(bundle)],
            capture_output=True, text=True,
        )
        self.assertNotEqual(downgrade.returncode, 0)
        self.assertIn('anti-rollback violation', downgrade.stderr)

        # Tampered manifest must fail Ed25519 signature verification
        manifest_obj['version'] = '0.3.1'
        manifest_path.write_text(json.dumps(manifest_obj, indent=2) + '\n')
        tampered = subprocess.run(
            [updater, 'verify-bundle', '--pubkey', str(pub), '--require-signature',
             '--policy-file', str(policy_ok), str(bundle)],
            capture_output=True, text=True,
        )
        self.assertNotEqual(tampered.returncode, 0)
        self.assertIn('signature verification failed', tampered.stderr)

    @unittest.skipUnless(
        shutil.which('gcc') and shutil.which('openssl') and shutil.which('jq'),
        'gcc, openssl, and jq are needed for hyperos-tpm-nv and UKI verification tests',
    )
    def test_hyperos_tpm_nv_counter_and_uki_verification(self):
        # Verify UKI dry-run output in build-verity-ab.sh
        uki_plan = subprocess.run(
            [REPO / 'scripts/build-verity-ab.sh', '--dry-run', '--build-uki', '--security-version', '5'],
            capture_output=True, text=True, check=True,
        )
        self.assertIn('uki_build:        enabled', uki_plan.stdout)
        self.assertIn('hyperos-slot-a.efi', uki_plan.stdout)

        # Compile zero-dependency C99 hyperos-tpm-nv utility with strict warnings
        tpm_src = REPO / 'kernel-buildroot/package/hyperos-tpm-nv/src/hyperos-tpm-nv.c'
        tpm_bin = self.root / 'hyperos-tpm-nv'
        subprocess.run(
            ['gcc', '-std=c99', '-O2', '-Wall', '-Wextra', '-Werror', str(tpm_src), '-o', str(tpm_bin)],
            check=True,
        )

        # In-process mock TPM 2.0 TCG wire-protocol responder over AF_UNIX
        sock_path = self.root / 'mock-tpm.sock'
        state = {'defined': False, 'written': False, 'attrs': 0, 'index': 0, 'counter': 0}
        stop_evt = threading.Event()
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(sock_path))
        srv.listen(8)
        srv.settimeout(0.1)

        def handle_tpm_cmd(cmd: bytes) -> bytes:
            _tag, _size, cc = struct.unpack('>HII', cmd[:10])
            if cc == 0x00000169:  # TPM_CC_NV_READ_PUBLIC
                (idx,) = struct.unpack('>I', cmd[10:14])
                if not state['defined'] or state['index'] != idx:
                    return struct.pack('>HII', 0x8001, 10, 0x0000018B)  # TPM_RC_HANDLE
                attrs = state['attrs'] | ((1 << 29) if state['written'] else 0)
                # nv_pub layout: idx(4) nameAlg(2) attrs(4) policySize(2)=0 dataSize(2)=8 -> 14 bytes
                nv_pub = struct.pack('>IHIHH', idx, 0x000B, attrs, 0, 8)
                body = struct.pack('>H', len(nv_pub)) + nv_pub + struct.pack('>H', 0)
                return struct.pack('>HII', 0x8001, 10 + len(body), 0) + body
            if cc == 0x0000012A:  # TPM_CC_NV_DEFINE_SPACE
                if state['defined']:
                    return struct.pack('>HII', 0x8001, 10, 0x0000014C)  # TPM_RC_NV_DEFINED
                # header(10) + authHandle(4) + pwSession(13) + emptyAuth(2) + pubSize(2) = offset 31
                idx, _alg, attrs, _pol, _dsize = struct.unpack('>IHIHH', cmd[31:45])
                state['defined'] = True
                state['written'] = False
                state['index'] = idx
                state['attrs'] = attrs
                state['counter'] = 0
                return struct.pack('>HII', 0x8002, 10, 0)
            if cc == 0x00000134:  # TPM_CC_NV_INCREMENT
                (idx,) = struct.unpack('>I', cmd[14:18])
                if not state['defined'] or state['index'] != idx:
                    return struct.pack('>HII', 0x8001, 10, 0x0000018B)
                state['written'] = True
                state['counter'] += 1
                return struct.pack('>HII', 0x8002, 10, 0)
            if cc == 0x0000014E:  # TPM_CC_NV_READ
                (idx,) = struct.unpack('>I', cmd[14:18])
                if not state['defined'] or state['index'] != idx:
                    return struct.pack('>HII', 0x8001, 10, 0x0000018B)
                if not state['written']:
                    return struct.pack('>HII', 0x8001, 10, 0x0000014A)  # TPM_RC_NV_UNINITIALIZED
                payload = struct.pack('>IHQ', 10, 8, state['counter'])
                return struct.pack('>HII', 0x8002, 10 + len(payload), 0) + payload
            return struct.pack('>HII', 0x8001, 10, 0x00000143)  # TPM_RC_COMMAND_CODE

        def serve():
            while not stop_evt.is_set():
                try:
                    conn, _ = srv.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                with conn:
                    hdr = b''
                    while len(hdr) < 10:
                        chunk = conn.recv(10 - len(hdr))
                        if not chunk:
                            break
                        hdr += chunk
                    if len(hdr) < 10:
                        continue
                    _, cmd_size, _ = struct.unpack('>HII', hdr)
                    rest = b''
                    while len(rest) < cmd_size - 10:
                        chunk = conn.recv(cmd_size - 10 - len(rest))
                        if not chunk:
                            break
                        rest += chunk
                    conn.sendall(handle_tpm_cmd(hdr + rest))

        thr = threading.Thread(target=serve, daemon=True)
        thr.start()
        try:
            # 1. Probe undefined -> init-counter -> probe defined -> increment -> reject rollback & huge jump
            p0 = subprocess.run(
                [str(tpm_bin), 'probe', '--socket', str(sock_path)],
                capture_output=True, text=True, check=True,
            )
            self.assertIn('defined=no', p0.stdout)

            init1 = subprocess.run(
                [str(tpm_bin), 'init-counter', '--socket', str(sock_path)],
                capture_output=True, text=True, check=True,
            )
            self.assertEqual(init1.stdout.strip(), '1')

            p1 = subprocess.run(
                [str(tpm_bin), 'probe', '--socket', str(sock_path)],
                capture_output=True, text=True, check=True,
            )
            self.assertIn('defined=yes counter=yes written=yes size=8', p1.stdout)

            # Idempotent second init keeps counter=1
            init2 = subprocess.run(
                [str(tpm_bin), 'init-counter', '--socket', str(sock_path)],
                capture_output=True, text=True, check=True,
            )
            self.assertEqual(init2.stdout.strip(), '1')

            inc = subprocess.run(
                [str(tpm_bin), 'increment-counter', '--socket', str(sock_path), '--target', '5'],
                capture_output=True, text=True, check=True,
            )
            self.assertEqual(inc.stdout.strip(), '5')

            rd = subprocess.run(
                [str(tpm_bin), 'read-counter', '--socket', str(sock_path)],
                capture_output=True, text=True, check=True,
            )
            self.assertEqual(rd.stdout.strip(), '5')

            # Rollback refusal and excessive jump refusal
            rb = subprocess.run(
                [str(tpm_bin), 'increment-counter', '--socket', str(sock_path), '--target', '3'],
                capture_output=True, text=True,
            )
            self.assertNotEqual(rb.returncode, 0)
            jump = subprocess.run(
                [str(tpm_bin), 'increment-counter', '--socket', str(sock_path), '--target', '100'],
                capture_output=True, text=True,
            )
            self.assertNotEqual(jump.returncode, 0)

            # 2. Verify hyperos-update honors TPM NV counter=5 over disk policy=1, plus UKI digest check
            updater = REPO / 'kernel-buildroot/rootfs-overlay/usr/sbin/hyperos-update'
            bundle = self.root / 'uki-bundle'
            bundle.mkdir()
            root_bytes = b'erofs-verity-fixture' * 16
            kernel_bytes = b'bzImage-fixture'
            initrd_bytes = b'initramfs-fixture'
            uki_bytes = b'MZ-hyperos-slot-a-uki-fixture'
            (bundle / 'rootfs-verity.img').write_bytes(root_bytes)
            (bundle / 'bzImage').write_bytes(kernel_bytes)
            (bundle / 'initramfs.cpio.zst').write_bytes(initrd_bytes)
            (bundle / 'hyperos-slot-a.efi').write_bytes(uki_bytes)

            def write_manifest_sv(sv: int):
                doc = {
                    'version': f'0.{sv}.0',
                    'security_version': sv,
                    'arch': 'x86_64',
                    'root_image': {
                        'file': 'rootfs-verity.img',
                        'sha256': hashlib.sha256(root_bytes).hexdigest(),
                        'size_bytes': len(root_bytes),
                    },
                    'verity': {'algorithm': 'sha256', 'root_hash': 'b' * 64, 'hash_offset': 4096},
                    'kernel': {'file': 'bzImage', 'sha256': hashlib.sha256(kernel_bytes).hexdigest()},
                    'initramfs': {'file': 'initramfs.cpio.zst', 'sha256': hashlib.sha256(initrd_bytes).hexdigest()},
                    'uki': {'file': 'hyperos-slot-a.efi', 'sha256': hashlib.sha256(uki_bytes).hexdigest()},
                }
                (bundle / 'update-manifest.json').write_text(json.dumps(doc, indent=2) + '\n')

            policy_low = self.root / 'policy-low.json'
            policy_low.write_text(json.dumps({'schema_version': 1, 'min_security_version': 1}))
            env = dict(os.environ, HYPEROS_TPM_NV_BIN=str(tpm_bin), HYPEROS_TPM_NV_SOCKET=str(sock_path))

            # security_version=4 < hardware TPM NV counter=5 must be blocked even though disk policy=1
            write_manifest_sv(4)
            blocked = subprocess.run(
                [updater, 'verify-bundle', '--policy-file', str(policy_low), str(bundle)],
                capture_output=True, text=True, env=env,
            )
            self.assertNotEqual(blocked.returncode, 0)
            self.assertIn('anti-rollback violation', blocked.stderr)

            # security_version=5 == hardware TPM NV counter=5 passes with valid UKI
            write_manifest_sv(5)
            passed = subprocess.run(
                [updater, 'verify-bundle', '--policy-file', str(policy_low), str(bundle)],
                capture_output=True, text=True, env=env, check=True,
            )
            self.assertIn('bundle verified', passed.stdout)

            # Tampering with UKI binary fails digest verification
            (bundle / 'hyperos-slot-a.efi').write_bytes(b'TAMPERED-UKI')
            bad_uki = subprocess.run(
                [updater, 'verify-bundle', '--policy-file', str(policy_low), str(bundle)],
                capture_output=True, text=True, env=env,
            )
            self.assertNotEqual(bad_uki.returncode, 0)
            self.assertIn('UKI SHA-256 mismatch', bad_uki.stderr)
        finally:
            stop_evt.set()
            srv.close()
            thr.join(timeout=2)


if __name__ == '__main__':
    unittest.main()
