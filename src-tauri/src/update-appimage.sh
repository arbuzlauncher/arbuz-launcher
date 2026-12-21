# Linux / GNU coreutils. No unconfirmed candidate is installed at the user's
# launch path. Both stage and target are in the same directory/filesystem.
set -eu
mode=$1 pid=$2 source=$3 target=$4 expected=$5 stage=$6 log=$7 token=$8 journal=${9:-}
expected_target=${10:-}
dir=$(dirname -- "$target")
# Include content-change timestamps at native precision as well as file
# identity. Refuse a different generation even at the same launch path.
target_stamp() {
  [ -f "$target" ] && [ ! -L "$target" ] || return 1
  LC_ALL=C stat -c '%d:%i:%s:%y:%z' -- "$target"
}
target_unchanged() {
  [ -n "$expected_target" ] && [ "$(target_stamp 2>/dev/null || :)" = "$expected_target" ]
}
# Only delete the named Arbuz download from its owned, single-use cache directory.
discard_download() {
  cachedir=$(dirname -- "$source"); id=$(basename -- "$cachedir")
  [ "$(dirname -- "$cachedir")" = "$(dirname -- "$log")" ] || return 0
  [ "${#id}" = 32 ] || return 0
  case "$id" in *[!0-9a-f]*) return 0;; esac
  case "${source##*/}" in Arbuz-Launcher-*-linux-*.AppImage) ;; *) return 0;; esac
  rm -f -- "$source" && rmdir -- "$cachedir" 2>/dev/null || :
}
ready="$(dirname -- "$log")/.ready-$token"
discard_record_if_complete() {
  [ "$journal" = "$(dirname -- "$log")/.arbuz-appimage-attempt-v1-$token" ] || return 0
  [ ! -e "$stage" ] && [ ! -L "$stage" ] && [ ! -e "$ready" ] && [ ! -L "$ready" ] || return 0
  rm -f -- "$journal"
}
if [ "$mode" = prepare ]; then
  probe='' own_ready=0
  clean_prepare() {
    discard_download
    rm -f -- "$stage"
    if [ "$own_ready" = 1 ]; then rm -f -- "$ready"; fi
    if [ -n "$probe" ]; then rm -rf -- "$probe"; fi
    discard_record_if_complete
  }
  trap clean_prepare EXIT
  original=$(target_stamp) || { echo 'The current AppImage is unavailable.' >&2; exit 1; }
  cp -- "$source" "$stage" || { echo 'Update could not be staged.' >&2; exit 1; }
  hash=$(sha256sum < "$stage") || exit 1
  [ "${hash%% *}" = "$expected" ] || { echo 'Update checksum did not match.' >&2; exit 1; }
  # Copy only ordinary permissions. Never introduce group/world read access,
  # and never transfer special bits to a downloaded program.
  access=$(stat -c %a -- "$target") || exit 1
  chmod "$(printf '%03o' "$((0$access & 0777))")" "$stage" || { echo 'Unable to set executable permissions.' >&2; exit 1; }
  # Fail (before the old launcher exits) on storage without directory fsync.
  sync -- "$target" "$stage" "$dir" || { echo 'Cannot persist the staged AppImage.' >&2; exit 1; }
  probe=$(mktemp -d -- "$(dirname -- "$log")/.probe-$token.XXXXXX")
  # Dedicated local renderer: no single-instance plugin, accounts, launcher
  # services or normal user profile. Keep the display/session connection.
  if ! XAUTHORITY="${XAUTHORITY:-${HOME:-}/.Xauthority}" HOME="$probe" \
      XDG_DATA_HOME="$probe/data" XDG_CONFIG_HOME="$probe/config" XDG_CACHE_HOME="$probe/cache" \
      XDG_STATE_HOME="$probe/state" ARBUZ_DATA_DIR="$probe/arbuz" \
      timeout -k 4 40 "$stage" --appimage-update-probe > "$probe/output" 2>/dev/null ||
      ! grep -Fxq 'ARBUZ_APPIMAGE_PROBE_READY_1' "$probe/output"; then
    echo 'Staged AppImage did not pass the isolated renderer check. The current launcher was not replaced.' >&2
    exit 1
  fi
  rm -rf -- "$probe"; probe=''
  [ "$(target_stamp 2>/dev/null || :)" = "$original" ] || {
    echo 'The AppImage at the launch path changed during preparation. It was left untouched.' >&2
    exit 1
  }
  (umask 077; set -C; : > "$ready") || { echo 'Unable to reserve the update confirmation.' >&2; exit 1; }
  own_ready=1
  printf '%s\n' "$original"
  trap - EXIT
  exit 0
fi
[ "$mode" = apply ] || exit 2
restart_old=0
trap 'rm -f -- "$stage" "$ready"; discard_download; discard_record_if_complete' EXIT
fail() {
  printf '%s\n' "$1" > "$log" || printf '%s\n' "$1" >&2
  if [ "$restart_old" = 1 ] && target_unchanged; then "$target" >/dev/null 2>&1 & fi
  exit 1
}
i=0
while kill -0 "$pid" 2>/dev/null; do
  [ "$i" -lt 30 ] || fail 'Launcher did not exit; update was not applied.'
  sleep 1
  i=$((i + 1))
done
target_unchanged || fail 'The AppImage at the launch path changed. It was left untouched; reopen it manually.'
restart_old=1
hash=$(sha256sum < "$stage") || fail 'Update checksum was unavailable.'
[ "${hash%% *}" = "$expected" ] || fail 'Update checksum did not match.'
# Also require the actual launcher with its normal settings to render. Until
# that acknowledgement, even killing this entire process group leaves the
# previous executable at the original path. No recovery helper is required.
ARBUZ_UPDATE_CONFIRM="$token" ARBUZ_UPDATE_TARGET="$target" "$stage" >/dev/null 2>&1 &
new_pid=$!
i=0
while [ "$(cat -- "$ready" 2>/dev/null || :)" != "$token" ]; do
  if ! kill -0 "$new_pid" 2>/dev/null; then
    fail 'Updated AppImage did not become ready; previous version was kept.'
  fi
  if [ "$i" -ge 120 ]; then
    restart_old=0
    fail 'Updated AppImage did not confirm readiness in time. Previous version was kept; close and reopen the launcher.'
  fi
  sleep 1
  i=$((i + 1))
done
kill -0 "$new_pid" 2>/dev/null || fail 'Updated AppImage stopped after readiness; previous version was kept.'
# No fallback copy: this is a same-directory atomic rename, with no window
# where the canonical executable is absent. Flush the directory afterwards.
restart_old=0
target_unchanged || fail 'The AppImage at the launch path changed. It was left untouched; close the candidate and reopen the desired file manually.'
[ -f "$stage" ] && mv -fT -- "$stage" "$target" || fail 'Update could not be committed. Previous version was kept; close and reopen the launcher.'
sync -- "$dir" || fail 'Updated AppImage is running; storage did not confirm that the replacement is durable.'
rm -f -- "$log"
