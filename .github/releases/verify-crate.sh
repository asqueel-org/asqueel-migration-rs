#!/usr/bin/env bash
# Verify the registry object, independently of Cargo's temporary packaging directory.
set -euo pipefail
name=asqueel-migration
version=${GITHUB_REF_NAME#v}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
dest="$RUNNER_TEMP/registry"
mkdir -p "$dest"
cd "$dest"
file="$name-$version.crate"
curl -fsSL --retry 5 --retry-all-errors "https://static.crates.io/crates/$name/$file" -o "$file"
for delay in 1 2 4 8 16 32 64; do
  if curl -fsSL "https://index.crates.io/as/qu/$name" -o index &&
      digest=$(jq -er --arg v "$version" 'select(.vers == $v and .yanked == false) | .cksum' index); then
    [[ $digest =~ ^[0-9a-f]{64}$ ]]
    test "$(sha256sum "$file" | awk '{print $1}')" = "$digest"
    test "$(tar -xOf "$file" "$name-$version/.cargo_vcs_info.json" | jq -r .git.sha1)" = "$GITHUB_SHA"
    sha256sum "$file" >> "$GITHUB_STEP_SUMMARY"
    exit 0
  fi
  sleep "$delay"
done
echo "Cannot verify published $name $version" >&2
exit 1
