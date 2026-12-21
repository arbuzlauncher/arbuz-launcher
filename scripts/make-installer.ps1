# Build the custom installer (installer/arbuz.nsi) with makensis.
# Keep this file ASCII-only.
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot

$conf = Get-Content (Join-Path $root 'src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json
$version = [string]$conf.version
$quad = (& node --input-type=module -e "import { releaseVersion } from './scripts/release-version.mjs'; process.stdout.write(releaseVersion(process.argv[1]).windowsVersion)" $version)
if ($LASTEXITCODE -ne 0 -or $quad -notmatch '^\d+\.\d+\.\d+\.\d+$') { throw 'Invalid Windows resource version' }
foreach ($required in 'python3.dll', 'python312.dll', 'python312.zip', '_ssl.pyd', '_socket.pyd') {
  if (-not (Test-Path -LiteralPath (Join-Path $root "src-tauri\python-runtime\windows\$required") -PathType Leaf)) {
    throw "Python runtime not staged: $required; run scripts/fetch-python.ps1"
  }
}

$exe = Join-Path $root 'src-tauri\target\release\arbuz-launcher.exe'
if (-not (Test-Path $exe)) {
  throw "Launcher binary not found: $exe. Run 'pnpm tauri build --no-bundle' first."
}

$candidates = @(
  (Join-Path $env:LOCALAPPDATA 'tauri\NSIS\Bin\makensis.exe'),
  (Join-Path $env:LOCALAPPDATA 'tauri\NSIS\makensis.exe'),
  'C:\Program Files (x86)\NSIS\makensis.exe',
  'C:\Program Files\NSIS\makensis.exe'
)
$makensis = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $makensis) {
  $cmd = Get-Command makensis -ErrorAction SilentlyContinue
  if ($cmd) { $makensis = $cmd.Source }
}
if (-not $makensis) {
  throw 'makensis not found. Install NSIS (choco install nsis) or run pnpm tauri build once so Tauri downloads it.'
}

$nsisRoot = Split-Path $makensis
while ($nsisRoot -and -not (Test-Path (Join-Path $nsisRoot 'Contrib\Language files'))) {
  $parent = Split-Path $nsisRoot
  if ($parent -eq $nsisRoot) { break }
  $nsisRoot = $parent
}
$langDst = Join-Path $nsisRoot 'Contrib\Language files'
$langSrc = Join-Path $root 'installer\lang'
if ((Test-Path $langDst) -and (Test-Path $langSrc)) {
  Copy-Item (Join-Path $langSrc '*.nlf') $langDst -Force
  Copy-Item (Join-Path $langSrc '*.nsh') $langDst -Force
  Write-Host "custom languages copied to: $langDst"
}

$outDir = Join-Path $root 'src-tauri\target\release\bundle\arbuz'
New-Item -ItemType Directory -Force $outDir | Out-Null

# Small stable entry point. Build without Python/WebView2 dependencies, and
# statically link the CRT so older installations can migrate in-place.
$shim = Join-Path $outDir 'arbuz-entry.exe'
# Preserve PE version and the icon even for existing shortcuts whose icon
# source is the root EXE itself. The MSVC build already requires Windows SDK.
$rcTool = (Get-Command rc.exe -ErrorAction SilentlyContinue).Source
if (-not $rcTool) {
  $kit = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
  $rcTool = Get-ChildItem (Join-Path $kit '*\x64\rc.exe') -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -ExpandProperty FullName -First 1
}
if (-not $rcTool) { throw 'Windows SDK resource compiler (rc.exe) was not found' }
$ico = (Join-Path $root 'installer\icon.ico').Replace('\','\\')
$quadRc = "$quad".Replace('.',',')
$entryRc = Join-Path $outDir 'arbuz-entry.rc'
$entryRes = Join-Path $outDir 'arbuz-entry.res'
@"
1 ICON "$ico"
1 VERSIONINFO
FILEVERSION $quadRc
PRODUCTVERSION $quadRc
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "Arbuz Launcher"
      VALUE "FileVersion", "$version"
      VALUE "ProductName", "Arbuz Launcher"
      VALUE "ProductVersion", "$version"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"@ | Set-Content -LiteralPath $entryRc -Encoding Unicode
& $rcTool /nologo /fo $entryRes $entryRc
if ($LASTEXITCODE -ne 0) { throw 'Entry-point resources did not compile' }
& rustc --edition=2021 -C opt-level=s -C panic=abort -C target-feature=+crt-static -C "link-arg=$entryRes" (Join-Path $root 'installer\entry.rs') -o $shim
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $shim -PathType Leaf)) { throw 'Launcher entry point build failed' }

Write-Host "makensis: $makensis"
Write-Host "version:  $version ($quad)"

& $makensis "/DROOT=$root" "/DAPP_VERSION=$version" "/DAPP_VER4=$quad" (Join-Path $root 'installer\arbuz.nsi')
if ($LASTEXITCODE -ne 0) {
  throw "makensis exited with code $LASTEXITCODE"
}

Get-ChildItem $outDir | Where-Object { $_.Extension -eq '.exe' } | ForEach-Object {
  Write-Host ("done: {0}  {1:N0} bytes" -f $_.FullName, $_.Length)
}
