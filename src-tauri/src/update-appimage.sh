# The caller creates stage beside target, so the final rename is atomic.
set -eu
pid=$1 source=$2 target=$3 expected=$4 stage=$5 log=$6
backup="$stage.old"
restart_old=0
cleanup() { rm -f -- "$stage"; }
trap cleanup EXIT
fail() {
  printf '%s\n' "$1" > "$log"
  if [ "$restart_old" = 1 ]; then "$target" >/dev/null 2>&1 & fi
  exit 1
}
i=0
while kill -0 "$pid" 2>/dev/null; do
  [ "$i" -lt 30 ] || fail 'Launcher did not exit; update was not applied.'
  sleep 1
  i=$((i + 1))
done
restart_old=1
cp -- "$source" "$stage" || fail 'Update could not be staged.'
hash=$(sha256sum < "$stage") || fail 'Update checksum was unavailable.'
[ "${hash%% *}" = "$expected" ] || fail 'Update checksum did not match.'
chmod 755 "$stage" || fail 'Unable to set executable permissions.'
ln -- "$target" "$backup" || fail 'Unable to back up the previous AppImage.'
if ! mv -f -- "$stage" "$target"; then
  rm -f -- "$backup"
  fail 'Update could not be applied.'
fi
"$target" >/dev/null 2>&1 &
new_pid=$!
sleep 2
if ! kill -0 "$new_pid" 2>/dev/null; then
  if mv -f -- "$backup" "$target"; then fail 'Updated AppImage did not start; previous version restored.'; fi
  restart_old=0
  fail "Updated AppImage did not start; previous version is in $backup."
fi
rm -f -- "$backup" "$log"
