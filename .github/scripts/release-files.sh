# Shared by the macOS staging and publishing steps.
export LC_ALL=C

release_error() {
  printf '%s\n' "$*" >&2
  exit 1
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
