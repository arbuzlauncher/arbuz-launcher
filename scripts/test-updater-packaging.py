"""Offline Linux tests for the entry points used by the updater and release CI."""
import hashlib
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
HELPER = ROOT / 'src-tauri/src/update-appimage.sh'
PACKAGE = ROOT / 'scripts/linux-package-version.mjs'


def run(*args, **kwargs):
    return subprocess.run(list(map(str, args)), text=True, capture_output=True, timeout=30, **kwargs)


@unittest.skipUnless(sys.platform.startswith('linux') and shutil.which('sha256sum'), 'Linux helper')
class AppImageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='arbuz updater test ')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.target = self.root / 'current build.AppImage'
        self.setup = self.root / ('c' * 32) / 'Arbuz-Launcher-test-linux-x86_64.AppImage'
        self.setup.parent.mkdir()
        self.stage = self.root / 'stage'
        self.error = self.root / 'last-apply-error.txt'
        self.ran = self.root / 'ran'
        self.token = 'd' * 32
        self.ready = self.root / ('.ready-' + self.token)
        self.env = {**os.environ, 'ARBUZ_TEST_RESULT': str(self.ran), 'TEST_READY_ROOT': str(self.root),
                    'TEST_REAL_HOME': os.environ['HOME']}
        self.target.write_text('#!/bin/sh\nprintf old > "$ARBUZ_TEST_RESULT"\n')
        self.target.chmod(0o755)
        self.old = self.target.read_bytes()

    # Inert local fixtures, never a downloaded executable. The actual release
    # helper invokes the candidate twice, so test both startup contracts.
    GOOD_PROBE = ('if [ "${1:-}" = --appimage-update-probe ]; then\n'
                  '  [ "$HOME" != "$TEST_REAL_HOME" ] && [ "$ARBUZ_DATA_DIR" = "$HOME/arbuz" ] &&\n'
                  '  [ "$XDG_DATA_HOME" = "$HOME/data" ] && [ "$XDG_CONFIG_HOME" = "$HOME/config" ] &&\n'
                  '  [ "$XDG_CACHE_HOME" = "$HOME/cache" ] && [ "$XDG_STATE_HOME" = "$HOME/state" ] || exit 4\n'
                  '  echo ARBUZ_APPIMAGE_PROBE_READY_1; exit 0\nfi\n')

    def apply(self, script, *, bad_hash=False, asynchronous=False, probe=GOOD_PROBE, journal=None):
        self.setup.write_text(script.replace('#!/bin/sh\n', '#!/bin/sh\n' + probe, 1))
        # The previous launcher was a real process that already exited.
        previous = subprocess.Popen(['true'])
        previous.wait()
        digest = '0' * 64 if bad_hash else hashlib.sha256(self.setup.read_bytes()).hexdigest()
        arguments = (previous.pid, self.setup, self.target, digest, self.stage, self.error, self.token)
        wrapper = []
        if journal is not None:
            journal.write_text('fixture journal')
            wrapper = ['flock', '--shared', '--no-fork', '--', journal]
        arguments += (journal or '',)
        prepared = run(*wrapper, 'sh', HELPER, 'prepare', *arguments, env=self.env)
        if prepared.returncode != 0:
            return prepared
        target_stamp = prepared.stdout.rstrip('\n')
        self.assertTrue(target_stamp and '\n' not in target_stamp)
        command = list(map(str, [*wrapper, 'sh', HELPER, 'apply', *arguments, target_stamp]))
        if asynchronous:
            child = subprocess.Popen(command, env=self.env, stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL, start_new_session=True)
            self.addCleanup(self.kill_group, child)
            return child
        return run(*command, env=self.env)

    @staticmethod
    def kill_group(child):
        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        child.wait(timeout=3)

    def wait_for_path(self, marker):
        for _ in range(250):
            if marker.exists():
                return
            time.sleep(.02)
        self.fail('expected helper boundary: ' + str(marker))

    def waited_for(self, marker):
        for _ in range(100):
            if self.ran.is_file() and self.ran.read_text() == marker:
                return
            time.sleep(.02)
        self.fail('expected a launcher restart: ' + marker)

    def test_success_restarts_and_cleans_only_download(self):
        self.error.write_text('a prior error')
        result = self.apply('#!/bin/sh\nprintf new > "$ARBUZ_TEST_RESULT"\n'
                            'printf %s "$ARBUZ_UPDATE_CONFIRM" > "$TEST_READY_ROOT/.ready-$ARBUZ_UPDATE_CONFIRM"\n'
                            'exec sleep 3\n')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.waited_for('new')
        self.assertTrue(self.target.is_file() and os.access(self.target, os.X_OK))
        self.assertFalse(any(f.exists() for f in (self.error, self.setup.parent, self.stage, self.root/'stage.old')))

    def check_replacement_while_waiting_for_real_readiness(self, *, inplace):
        started = self.root/'candidate-started'
        resume = self.root/'continue-candidate'
        self.env.update(TEST_STARTED=str(started), TEST_CONTINUE=str(resume))
        child = self.apply('#!/bin/sh\n'
                           ': > "$TEST_STARTED"\n'
                           'for attempt in $(seq 1 240); do [ -f "$TEST_CONTINUE" ] && break; sleep .025; done\n'
                           '[ -f "$TEST_CONTINUE" ] || exit 3\n'
                           'printf %s "$ARBUZ_UPDATE_CONFIRM" > "$TEST_READY_ROOT/.ready-$ARBUZ_UPDATE_CONFIRM"\n'
                           'exec sleep 4\n', asynchronous=True)
        self.wait_for_path(started)
        before = self.target.stat()
        manual = self.old.replace(b'printf old', b'printf new')
        self.assertNotEqual(manual, self.old)
        if inplace:
            self.target.write_bytes(manual)
            self.assertEqual(self.target.stat().st_ino, before.st_ino)
            self.assertEqual(self.target.stat().st_size, before.st_size)
            # A copy program can restore mtime; ctime still records the write.
            os.utime(self.target, ns=(before.st_atime_ns, before.st_mtime_ns))
        else:
            separate = self.root/'manual build'
            separate.write_bytes(manual)
            separate.chmod(0o755)
            separate.replace(self.target)
            self.assertNotEqual(self.target.stat().st_ino, before.st_ino)
        resume.touch()
        self.assertNotEqual(child.wait(timeout=12), 0)
        self.assertEqual(self.target.read_bytes(), manual)
        self.assertIn('launch path changed', self.error.read_text())
        self.assertFalse(any(f.exists() for f in (self.stage, self.ready, self.setup, self.ran)))

    def test_manual_replacement_of_appimage_is_not_overwritten(self):
        self.check_replacement_while_waiting_for_real_readiness(inplace=False)

    def test_same_size_edit_of_appimage_is_not_overwritten(self):
        self.check_replacement_while_waiting_for_real_readiness(inplace=True)

    def test_checksum_error_is_detected_before_exit(self):
        result = self.apply('#!/bin/sh\nexit 0\n', bad_hash=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.target.read_bytes(), self.old)
        self.assertIn('checksum', result.stderr)
        self.assertFalse(self.ran.exists())
        self.assertFalse(self.stage.exists())

    def test_failed_first_start_keeps_previous_binary_and_records_reason(self):
        result = self.apply('#!/bin/sh\nexit 1\n')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.target.read_bytes(), self.old)
        self.assertIn('previous version was kept', self.error.read_text())
        self.waited_for('old')

    def test_start_then_exit_three_seconds_later_before_readiness_keeps_old(self):
        result = self.apply('#!/bin/sh\nsleep 3\nexit 1\n')
        self.assertNotEqual(result.returncode, 0)
        self.waited_for('old')
        self.assertEqual(self.target.read_bytes(), self.old)
        self.assertIn('previous version was kept', self.error.read_text())
        self.assertFalse(self.ready.exists())

    def test_does_not_depend_on_storage_hardlinks(self):
        bindir = self.root / 'bin'
        bindir.mkdir()
        (bindir / 'ln').write_text('#!/bin/sh\nexit 1\n')
        (bindir / 'ln').chmod(0o755)
        self.env['PATH'] = str(bindir) + ':' + self.env['PATH']
        result = self.apply('#!/bin/sh\nsleep 1\nexit 1\n')
        self.assertNotEqual(result.returncode, 0)
        self.waited_for('old')
        self.assertEqual(self.target.read_bytes(), self.old)
        self.assertIn('previous version was kept', self.error.read_text())

    def test_probe_must_prove_readiness_not_just_exit_zero(self):
        result = self.apply('#!/bin/sh\nexit 0\n', probe='')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('isolated renderer check', result.stderr)
        self.assertEqual(self.target.read_bytes(), self.old)
        self.assertFalse(any(f.exists() for f in (self.stage, self.ready, self.ran)))
        self.assertFalse(list(self.root.glob('.probe-*')))

    def test_failed_preflight_retries_release_only_the_consumed_download(self):
        cache = self.setup.parent.parent
        for n in range(1, 4):
            self.setup = cache / f'{n:032x}' / 'Arbuz-Launcher-1.0.13-linux-x86_64.AppImage'
            self.setup.parent.mkdir()
            sibling = self.setup.parent / 'keep.txt'
            if n == 1: sibling.write_text('other file')
            result = self.apply('#!/bin/sh\nexit 0\n', probe='')
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(self.setup.exists() or self.stage.exists() or self.ran.exists())
            self.assertEqual(self.target.read_bytes(), self.old)
            if n == 1: self.assertEqual(sibling.read_text(), 'other file')
            else: self.assertFalse(self.setup.parent.exists())
        self.assertEqual(list(cache.glob('*/Arbuz-Launcher-*.AppImage')), [])

    def test_success_preserves_permission_policy_and_drops_special_bits(self):
        for before in (0o700, 0o750, 0o755, 0o4750):
            with self.subTest(before=oct(before)):
                self.setup.parent.mkdir(exist_ok=True)
                self.target.chmod(before)
                result = self.apply('#!/bin/sh\nprintf %s "$ARBUZ_UPDATE_CONFIRM" > "$TEST_READY_ROOT/.ready-$ARBUZ_UPDATE_CONFIRM"\nexec sleep 2\n')
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(stat.S_IMODE(self.target.stat().st_mode), before & 0o777)

    def test_interruption_before_real_readiness_cold_starts_known_good_from_original_path(self):
        child = self.apply('#!/bin/sh\nif [ -z "${ARBUZ_UPDATE_CONFIRM:-}" ]; then exit 19; fi\n'
                           'touch "$TEST_READY_ROOT/first-start"; exec sleep 45\n', asynchronous=True)
        self.wait_for_path(self.root/'first-start')
        # SIGKILL both updater and its own staged child; EXIT traps cannot run.
        self.kill_group(child)
        self.assertEqual(self.target.read_bytes(), self.old)
        self.assertEqual(run(self.target, env=self.env).returncode, 0)
        self.waited_for('old')

    @unittest.skipUnless(shutil.which('flock'), 'linux attempt lease requires flock')
    def test_journal_is_locked_during_real_start_and_cleaned_on_failure(self):
        journal = self.root / ('.arbuz-appimage-attempt-v1-' + self.token)
        child = self.apply('#!/bin/sh\ntouch "$TEST_READY_ROOT/first-start"\nexec sleep 45\n',
                           asynchronous=True, journal=journal)
        self.wait_for_path(self.root/'first-start')
        self.assertNotEqual(run('flock','--exclusive','--nonblock',journal,'true').returncode, 0)
        self.kill_group(child)
        self.assertEqual(run('flock','--exclusive','--nonblock',journal,'true').returncode, 0)
        self.assertTrue(journal.exists() and self.stage.exists() and self.ready.exists())
        self.assertEqual(self.target.read_bytes(), self.old)

        self.stage.unlink()
        self.ready.unlink()
        journal.unlink()
        result = self.apply('#!/bin/sh\nexit 1\n', journal=journal)
        self.assertNotEqual(result.returncode, 0)
        self.waited_for('old')
        self.assertFalse(any(path.exists() for path in (journal,self.stage,self.ready,self.setup)))
        self.assertEqual(self.target.read_bytes(), self.old)

    def test_interruption_after_ack_before_rename_still_keeps_original(self):
        bindir = self.root/'bin'; bindir.mkdir()
        (bindir/'mv').write_text('#!/bin/sh\ntouch "$TEST_READY_ROOT/pre-rename"; exec sleep 45\n')
        (bindir/'mv').chmod(0o755)
        self.env['PATH'] = str(bindir) + ':' + self.env['PATH']
        child = self.apply('#!/bin/sh\nprintf %s "$ARBUZ_UPDATE_CONFIRM" > "$TEST_READY_ROOT/.ready-$ARBUZ_UPDATE_CONFIRM"\n'
                           'exec sleep 45\n', asynchronous=True)
        self.wait_for_path(self.root/'pre-rename')
        self.assertEqual(self.ready.read_text(), self.token)
        self.kill_group(child)
        self.assertEqual(self.target.read_bytes(), self.old)
        self.assertEqual(run(self.target, env=self.env).returncode, 0)
        self.waited_for('old')

    def test_interruption_after_promotion_cold_starts_verified_new_from_original_path(self):
        bindir = self.root/'bin'; bindir.mkdir()
        real_sync = shutil.which('sync')
        (bindir/'sync').write_text('#!/bin/sh\n"$TEST_REAL_SYNC" "$@" || exit 1\n'
                                  'if [ -f "$TEST_READY_ROOT/normal-ready" ]; then\n'
                                  '  touch "$TEST_READY_ROOT/post-rename-fsync"; exec sleep 45\nfi\n')
        (bindir/'sync').chmod(0o755)
        self.env.update(TEST_REAL_SYNC=real_sync, PATH=str(bindir) + ':' + self.env['PATH'])
        child = self.apply('#!/bin/sh\nif [ -z "${ARBUZ_UPDATE_CONFIRM:-}" ]; then\n'
                           '  printf new-cold > "$ARBUZ_TEST_RESULT"; exit 0\nfi\n'
                           'touch "$TEST_READY_ROOT/normal-ready"\n'
                           'printf %s "$ARBUZ_UPDATE_CONFIRM" > "$TEST_READY_ROOT/.ready-$ARBUZ_UPDATE_CONFIRM"\n'
                           'exec sleep 45\n', asynchronous=True)
        self.wait_for_path(self.root/'post-rename-fsync')
        # The real directory fsync finished; cleanup/error/marker handling has not.
        self.kill_group(child)
        self.assertEqual(self.target.read_bytes(), self.setup.read_bytes())
        self.assertEqual(run(self.target, env=self.env).returncode, 0)
        self.waited_for('new-cold')


@unittest.skipUnless(shutil.which('dpkg-deb') and shutil.which('dpkg'), 'Debian package tools')
class DebianTests(unittest.TestCase):
    def test_historical_rc_spelling_and_mixed_epoch_one_migration(self):
        native = lambda v: run('node', '--input-type=module', '-e',
            'import { linuxPackageVersions } from "./scripts/linux-package-version.mjs"; '
            'process.stdout.write(linuxPackageVersions(process.argv[1]).deb)', v, cwd=ROOT).stdout
        def compare(a, op, b):
            self.assertTrue(a and b)
            self.assertEqual(run('dpkg', '--compare-versions', a, op, b).returncode, 0, (a, op, b))
        one, two, ten, stable = [native('1.0.11' + s) for s in ('-dev.rc.1','-dev.rc2','-dev.rc.10','')]
        compare(two, 'eq', native('1.0.11-dev.rc.2'))
        compare(one, 'lt', two); compare(two, 'lt', ten); compare(ten, 'lt', stable)
        # Both published epoch-1 forms upgrade to later canonical candidates.
        for old in ['1:1.0.11~dev.rc2-1','1:1.0.11~dev.rc.2-1']:
            compare(old, 'lt', ten)
            compare(old, 'lt', stable)
        # Do not publish historical rebuilds as upgrades: no encoding can
        # repair comparisons between two already distributed native headers.
        compare('1:1.0.11~dev.rc10-1', 'lt', one)
        compare('1:1.0.11-1', 'gt', ten)

    def test_repack_preserves_payload_permissions_control_and_upgrade_order(self):
        with tempfile.TemporaryDirectory(prefix='arbuz deb test ') as folder:
            root = Path(folder)
            package = root / 'package'
            control = package / 'DEBIAN'
            control.mkdir(parents=True)
            # The fixture represents a distributable package even with umask 077.
            package.chmod(0o755)
            control.chmod(0o755)
            (control/'control').write_text('Package: arbuz-test\nVersion: 1.0.11-dev.rc2\n'
                'Architecture: all\nMaintainer: Test <test@example.invalid>\nDescription: inert package fixture\n')
            (control/'control').chmod(0o644)
            (control/'preinst').write_text('#!/bin/sh\nprintf "original preinst: %s\\n" "$1"\n')
            (control/'preinst').chmod(0o755)
            (control/'postinst').write_text('#!/bin/sh\nexit 0\n')
            (control/'postinst').chmod(0o755)
            app = package/'usr/bin/arbuz-launcher'
            app.parent.mkdir(parents=True)
            app.parent.parent.chmod(0o755)
            app.parent.chmod(0o755)
            app.write_text('payload')
            app.chmod(0o755)
            (app.parent/'link').symlink_to('arbuz-launcher')
            src = root/'old.deb'
            result = run('dpkg-deb', '--root-owner-group', '--build', package, src)
            self.assertEqual(result.returncode, 0, result.stderr)
            versions = []
            for v in ('1.0.11-dev.rc.2', '1.0.11-dev.rc.10', '1.0.11'):
                dst = root/(v + '.deb')
                result = run('node', PACKAGE, 'rewrite-deb', v, src, dst)
                self.assertEqual(result.returncode, 0, result.stderr)
                versions.append(run('dpkg-deb', '-f', dst, 'Version').stdout.strip())
                files = root/('new-' + v)
                result = run('dpkg-deb', '-R', dst, files)
                self.assertEqual(result.returncode, 0, result.stderr)
                pre = files/'DEBIAN/preinst'
                for prior in ('1:1.0.11~dev.rc1-1','1:1.0.11~dev.rc.1-1'):
                    attempt = run(pre, 'upgrade', prior)
                    self.assertEqual(attempt.returncode, 0, attempt.stderr)
                    self.assertIn('original preinst: upgrade', attempt.stdout)
                older = run(pre, 'upgrade', '1:1.0.11~dev.rc10-1')
                if v.endswith('.2'):
                    self.assertNotEqual(older.returncode, 0)
                    self.assertIn('older than the installed', older.stderr)
                    self.assertNotIn('original preinst', older.stdout)
                else:
                    self.assertEqual(older.returncode, 0, older.stderr)
                # Epoch 1 cannot be allowed to mask a real downgrade from a
                # stable epoch-0 installation or a numerically later old RC.
                for prior, blocked in [('1.0.10-1',False), ('1.0.12-1',True),
                         ('1.0.11-1',v != '1.0.11'), ('0:1.0.11-1',v != '1.0.11'),
                         ('1.0.11-dev.rc10',v.endswith('.2')),
                         ('1.0.11-dev.rc1',False)]:
                    result = run(pre, 'upgrade', prior)
                    self.assertEqual(result.returncode == 0, not blocked, (v, prior, result.stderr))
                    self.assertEqual('original preinst: upgrade' in result.stdout, not blocked)
                self.assertEqual(run(pre, 'install').returncode, 0)
                installed = files/'usr/bin/arbuz-launcher'
                self.assertEqual(installed.read_text(), 'payload')
                self.assertEqual(stat.S_IMODE(installed.stat().st_mode), 0o755)
                self.assertEqual(stat.S_IMODE(installed.parent.stat().st_mode), 0o755)
                self.assertTrue((installed.parent/'link').is_symlink())
                self.assertTrue(os.access(files/'DEBIAN/postinst', os.X_OK))
            self.assertEqual(versions, ['1:1.0.11~dev.rc.2-1', '1:1.0.11~dev.rc.10-1', '1:1.0.11-1'])
            for left, right in zip(['1.0.11-dev.rc2', *versions], versions):
                self.assertEqual(run('dpkg', '--compare-versions', left, 'lt', right).returncode, 0)


if __name__ == '__main__':
    unittest.main()
