#!/usr/bin/env bash
# Build function symbols for the Linux tracer that perf recorded.
set -euo pipefail
export LC_ALL=C
[[ $# == 2 ]] || { echo "Usage: $0 LIBRARY SYMBOL_ROOT" >&2; exit 2; }
library=$(realpath -- "$1")
root=$(realpath -m -- "$2")
cd -- "$(dirname -- "$0")/.."
mkdir -p -- "$root"
work=$(mktemp -d -- "$root/.tracer.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

export CARGO_MANIFEST_DIR=$PWD CARGO_CFG_TARGET_OS=linux CARGO_CFG_TARGET_ENV=gnu
SR_RUSTC=$(rustup which rustc)
HOST=$("$SR_RUSTC" -vV | sed -n 's/^host: //p')
export SR_RUSTC HOST CARGO_CFG_TARGET_ARCH="${HOST%%-*}"
case "$HOST" in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) ;;
    *) echo "Unsupported tracer host: $HOST" >&2; exit 1 ;;
esac

# build.rs owns the compiler and linker options. Only keep the function symbols.
cat > "$work/rustc" <<'SH'
#!/bin/sh
if [ "$1" = --crate-name ] && [ "$2" = sr_tracer ]; then
    exec "$SR_RUSTC" "$@" -C strip=none
fi
exec "$SR_RUSTC" "$@"
SH
chmod +x "$work/rustc"
"$SR_RUSTC" --edition=2024 build.rs -o "$work/build"
OUT_DIR=$work RUSTC=$work/rustc "$work/build"

# Require identical executable segments, including file offsets and virtual addresses.
layout() {
    readelf -lW "$1" | awk '$1 == "LOAD" && $(NF-1) ~ /E/ {print}'
}
layout "$library" > "$work/original"
layout "$work/tracer" > "$work/symbols"
test -s "$work/original"
cmp "$work/original" "$work/symbols"
while read -r _ offset _ _ size _; do
    cmp --ignore-initial="$((offset))" --bytes="$((size))" "$library" "$work/tracer"
done < "$work/original"

# perf --symfs looks up the absolute captured path below the symbol root.
destination=$root$library
mkdir -p -- "$(dirname -- "$destination")"
ln -T -- "$work/tracer" "$destination"
echo "$destination"
