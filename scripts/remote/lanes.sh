#!/usr/bin/env bash
# Run the selected native gates on separate ephemeral machines. Keep HEAD at REV and the tree clean until each recipe starts.
# Logs go to DEST. dev-machine removes each instance and its volumes, then reports the remaining resources.
# On a host with 8 CPUs, the corpus replay compiles `subrosa` at a peak near 12 GiB, so 16 GiB is too small.
# Usage: scripts/remote/lanes.sh REV DEST [LANE...]
set -uo pipefail
rev=$1 dest=$2
shift 2
if [ "$#" = 0 ]; then set -- linux windows; fi
if [ "${1:-}" = lab ]; then
  [ "$#" = 7 ] || exit 2
  [ "$(git rev-parse HEAD)" = "$rev" ] && [ -z "$(git status --porcelain)" ] || exit 2
  inputs=${DEV_REPO_ROOT:-$PWD}
  if [ "$(git -C "$inputs" rev-parse HEAD)" != "$rev" ] || [ -n "$(git -C "$inputs" status --porcelain)" ]; then
    echo "Use a clean installer checkout of $rev in DEV_REPO_ROOT" >&2
    exit 2
  fi
  host=$2 projects=$3 phases=$4 minutes=$5 target=$6 resume=$7
  mkdir -p "$dest" || exit 1
  export DEV_MACHINE_RUN_ID="lab-$(date -u +%Y%m%dT%H%M%S)-${rev:0:9}-$host"
  export DEV_MACHINE_MAX_LEASE_MINUTES=$((minutes+3))
  dm=$HOME/dev-machines/dev-machine
  trap '"$dm" status subrosa > "$dest/resources" && cat "$dest/resources" || exit 1' EXIT
  python=python3
  if [[ $host == windows-* ]]; then python=python; fi
  set -- "$python" benches/benchmark-host.py --guest "$projects" "$phases" "$host" "$minutes" "$resume"
  if [[ $host == linux-* ]]; then
    set -- bash .github/run-with-memory --benchmark "$@"
  fi
  if [ -e "$dest/lane.log" ]; then mv "$dest/lane.log" "$dest/$DEV_MACHINE_RUN_ID.previous.log" || exit 1; fi
  "$dm" run subrosa "$target" --ephemeral --execute "$@" > "$dest/lane.log" 2>&1
  result=$?
  python3 benches/benchmark-host.py --receive "$dest" || exit 1
  exit "$result"
fi
lanes="$*"
seen=" "
for name in "$@"; do
  case $name in linux|linux-x64|windows) ;; *) echo "lanes.sh: no lane $name" >&2; exit 2 ;; esac
  case $seen in *" $name "*) echo "lanes.sh: duplicate lane $name" >&2; exit 2 ;; esac
  seen="$seen$name "
done
cd "$(git rev-parse --show-toplevel)"
[ "$(git rev-parse HEAD)" = "$(git rev-parse "$rev")" ] || { echo "lanes.sh: HEAD is not $rev" >&2; exit 2; }
[ -z "$(git status --porcelain)" ] || { echo "lanes.sh: the tree has changes: commit them first" >&2; exit 2; }
mkdir -p "$dest"
: > "$dest/status" || exit 1
id=$(date -u +%Y%m%dT%H%M%SZ)-$(git rev-parse --short "$rev")
lane() { # $1 lane, $2 target, $3 recipe
  DEV_MACHINE_RUN_ID=$id-$1 DEV_MACHINE_MAX_LEASE_MINUTES=${DEV_MACHINE_MAX_LEASE_MINUTES:-120} \
    ~/dev-machines/dev-machine just subrosa "$2" --ephemeral --execute "$3" > "$dest/$1.log" 2>&1
  echo "$1 $?" >> "$dest/status"
}
for name in $lanes; do
  case $name in
    linux) lane linux "${LINUX_TARGET:-aws-linux-arm64-graviton4-profile}" "${LINUX_RECIPE:-gate}" & ;;
    linux-x64) lane linux-x64 "${LINUX_X64_TARGET:-aws-linux-x64-perf}" "${LINUX_RECIPE:-gate}" & ;;
    windows) lane windows "${WINDOWS_TARGET:-aws-windows-x64}" "${WINDOWS_RECIPE:-wingate}" & ;;
    *) echo "lanes.sh: no lane $name" >&2; exit 2 ;;
  esac
done
wait
status=0
seen=" "
if [ ! -s "$dest/status" ]; then
  echo "lanes.sh: no lane receipts" >&2
  status=1
else
  while read -r name code extra; do
    case " $lanes " in
      *" $name "*) ;;
      *) echo "lanes.sh: unexpected lane receipt: $name" >&2; status=1; continue ;;
    esac
    case $seen in
      *" $name "*) echo "lanes.sh: duplicate receipt: $name" >&2; status=1; continue ;;
    esac
    case $code in
      ''|*[!0-9]*) echo "lanes.sh: invalid status for $name" >&2; status=1; continue ;;
    esac
    if [ -n "$extra" ]; then
      echo "lanes.sh: extra fields for $name" >&2
      status=1
      continue
    fi
    seen="$seen$name "
    gate=$(grep -aoE '(ci|gate) passed in [0-9]*s' "$dest/$name.log" | tail -1)
    printf 'lanes.sh: %-8s exit %s, %s\n' "$name" "$code" "${gate:-the gate did not pass}"
    [ "$code" = 0 ] && [ -n "$gate" ] || status=1
  done < "$dest/status"
  if [ -n "$name$code$extra" ]; then
    echo "lanes.sh: incomplete receipt" >&2
    status=1
  fi
fi
for name in $lanes; do
  case $seen in
    *" $name "*) ;;
    *) echo "lanes.sh: missing receipt: $name" >&2; status=1 ;;
  esac
done
~/dev-machines/dev-machine status subrosa > "$dest/resources" 2>&1 || status=1
cat "$dest/resources"
exit $status
