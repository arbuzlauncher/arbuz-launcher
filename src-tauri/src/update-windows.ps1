$ErrorActionPreference = 'Stop'
$app = $env:ARBUZ_UPDATE_CURRENT
$restart = $false
try {
    $old = Get-Process -Id ([int]$env:ARBUZ_UPDATE_PID) -ErrorAction SilentlyContinue
    if ($old -and -not $old.WaitForExit(30000)) { throw 'Launcher did not exit; setup was not started.' }
    $restart = $true
    $setup = $env:ARBUZ_UPDATE_SETUP
    $hash = (Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash
    if ($hash -ine $env:ARBUZ_UPDATE_SHA256) { throw 'Update checksum does not match.' }
    $result = Start-Process -FilePath $setup -ArgumentList '/S', '/update-current-user' -Wait -PassThru
    if ($result.ExitCode -ne 0) { throw "Setup failed (exit $($result.ExitCode)); install the update manually." }
    if (-not (Test-Path -LiteralPath $app -PathType Leaf)) { throw 'The updated launcher was not found.' }
    Start-Process -FilePath $app
    $restart = $false
    if (Test-Path -LiteralPath $env:ARBUZ_UPDATE_LOG) {
        Remove-Item -LiteralPath $env:ARBUZ_UPDATE_LOG -ErrorAction SilentlyContinue
    }
} catch {
    $_.Exception.Message | Set-Content -LiteralPath $env:ARBUZ_UPDATE_LOG -Encoding UTF8
    try {
        Add-Type -AssemblyName System.Windows.Forms
        [System.Windows.Forms.MessageBox]::Show("Update failed. Use the manual installer if the problem persists.`n$($_.Exception.Message)", 'Arbuz Launcher') | Out-Null
    } catch { }
    if ($restart -and (Test-Path -LiteralPath $app -PathType Leaf)) { Start-Process -FilePath $app }
    exit 1
}
