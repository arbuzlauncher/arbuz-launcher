#!/usr/bin/env bash
# Stage the interpreter that packaging jobs link to. No changes to the host
# Python installation; the generated Tauri config is passed only to packaging.
set -euo pipefail
platform=${1:?expected macos or linux}
root=$(cd "$(dirname "$0")/.." && pwd)
stage="$root/src-tauri/.python-bundle"
mkdir -p "$stage"
case "$platform" in
  macos)
    v=3.12.10
    pkg="$RUNNER_TEMP/arbuz-python-$v.pkg"
    curl -fsSL --retry 3 "https://www.python.org/ftp/python/$v/python-$v-macos11.pkg" -o "$pkg"
    printf '%s  %s\n' 8373e58da4ea146b3eb1c1f9834f19a319440b6b679b06050b1f9ee3237aa8e4 "$pkg" | shasum -a 256 -c -
    unpack=$(mktemp -d "$RUNNER_TEMP/arbuz-python.XXXXXX")
    pkgutil --expand-full "$pkg" "$unpack/expanded"
    source="$unpack/expanded/Python_Framework.pkg/Payload"
    test -f "$source/Versions/3.12/Python"
    framework="$stage/Python.framework"
    ditto "$source" "$framework"
    dylib="$framework/Versions/3.12/Python"
    lipo "$dylib" -verify_arch x86_64 arm64
    chmod u+w "$dylib"
    install_name_tool -id '@rpath/Python.framework/Versions/3.12/Python' "$dylib"
    while IFS= read -r -d '' binary; do
      file -b "$binary" | grep -q 'Mach-O' || continue
      changed=false
      while IFS= read -r dependency; do
        case "$dependency" in
          /Library/Frameworks/Python.framework/*)
            chmod u+w "$binary"
            install_name_tool -change "$dependency" "@rpath/${dependency#/Library/Frameworks/}" "$binary"
            changed=true
            ;;
        esac
      done < <(otool -L "$binary" | awk '/^\t/ {print $1}' | sort -u)
      if [ "$changed" = true ]; then codesign --force --sign - "$binary"; fi
    done < <(find "$framework" -type f \( -name '*.dylib' -o -name '*.so' \) -print0)
    codesign --force --sign - "$dylib"
    cat > "$stage/pyo3.txt" <<CONFIG
implementation=CPython
version=3.12
shared=true
abi3=true
lib_name=python3.12
lib_dir=$framework/Versions/3.12/lib
pointer_width=64
CONFIG
    echo "PYO3_CONFIG_FILE=$stage/pyo3.txt" >> "$GITHUB_ENV"
    echo "ARBUZ_BUNDLE_PYTHON_VER=3.12" >> "$GITHUB_ENV"
    printf '%s\n' '{"bundle":{"macOS":{"frameworks":[".python-bundle/Python.framework"]}}}' > "$stage/tauri.bundle.json"
    ;;
  linux)
    interpreter=/usr/bin/python3
    runtime="$stage/python-runtime"
    "$interpreter" - "$runtime" <<'PY'
import os
from pathlib import Path
import shutil
import sys
import sysconfig

root = Path(sys.argv[1])
version = f"{sys.version_info.major}.{sys.version_info.minor}"
stdlib = Path(sysconfig.get_path("stdlib"))
soname = sysconfig.get_config_var("INSTSONAME")
search = [
    Path(sysconfig.get_config_var("LIBDIR")),
    Path("/usr/lib") / sysconfig.get_config_var("MULTIARCH"),
    Path("/usr/lib"),
]
lib = next((path / soname for path in search if (path / soname).is_file()), None)
if lib is None or not (stdlib / "encodings/__init__.py").is_file():
    raise SystemExit("Install python3-dev and ensure CPython includes its shared library and stdlib")
target = root / "lib"
target.mkdir(parents=True, exist_ok=True)
shutil.copy2(lib, target / soname)
# Copy the real standard library including binary extensions, but not any
# third-party software installed in the runner's site-packages.
shutil.copytree(stdlib, target / f"python{version}", dirs_exist_ok=True,
                ignore=shutil.ignore_patterns("site-packages", "dist-packages", "__pycache__", "test", "tests"))
license = Path(f"/usr/share/doc/libpython{version}-stdlib/copyright")
if license.is_file():
    shutil.copy2(license, root / "PYTHON-LICENSE.txt")
with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as file:
    file.write(f"PYO3_PYTHON=/usr/bin/python3\nARBUZ_BUNDLE_PYTHON_VER={version}\n")
PY
    printf '%s\n' '{"bundle":{"resources":{".python-bundle/python-runtime/":"python-runtime/"}}}' > "$stage/tauri.bundle.json"
    ;;
  *) exit 2 ;;
esac
