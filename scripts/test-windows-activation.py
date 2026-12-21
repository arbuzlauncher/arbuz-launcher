"""Model the actual NSIS publication order; cold-start the actual compiled shim.
This is a local namespace/chooser check, not an execution of NSIS/Win32 on Linux.
"""
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = (ROOT / 'installer/arbuz.nsi').read_text(encoding='utf-8-sig')
INSTALL = SCRIPT.split('Section "Install"', 1)[1].split('SectionEnd', 1)[0]


def program(dir, version):
    dir.mkdir(exist_ok=True)
    (dir / "python3.dll").write_text(str(version))
    (dir / ".arbuz-managed-slot-v1").write_text("ArbuzLauncher/slot/1")
    exe = dir / 'arbuz-launcher.exe'
    exe.write_text(f'#!/bin/sh\n[ "$(cat "$(dirname "$0")/python3.dll")" = "{version}" ] || exit 99\n'
                   '[ "$1" = "--packaging-smoke-test" ] && [ "$2" = "argument with spaces" ] || exit 98\n'
                   f'exit {version}\n')
    exe.chmod(0o700)


@unittest.skipUnless(os.name == "posix" and shutil.which("rustc"), "portable chooser test requires host rustc")
class Activation(unittest.TestCase):
    def test_deferred_installer_and_actual_verifier_preserve_the_old_slot_until_ready(self):
        publication = INSTALL.index('Rename "$StageDir\\payload" "$SlotDir"')
        defer = INSTALL.index('Goto install_complete', publication)
        activation = INSTALL.index('!insertmacro AtomicInstall "next" "arbuz-active-slot"', defer)
        self.assertLess(publication, defer)
        self.assertLess(defer, activation)
        self.assertIn('IfFileExists "$StageDir\\payload\\arbuz-activate-v1.exe"', INSTALL)
        powershell = (ROOT / 'src-tauri/src/update-windows.ps1').read_text(encoding='utf-8-sig')
        self.assertIn("'/defer-slot-v1'", powershell)
        self.assertIn('--confirm-staged-update-v1', powershell)
        self.assertLess(powershell.index('$verify.WaitForExit'), powershell.index('Remove-Item -LiteralPath $setup'))
        with tempfile.TemporaryDirectory() as td:
            verifier_tests = Path(td) / 'entry-tests'
            subprocess.run(['rustc', '--edition=2021', '--test', str(ROOT/'installer/entry.rs'),
                            '-o', str(verifier_tests)], check=True)
            subprocess.run([verifier_tests], check=True)

    def test_windows_download_ownership_covers_verification_and_helper_failures(self):
        helper = (ROOT / 'src-tauri/src/update-windows.ps1').read_text()
        source = (ROOT / 'src-tauri/src/updates.rs').read_text()
        outer_catch = helper.index('\n} catch {')
        cleanup = helper.index('\n} finally {', outer_catch)
        self.assertIn('exit 1', helper[outer_catch:cleanup])
        self.assertIn('Remove-Item -LiteralPath $setup', helper[cleanup:])
        self.assertIn('GetDirectoryName($setup), $false', helper[cleanup:])
        self.assertIn('#[cfg(any(windows, target_os = "linux"))]\n    let mut lease = DownloadLease', source)
        install = source.split('pub async fn install_and_restart(', 1)[1]
        handoff = install.index('lease.0.take()')
        self.assertLess(install.index('.spawn()?;'), handoff)
        self.assertLess(handoff, install.index('app.exit(0)'))

    def test_previous_data_pointer_is_install_metadata_not_removed_user_data(self):
        uninstall = SCRIPT.split('Section "Uninstall"', 1)[1].split('SectionEnd',1)[0]
        self.assertIn('!insertmacro Unstageable "arbuz-existing-data-v1" "arbuz-existing-data-v1"', uninstall)
        self.assertIn('!insertmacro RestorePayload "arbuz-existing-data-v1" "arbuz-existing-data-v1"', uninstall)
        self.assertNotIn('$PreviousData', uninstall)
        drop_stale = INSTALL.index(r'Delete "$INSTDIR\arbuz-existing-data-v1"')
        matched_existing = INSTALL.index(r'IfFileExists "$INSTDIR\uninstall.exe" previous_data_scope_done')
        self.assertLess(matched_existing, drop_stale)
        self.assertLess(drop_stale, INSTALL.index('!insertmacro AtomicInstall "next" "arbuz-active-slot"'))

    def test_uninstall_serializes_shortcuts_and_registration_until_completion(self):
        uninstall = SCRIPT.split('Section "Uninstall"', 1)[1].split('SectionEnd',1)[0]
        tail = uninstall.split('uninstall_ready:', 1)[1]
        self.assertIn('!insertmacro LockSetupDir uninstall_failed 0x80010000', uninstall)
        close = tail.index('CloseHandle(p $SetupLock)')
        retire = tail.index('SetFileInformationByHandle(p $SetupLock, i 4')
        self.assertLess(retire, close)
        for operation in ('Delete "$DESKTOP', 'Delete "$SMPROGRAMS', 'DeleteRegKey SHCTX "${UNINST_KEY}"',
                          'DeleteRegKey SHCTX "${APP_KEY}"'):
            self.assertLess(tail.index(operation), retire)
        self.assertNotIn(r'Delete "$INSTDIR\.arbuz-setup-v1.lock"', tail)
        self.assertLess(close, tail.index('RMDir "$INSTDIR"'))

    def test_existing_shortcut_starts_a_complete_generation_after_every_publication_step(self):
        ops = re.findall(r'^\s*(?:Rename "(\$SlotDir|\$StageDir\\payload)" "([^"]+)"|!insertmacro AtomicInstall "([^"]+)" "([^"]+)")', INSTALL, re.M)
        self.assertEqual(ops, [('$SlotDir', '$StageDir\\retired', '', ''), ('$StageDir\\payload', '$SlotDir', '', ''),
            ('','','legacy','arbuz-legacy-flat-v1'), ('','','uninstall.exe','uninstall.exe'), ('','','scope','arbuz-install-scope'),
            ('','','arbuz-launcher.ico','arbuz-launcher.ico'), ('','','next','arbuz-active-slot'),
            ('','','entry.exe','${APP_EXE}'), ('','','selected-data','arbuz-existing-data-v1')])
        self.assertNotRegex(INSTALL, r'(?:Delete|Rename) "\$INSTDIR\\\$\{APP_EXE\}"')
        self.assertIn('MoveFileExW', SCRIPT)
        restart = ['--packaging-smoke-test', 'argument with spaces']
        with tempfile.TemporaryDirectory() as td:
            fixture = Path(td)
            shim = fixture / 'entry'
            subprocess.run(['rustc', '--edition=2021', str(ROOT/'installer/entry.rs'), '-o', str(shim)], check=True)
            for start in ('legacy', 'a', 'b'):
                dest = fixture / start; dest.mkdir()
                entry = dest / 'arbuz-launcher.exe'
                if start == 'legacy':
                    program(dest, 21)
                    (dest / '.arbuz-managed-slot-v1').unlink()
                else:
                    shutil.copy2(shim, entry)
                    (dest / 'arbuz-active-slot').write_text(start)
                    program(dest / ('arbuz-slot-' + start), 21)
                stage = dest / 'temp'; stage.mkdir()
                program(stage / 'payload', 22)
                new = 'b' if start == 'a' else 'a'
                slot = dest / ('arbuz-slot-' + new)
                # Retired version from a prior update, never the active directory.
                program(slot, 20)
                for name in ('legacy','uninstall.exe','scope','arbuz-launcher.ico','next'):
                    (stage / name).write_text(new)
                shutil.copy2(shim, stage/'entry.exe')
                old = True
                self.assertEqual(subprocess.run([entry, *restart]).returncode, 21)
                for src, _, file, name in ops:
                    if src == '$SlotDir': os.rename(slot, stage/'retired')
                    elif src: os.rename(stage/'payload', slot)
                    elif file == 'selected-data' or (file == 'legacy' and start != 'legacy'): continue
                    else:
                        os.replace(stage/file, entry if file == 'entry.exe' else dest/name)
                        if (file == 'next' and start != 'legacy') or file == 'entry.exe': old = False
                    self.assertEqual(subprocess.run([entry, *restart]).returncode, 21 if old else 22,
                                     f'cold start after {start}: {src or file}')


if __name__ == '__main__':
    unittest.main()
