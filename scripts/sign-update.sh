#!/bin/sh
# Write the signed manifest that lets AppImages update themselves:
#   sign-update.sh X.Y.Z DIR KEY.pem
# DIR holds the release's AppImage(s) and gets goggles-update.json and .sig.
# Goggles checks them in crates/goggles-core/src/selfupdate.rs.
set -eu
version=$1 dir=$2 key=$3
public=$(grep -E '^[0-9a-f]{64}$' "$(dirname "$0")/../crates/goggles-core/update-key.pub")
have=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')
if [ "$have" != "$public" ]; then
  echo "This key isn't the one Goggles checks against (update-key.pub)" >&2
  exit 1
fi

files='{}'
for f in "$dir/Goggles-$version-"*.AppImage; do
  files=$(echo "$files" | jq -c --arg name "$(basename "$f")" \
    --argjson size "$(stat -c %s "$f")" \
    --arg sha256 "$(sha256sum "$f" | cut -d' ' -f1)" \
    '. + {($name): {size: $size, sha256: $sha256}}')
done
out="$dir/goggles-update.json"
jq -n --arg version "$version" --argjson files "$files" '{version: $version, files: $files}' > "$out"
openssl pkeyutl -sign -rawin -inkey "$key" -in "$out" -out "$out.sig"
cat "$out"
