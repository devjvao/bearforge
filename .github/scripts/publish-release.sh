#!/usr/bin/env bash
set -euo pipefail
source "${BASH_SOURCE[0]%/*}/release-files.sh"
release_validate_inputs
[[ "${RELEASE_MAKE_LATEST:-}" == "$release_make_latest" ]] || release_error 'Invalid Latest setting for this release tag.'

check_tag() {
  local tag_ref="refs/tags/$RELEASE_TAG" refs digest ref tag_commit= peeled_commit=
  refs=$(git ls-remote --exit-code origin "$tag_ref" "$tag_ref^{}")
  while IFS=$'\t' read -r digest ref; do
    case "$ref" in
      "$tag_ref") tag_commit=$digest ;;
      "$tag_ref^{}") peeled_commit=$digest ;;
    esac
  done <<< "$refs"
  [[ -n "$tag_commit" && "${peeled_commit:-$tag_commit}" == "$RELEASE_COMMIT" ]] ||
    release_error 'The remote release tag no longer identifies the built commit.'
}

matching_releases() {
  gh api --paginate "repos/$GH_REPO/releases?per_page=100" |
    jq -c -e -s --arg tag "$RELEASE_TAG" '
      if length == 0 or any(.[]; type != "array") then error("Expected release pages")
      else [.[][] | select(.tag_name == $tag)] end'
}

paths="$RUNNER_TEMP/bearforge-release-paths"
expected="$RUNNER_TEMP/bearforge-release-assets.tsv"
[[ -s "$paths" && -s "$expected" && "$(cat "$paths")" == "$RELEASE_PATHS" ]] ||
  release_error 'Publish inputs do not match the staged paths.'
assets=()
current="$RUNNER_TEMP/bearforge-current-assets.tsv"
: > "$current"
while IFS= read -r path; do
  [[ -f "$path" && ! -L "$path" ]] || release_error "Missing staged file: ${path##*/}"
  assets+=("$path")
  release_asset_row "$path" >> "$current"
done < "$paths"
cmp -s "$current" "$expected" || release_error 'Staged assets changed before upload.'

check_tag
releases=$(matching_releases)
[[ "$releases" == '[]' ]] || release_error 'A draft or published release already exists for this tag.'

notes="$RUNNER_TEMP/release-notes.md"
bash "${BASH_SOURCE[0]%/*}/release-notes.sh" > "$notes"
case "$RELEASE_KIND" in
  cli) title="Bearforge CLI $RELEASE_TAG" ;;
  desktop) title="Bearforge Desktop ${RELEASE_TAG#desktop-}" ;;
esac
gh release create "$RELEASE_TAG" "${assets[@]}" --draft --verify-tag --generate-notes \
  --notes-file "$notes" --title "$title"

releases=$(matching_releases)
draft_id=$(jq -e -r 'select(length == 1) | .[0] | select(.draft == true) | .id | numbers' <<< "$releases")
remote="$RUNNER_TEMP/bearforge-remote-assets.tsv"
gh api --paginate "repos/$GH_REPO/releases/$draft_id/assets?per_page=100" |
  jq -r -s '.[][] | [.name, .state, .digest] | @tsv' | sort > "$remote"
sort "$expected" > "$current"
cmp -s "$remote" "$current" || release_error 'Draft asset inventory differs from the verified assets.'
check_tag
# Publish by the ID whose assets were verified, even if another draft appears
# for the same tag between the inventory check and the update.
gh api --method PATCH "repos/$GH_REPO/releases/$draft_id" --field draft=false \
  --raw-field "tag_name=$RELEASE_TAG" --raw-field "make_latest=$RELEASE_MAKE_LATEST" |
  jq -e -r --arg tag "$RELEASE_TAG" --argjson id "$draft_id" '
    select(.id == $id and .tag_name == $tag and .draft == false) | .html_url | strings'
