# Arbuz Launcher

A Minecraft launcher for Windows, macOS and Linux built with Tauri + React.
No telemetry, no account required for offline play, and no forced mod updates.

## Features

- **Profiles** for Vanilla, Fabric, Quilt, Forge and NeoForge with per-profile
  Java, memory, JVM arguments, window size and isolated game directories.
- **Content catalog** for Modrinth and CurseForge: mods, resource packs,
  shaders and datapacks, with dependency hints and update checks.
- **Mod conflict analyzer** — duplicate mods, wrong loader, missing or disabled
  dependencies and known incompatible pairs, with one-click fixes.
- **Log and crash analyzer** — updatable rule set, run journal, automatic fixes
  (memory, Java, loader) and a redacted support report.
- **Saved mod lists** — snapshot the catalog content of a profile and install it
  into another profile in one click.
- **Server pack builder** — Vanilla, Paper, Purpur, Fabric, Quilt, Forge and
  NeoForge, with mods, configs and start scripts packed into a zip.
- **Config editor** — syntax checks for JSON/TOML/properties, version history,
  diff and rollback.
- **Python plugins and libraries** — `.aplug` files and `.arbz` archives with
  hooks for almost every launcher operation, custom panels, catalog sources,
  auth providers and themes. Write shared modules in `<data>/libs/` or local
  modules in `<plugin>/lib/` and import them normally. **ArbuzSDK** adds
  `@arbuz.panel` / `@arbuz.command` decorators and a `window.arbuz` bridge for
  panel HTML/CSS/JS — see [docs/SDK.md](docs/SDK.md).
- **Themes** — built-in Flat, Monet, Catppuccin (Mocha/Latte), Dracula
  (Dracula/Alucard) and AMOLED palettes plus a fully custom theme with color,
  size and CSS controls. The separate theme engine loads `.arbtheme` packages;
  no `.arbtheme` files are preinstalled.
- **AI assistant** — free OpenCode Zen by default; OpenAI, OpenRouter, Groq,
  DeepSeek, Gemini, Anthropic and custom OpenAI-compatible servers are supported.
- **Co-op** — LAN sharing, UPnP port mapping and P2P tunnels.
- **Safety** — Fractureiser guard, optional mod scanner and sandbox modes,
  including an optional clipboard block for isolated game processes.
- **Self-update** for the launcher, with a portable mode.

## Download

Releases: https://github.com/arbuzlauncher/arbuz-launcher/releases

- **Windows** — `Arbuz-Launcher-<version>-windows-x64-setup-v2.exe` or
  `...-windows-x64-portable.zip`. For portable use, extract the **whole** archive
  to a folder, then run `arbuz-launcher.exe` next to its DLLs and Python runtime.
  The per-user installer defaults to `%USERPROFILE%\arbuz-launcher`. An all-users
  setup needs administrator approval; its updater links to the manual installer
  rather than silently switching modes. Uninstall preserves launcher data.
- **macOS** — `...-macos-universal.dmg`, works on Apple Silicon and Intel.
- **Linux** — `...-linux-x86_64.AppImage`, `...-linux-amd64.deb`,
  `...-linux-x86_64.rpm` or `...-linux-x86_64.tar.xz` (extract the whole runtime).
  The binaries target Ubuntu 22.04-compatible systems. The release packages
  include the Python runtime; distribution WebKit/GTK requirements still apply.

Launcher data (profiles, plugins, themes, configs) is stored in the platform data
directory by default. The portable build keeps everything next to the executable.

## Build from source

Requirements: Node.js 22+, pnpm 12+ and Rust stable. Tauri also needs the
platform toolchain:

**Windows** — Visual Studio Build Tools with the C++ workload, WebView2
(preinstalled on Windows 10/11) and NSIS for the installer
(`choco install nsis`, or let Tauri download it on the first build).

**macOS**

```bash
xcode-select --install
```

**Linux (Ubuntu/Debian)**

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev \
  libjavascriptcoregtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev \
  libxdo-dev libdbus-1-dev libssl-dev patchelf build-essential
```

Then:

```bash
pnpm install --frozen-lockfile
pnpm tauri dev   # run with hot reload
pnpm check       # TypeScript type check
pnpm build       # frontend production build
pnpm test        # Rust tests
```

Builds:

```bash
# Windows: exe + NSIS installer
pnpm run dist

# macOS: universal dmg
pnpm tauri build --target universal-apple-darwin --bundles dmg

# Linux: AppImage, deb and rpm
pnpm tauri build --bundles deb,rpm,appimage
```

### Python runtime for plugins

Plugins use PyO3. On Windows, stage an embeddable Python runtime before building:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/fetch-python.ps1
pnpm tauri build --no-bundle
pnpm installer
```

The Windows script checks the pinned CPython download and stages the full
embeddable runtime (including standard extensions such as SSL and sockets).
The executable must remain next to its bootstrap DLLs and `python-runtime/`.
Local Linux/macOS **development** uses system Python and its development
headers. Release CI stages the runtime used for linking and packages its
standard library and native modules.

### Test a release without publishing

Run the **Build** workflow manually, leave **publish** unchecked, and optionally
set a version (for example `1.0.11-dev.rc1`). The output ZIPs are in **Actions →
Artifacts**, not GitHub Releases. CI uses the same version for filenames and
binaries, runs an import smoke test from the packaged binaries, and does not
write tags in this mode. PRs also build without publishing. For publishing
manually, select **publish** from main/master or dev (prereleases only on dev).
Tags are written only after the required tests and packaging succeed.

#### Publish verified dev packages without rebuilding

1. Set the intended prerelease version with `node scripts/set-version.mjs <version>`
   and push that commit to `dev`.
2. Wait for its **Build** push run to succeed. Take the run ID from the last
   segment of the run's URL.
3. Dispatch **Build** on `dev` with **publish** checked, bump **none**, and
   **source_run_id** set to that ID. Leave the version blank or enter the
   checked-in version exactly.

This path verifies the current dev commit, successful platform and test jobs,
and all seven packages before publishing. The original build artifacts must
still be available. If dev has advanced, or the artifacts have expired, use a
fresh successful push build or dispatch without **source_run_id** to rebuild.

## Documentation

- [Plugins](docs/PLUGINS.md)
- [Themes](docs/THEMES.md)
- [AI assistant](docs/AI.md)

## License

GPL-3.0. See [LICENSE](LICENSE).
