# Shared by release preflight, staging and publishing.
export LC_ALL=C

release_error() {
  printf '%s\n' "$*" >&2
  exit 1
}

release_tag_metadata() {
  local kind=$1 tag=$2 core pattern without_metadata part component
  local number='(0|[1-9][0-9]*)' identifier='[0-9A-Za-z-]+'
  local -a identifiers components
  core="${number}\.${number}\.${number}"
  release_desktop_version=
  release_make_latest=false

  case "$kind" in
    cli)
      # Match the version grammar enforced by internal/release.ValidVersion.
      pattern="^v${core}(-${identifier}(\.${identifier})*)?(\+${identifier}(\.${identifier})*)?$"
      [[ "$tag" =~ $pattern ]] || release_error 'Expected a CLI semantic version tag such as v0.2.0.'
      without_metadata=${tag%%+*}
      if [[ "$without_metadata" == *-* ]]; then
        IFS=. read -r -a identifiers <<< "${without_metadata#*-}"
        for part in "${identifiers[@]}"; do
          [[ ! "$part" =~ ^0[0-9]+$ ]] || release_error 'A numeric prerelease identifier cannot have leading zeroes.'
        done
      fi
      if [[ "$tag" =~ ^v${core}$ ]]; then
        release_make_latest=true
      fi
      ;;
    desktop)
      [[ "$tag" =~ ^desktop-v${core}$ ]] || release_error 'Expected a desktop version tag such as desktop-v0.2.0.'
      release_desktop_version=${tag#desktop-v}
      IFS=. read -r -a components <<< "$release_desktop_version"
      for component in "${components[@]}"; do
        if [[ ${#component} -gt 5 || ( ${#component} -eq 5 && "$component" > 65535 ) ]]; then
          release_error 'Desktop tag version components must be between 0 and 65535 for the Windows installer.'
        fi
      done
      ;;
    *) release_error 'Expected RELEASE_KIND to be cli or desktop.' ;;
  esac
}

release_validate_inputs() {
  release_tag_metadata "${RELEASE_KIND:-}" "${RELEASE_TAG:-}"
  [[ "${DESKTOP_VERSION:-}" == "$release_desktop_version" ]] || release_error 'Invalid desktop release version.'
  [[ "${GITHUB_REF:-}" == "refs/tags/$RELEASE_TAG" ]] || release_error 'Expected a release tag ref.'
  [[ "${RELEASE_COMMIT:-}" =~ ^[0-9a-f]{40}$ ]] || release_error 'Expected a release commit SHA.'
}

release_sha256() {
  local output
  if command -v sha256sum >/dev/null 2>&1; then
    output=$(sha256sum < "$1") || return
  else
    output=$(shasum -a 256 < "$1") || return
  fi
  printf '%s\n' "${output%% *}"
}

release_asset_row() {
  local digest
  digest=$(release_sha256 "$1") || return
  printf '%s\tuploaded\tsha256:%s\n' "${1##*/}" "$digest"
}

release_checksum_pattern='^([a-f0-9]{64})  ([A-Za-z0-9][A-Za-z0-9.+_-]*)$'
