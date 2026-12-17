# Stage a complete, pinned CPython embeddable distribution. Do not copy only
# the DLLs and zip: _socket, _ssl and other standard extensions are sidecars.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'src-tauri\python-runtime\windows'
$ver = '3.12.10'
$sha256 = '4acbed6dd1c744b0376e3b1cf57ce906f9dc9e95e68824584c8099a63025a3c3'
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    $zip = Join-Path $tmp 'embed.zip'
    Invoke-WebRequest -Uri "https://www.python.org/ftp/python/$ver/python-$ver-embed-amd64.zip" -OutFile $zip
    if ((Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant() -ne $sha256) {
        throw 'CPython distribution SHA-256 does not match the pinned file.'
    }
    $stage = Join-Path $tmp 'windows'
    Expand-Archive -Path $zip -DestinationPath $stage
    foreach ($required in 'python3.dll', 'python312.dll', 'python312.zip', '_socket.pyd', '_ssl.pyd', 'select.pyd', 'libssl-3.dll') {
        if (-not (Test-Path -LiteralPath (Join-Path $stage $required) -PathType Leaf)) {
            throw "CPython distribution is missing $required"
        }
    }
    if (Test-Path -LiteralPath $out) { Remove-Item -Recurse -Force -LiteralPath $out }
    Move-Item -LiteralPath $stage -Destination $out
    Write-Host "Python runtime staged at $out"
} finally {
    Remove-Item -Recurse -Force -LiteralPath $tmp
}
