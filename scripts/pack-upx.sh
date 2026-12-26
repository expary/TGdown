#!/bin/sh
# Optional packaging for a locally built Linux executable. Leave the original intact.
set -eu
if [ "$#" -ne 1 ] || [ ! -f "$1" ] || [ ! -x "$1" ]; then
    echo 'Usage: scripts/pack-upx.sh target/release/qiluo' >&2
    exit 2
fi
input=$(realpath -- "$1")
output=$input.upx
if [ -e "$output" ] || [ -L "$output" ]; then
    echo "Refusing to overwrite $output" >&2
    exit 1
fi
for tool in strip upx; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
scratch=$(mktemp -d "$output.XXXXXX")
cleanup() {
    [ ! -f "$scratch/qiluo" ] || unlink "$scratch/qiluo"
    rmdir "$scratch"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
strip --strip-unneeded -o "$scratch/qiluo" "$input"
upx -5 "$scratch/qiluo"
upx -t "$scratch/qiluo"
# Same filesystem. Never replace a file created by another packaging process.
ln -T "$scratch/qiluo" "$output"
printf 'Packed executable: %s\n' "$output"
