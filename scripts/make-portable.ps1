param([Parameter(Mandatory=$true)][string]$Destination)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$built = Join-Path $root 'src-tauri\target\release'
$runtime = Join-Path $root 'src-tauri\python-runtime\windows'
$items = @('arbuz-launcher.exe', 'python3.dll', 'python312.dll', 'vcruntime140.dll', 'vcruntime140_1.dll') | ForEach-Object { Join-Path $built $_ }
foreach ($path in ($items + @(Join-Path $runtime 'python312.zip'))) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Portable component not staged: $path" }
}
$stage = Join-Path ([System.IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
New-Item -ItemType Directory $stage | Out-Null
try {
    Copy-Item -LiteralPath $items -Destination $stage
    Copy-Item -Recurse -LiteralPath $runtime -Destination (Join-Path $stage 'python-runtime')
    Set-Content -Encoding ascii -LiteralPath (Join-Path $stage 'README.txt') -Value @(
      'Extract the entire ZIP into its own folder, then open arbuz-launcher.exe.',
      'Do not move the EXE away from the adjacent DLLs and python-runtime folder.'
    )
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $Destination -Force
} finally {
    Remove-Item -Recurse -Force -LiteralPath $stage
}
