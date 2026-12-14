#!/usr/bin/env bash
set -euo pipefail
source "${BASH_SOURCE[0]%/*}/release-files.sh"

tag=${GITHUB_REF_NAME:?}
[[ "$GITHUB_REF" == "refs/tags/$tag" ]] || release_error 'Expected a release tag ref.'
release_tag_metadata "${RELEASE_KIND:-}" "$tag"

[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]] || release_error 'Expected the triggering Git commit or annotated tag SHA.'
event_commit=$(git rev-parse --verify "${GITHUB_SHA}^{commit}")
tag_commit=$(git rev-parse --verify "${GITHUB_REF}^{commit}")
head_commit=$(git rev-parse --verify HEAD)
[[ "$event_commit" == "$tag_commit" && "$event_commit" == "$head_commit" ]] ||
  release_error 'The release tag and checkout must point to the triggering commit.'
git merge-base --is-ancestor "$event_commit" refs/remotes/origin/main ||
  release_error 'The release commit must already be merged into origin/main.'

{
  printf 'commit=%s\n' "$event_commit"
  printf 'tag=%s\n' "$tag"
  printf 'desktop-version=%s\n' "$release_desktop_version"
  printf 'make-latest=%s\n' "$release_make_latest"
} >> "$GITHUB_OUTPUT"
