$ErrorActionPreference = 'Stop'
$app = $env:ARBUZ_UPDATE_CURRENT
$root = $env:ARBUZ_UPDATE_INSTALL_DIR
$setup = $env:ARBUZ_UPDATE_SETUP
$restart = $false
try {
    $old = Get-Process -Id ([int]$env:ARBUZ_UPDATE_PID) -ErrorAction SilentlyContinue
    if ($old -and -not $old.WaitForExit(30000)) { throw 'Launcher did not exit; setup was not started.' }
    $restart = $true
    $hash = (Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash
    if ($hash -ine $env:ARBUZ_UPDATE_SHA256) { throw 'Update checksum does not match.' }
    $previous = [IO.File]::ReadAllText((Join-Path $root 'arbuz-active-slot'))
    if ($previous -cnotin @('a','b') -or $env:ARBUZ_UPDATE_TICKET -cnotmatch '^[0-9a-f]{32}$') { throw 'No recoverable active installation. Use manual setup.' }
    $env:ARBUZ_UPDATE_PREVIOUS = $previous
    $next = if ($previous -ceq 'a') { 'b' } else { 'a' }
    $result = Start-Process -FilePath $setup -ArgumentList '/S', '/update-current-user', '/defer-slot-v1' -Wait -PassThru
    if ($result.ExitCode -ne 0) { throw "Setup failed (exit $($result.ExitCode)); install the update manually." }
    $slot = Join-Path $root "arbuz-slot-$next"
    if ([IO.File]::ReadAllText((Join-Path $root 'arbuz-active-slot')) -cne $previous -or
        [IO.File]::ReadAllText((Join-Path $slot '.arbuz-update-ticket')) -cne $env:ARBUZ_UPDATE_TICKET) {
        throw 'Setup did not stage the expected update; manual repair is required.'
    }
    $restart = $false
    # Wait for the VERIFIER only, not for its GUI child/subsequent Minecraft session.
    $verify = Start-Process -FilePath (Join-Path $slot 'arbuz-activate-v1.exe') -ArgumentList '--confirm-staged-update-v1' -PassThru
    if (-not $verify.WaitForExit(105000)) { throw 'No update confirmation. Close the launcher if open and use the original shortcut.' }
    if ($verify.ExitCode -ne 0) {
        $restart = ($verify.ExitCode -eq 12)
        throw "The new launcher did not confirm readiness (exit $($verify.ExitCode)). The previous slot remains selected; close any open launcher and use the original shortcut."
    }
    # Optional registration metadata cannot turn a committed update into a
    # reported failure. Don't write it over a concurrent setup/uninstall.
    try {
        $lock = [IO.File]::Open((Join-Path $root '.arbuz-setup-v1.lock'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
        try {
            $key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Arbuz Launcher'
            if ($env:ARBUZ_UPDATE_VERSION -and
                [IO.File]::ReadAllText((Join-Path $root 'arbuz-active-slot')) -ceq $next -and
                [IO.File]::ReadAllText((Join-Path $slot '.arbuz-update-ticket')) -ceq $env:ARBUZ_UPDATE_TICKET -and
                (Get-ItemPropertyValue -LiteralPath $key -Name InstallLocation) -ieq $root) {
                Set-ItemProperty -LiteralPath $key -Name DisplayVersion -Value $env:ARBUZ_UPDATE_VERSION
            }
        } finally { $lock.Dispose() }
    } catch { }
    if (Test-Path -LiteralPath $env:ARBUZ_UPDATE_LOG) {
        Remove-Item -LiteralPath $env:ARBUZ_UPDATE_LOG -ErrorAction SilentlyContinue
    }
} catch {
    $reason = $_.Exception.Message
    try { $reason | Set-Content -LiteralPath $env:ARBUZ_UPDATE_LOG -Encoding UTF8 } catch { }
    try {
        Add-Type -AssemblyName System.Windows.Forms
        [System.Windows.Forms.MessageBox]::Show("Update failed. Use the manual installer if the problem persists.`n$reason", 'Arbuz Launcher') | Out-Null
    } catch { }
    if ($restart -and (Test-Path -LiteralPath $app -PathType Leaf)) { Start-Process -FilePath $app }
    exit 1
} finally {
    # Only the update file handed off by Rust, and never its sibling files.
    try { Remove-Item -LiteralPath $setup -ErrorAction Stop } catch { }
    try { [IO.Directory]::Delete([IO.Path]::GetDirectoryName($setup), $false) } catch { }
}
