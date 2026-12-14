#!/usr/bin/env bash
set -euo pipefail
source "${BASH_SOURCE[0]%/*}/release-files.sh"

verified="$RUNNER_TEMP/bearforge-verified"
pending="$RUNNER_TEMP/bearforge-checksum-entries"
mkdir "$verified"
: > "$pending"

stage_file() {
  local source=$1 name=$2 destination
  destination="$verified/$name"
  [[ -f "$source" && ! -L "$source" ]] || release_error "Missing or invalid release file: $name"
  [[ ! -e "$destination" && ! -L "$destination" ]] || release_error "Duplicate release file: $name"
  cp "$source" "$destination"
}

while IFS= read -r entry || [[ -n "$entry" ]]; do
  [[ "$entry" =~ $release_checksum_pattern ]] || release_error 'Invalid CLI checksum entry'
  digest=${BASH_REMATCH[1]}
  name=${BASH_REMATCH[2]}
  case "$name" in
    checksums.txt|checksums.txt.sigstore.json) release_error "Reserved release filename: $name" ;;
  esac
  stage_file "dist/$name" "$name"
  [[ $(release_sha256 "$verified/$name") == "$digest" ]] || release_error "CLI checksum mismatch: $name"
  printf '%s  %s\n' "$digest" "$name" >> "$pending"
done < dist/checksums.txt
[[ -s "$pending" ]] || release_error 'No CLI files in checksum list'

if [[ -n "${DESKTOP_VERSION:-}" ]]; then
  [[ "v$DESKTOP_VERSION" == "$RELEASE_TAG" && "$DESKTOP_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
    release_error 'Invalid desktop release version'
  desktop="$RUNNER_TEMP/bearforge-desktop-download"
  [[ -d "$desktop" && ! -L "$desktop" ]] || release_error 'Missing Windows artifact directory'
  prefix="bearforge-desktop_${DESKTOP_VERSION}_windows_amd64"
  expected=("$prefix.cer" "$prefix.sbom.cdx.json" "${prefix}_setup.exe")
  shopt -s nullglob dotglob
  downloaded=("$desktop"/*)
  [[ ${#downloaded[@]} -eq ${#expected[@]} ]] || release_error "Expected exactly ${#expected[@]} Windows release files"
  for name in "${expected[@]}"; do
    stage_file "$desktop/$name" "$name"
    digest=$(release_sha256 "$verified/$name")
    gh attestation verify "$verified/$name" --repo "$GH_REPO" \
      --signer-workflow "$GH_REPO/.github/workflows/release.yml" \
      --source-ref "$GITHUB_REF" --source-digest "$RELEASE_COMMIT" --format json |
      jq -e --arg name "$name" --arg digest "$digest" '
        any(.[].verificationResult.statement.subject[];
          .name == $name and .digest.sha256 == $digest)' >/dev/null ||
      release_error "Windows provenance verification failed: $name"
    printf '%s  %s\n' "$digest" "$name" >> "$pending"
  done
fi

checksums="$verified/checksums.txt"
bundle="$checksums.sigstore.json"
sort -k2,2 "$pending" > "$checksums"
cosign sign-blob --yes --bundle "$bundle" "$checksums"
cosign verify-blob --bundle "$bundle" --certificate-identity "$SIGNING_IDENTITY" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com "$checksums"

# Keep an explicit inventory for both consumers of the verified copies. Only
# safe basenames reach the upload-artifact path input, which accepts globs.
paths="$RUNNER_TEMP/bearforge-release-paths"
assets="$RUNNER_TEMP/bearforge-release-assets.tsv"
: > "$paths"
: > "$assets"
while IFS= read -r entry; do
  [[ "$entry" =~ $release_checksum_pattern ]] || release_error 'Invalid signed checksum entry'
  digest=${BASH_REMATCH[1]}
  name=${BASH_REMATCH[2]}
  path="$verified/$name"
  [[ $(release_sha256 "$path") == "$digest" ]] || release_error "Staged checksum mismatch: $name"
  printf '%s\n' "$path" >> "$paths"
  printf '%s\tuploaded\tsha256:%s\n' "$name" "$digest" >> "$assets"
done < "$checksums"
for path in "$checksums" "$bundle"; do
  printf '%s\n' "$path" >> "$paths"
  release_asset_row "$path" >> "$assets"
done
{
  echo 'paths<<EOF'
  cat "$paths"
  echo 'EOF'
} >> "$GITHUB_OUTPUT"
