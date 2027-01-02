#!/usr/bin/env bash
# Promote the tested packages only when all build inputs still match.
set -euo pipefail
version=$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[] | select(.name=="asqueel-migration").version')
case "$version" in
  0.5.0) revision=7a01f215032cd8cf96c5d24b7c0f2b6e44bc3895; run=50977462856 ;;
  0.5.1) revision=0369e7508b6c0614585ca81f4557d41fb17b67f3; run=51406353625 ;;
  0.5.2) revision=131112c03a5e68564eb378c50c271837ae652888; run=52948038700 ;;
  0.5.3) revision=2fca059f424b68f92aa314ecb0dd9d5f9be8f02d; run=53294002906 ;;
  0.5.4) revision=43dd22d0febeed6020ec4d5cf6a643a3e77d0310; run=53299584483 ;;
  *) if [[ ${1:-} == --ci ]]; then exit 0; fi; exit 1 ;;
esac
if [[ ${1:-} == --ci ]]; then
  [[ "$GITHUB_EVENT_NAME" != workflow_dispatch ]] || exit 0
  git diff --quiet "$revision" HEAD -- . ':!.github' ':!CHANGELOG.md' ':!README.md' ':!bindings/python/README.md' || exit 0
  available=$(gh api "repos/$GITHUB_REPOSITORY/actions/runs/$run/artifacts" --jq '[.artifacts[] | select(.expired == false)] | length')
  [[ "$available" == 5 ]] || exit 0
  echo "binding_run=$run" >> "$GITHUB_OUTPUT"
  echo "reuse=true" >> "$GITHUB_OUTPUT"
fi
git diff --exit-code "$revision" HEAD -- . ':!.github' ':!CHANGELOG.md' ':!README.md' ':!bindings/python/README.md'
test "$(gh run view "$run" --json headSha,conclusion --jq '.headSha+" "+.conclusion')" = "$revision success"
dest="$RUNNER_TEMP/packages"
mkdir -p "$dest"
gh run download "$run" --dir "$RUNNER_TEMP/tested"
while read -r hash file; do
  cp "$RUNNER_TEMP"/tested/*/"$file" "$dest/"
done < ".github/releases/$version.sha256"
(cd "$dest" && sha256sum --check "$GITHUB_WORKSPACE/.github/releases/$version.sha256")
echo "Verified packages from $revision, run $run" >> "$GITHUB_STEP_SUMMARY"
