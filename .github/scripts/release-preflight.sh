#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

tag=${GITHUB_REF_NAME:?}
[[ "$GITHUB_REF" == "refs/tags/$tag" ]] || fail 'Expected a release tag ref.'

# Match the full version grammar enforced by internal/release.ValidVersion.
number='(0|[1-9][0-9]*)'
identifier='[0-9A-Za-z-]+'
core="v${number}\.${number}\.${number}"
prerelease="-${identifier}(\.${identifier})*"
metadata="\+${identifier}(\.${identifier})*"
version_pattern="^${core}(${prerelease})?(${metadata})?$"
[[ "$tag" =~ $version_pattern ]] || fail 'Expected a semantic version tag such as v0.2.0.'

without_metadata=${tag%%+*}
if [[ "$without_metadata" == *-* ]]; then
  IFS=. read -r -a identifiers <<< "${without_metadata#*-}"
  for part in "${identifiers[@]}"; do
    [[ ! "$part" =~ ^0[0-9]+$ ]] || fail 'A numeric prerelease identifier cannot have leading zeroes.'
  done
fi

tag_class=cli-only
desktop_version=
if [[ "$tag" =~ ^$core$ ]]; then
  desktop_version=${tag#v}
  IFS=. read -r -a components <<< "$desktop_version"
  for component in "${components[@]}"; do
    if [[ ${#component} -gt 5 || ( ${#component} -eq 5 && "$component" > 65535 ) ]]; then
      fail 'Stable tag version components must be between 0 and 65535 for the Windows installer.'
    fi
  done
  tag_class=stable
fi

[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]] || fail 'Expected the triggering Git commit or annotated tag SHA.'
event_commit=$(git rev-parse --verify "${GITHUB_SHA}^{commit}")
tag_commit=$(git rev-parse --verify "${GITHUB_REF}^{commit}")
head_commit=$(git rev-parse --verify HEAD)
[[ "$event_commit" == "$tag_commit" && "$event_commit" == "$head_commit" ]] ||
  fail 'The release tag and checkout must point to the triggering commit.'
git merge-base --is-ancestor "$event_commit" refs/remotes/origin/main ||
  fail 'The release commit must already be merged into origin/main.'

{
  printf 'commit=%s\n' "$event_commit"
  printf 'tag=%s\n' "$tag"
  printf 'tag-class=%s\n' "$tag_class"
  printf 'desktop-version=%s\n' "$desktop_version"
} >> "$GITHUB_OUTPUT"
