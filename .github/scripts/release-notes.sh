#!/usr/bin/env sh
set -eu

case "${RELEASE_KIND:-}" in
  desktop)
    printf 'For Bearforge Desktop on Windows x64, download `bearforge-desktop_%s_windows_amd64_setup.exe` and `bearforge-desktop_%s_windows_amd64.cer`, its public signing certificate.\n\n' "$DESKTOP_VERSION" "$DESKTOP_VERSION"
    printf 'Download `checksums.txt` and `checksums.txt.sigstore.json` from this release. Use Cosign to verify the workflow identity `%s`, then check the installer and certificate hashes against the signed list.\n\n' "$SIGNING_IDENTITY"
    printf 'The installer is self-signed. Compare the certificate SHA-256 fingerprint with a value from a trusted channel before importing it. Verify the installer Authenticode signature before running it. See docs/releases.md for the Windows verification and certificate trust steps.\n\n'
    printf 'The per-user installer uses WebView2 and can download it when needed. Bearforge Desktop uses Git 2.40 or later on PATH.\n'
    exit 0
    ;;
  cli) ;;
  *) printf 'Expected RELEASE_KIND to be cli or desktop.\n' >&2; exit 1 ;;
esac

printf 'Download a CLI archive for your platform, checksums.txt and checksums.txt.sigstore.json.\n\n'
printf 'Verify the workflow signature before checking the hash of your download.\n\n```sh\n'
printf "archive='bearforge_%s_linux_amd64.tar.gz'  # Set this to your downloaded archive.\n" "${RELEASE_TAG#v}"
printf 'cosign verify-blob --bundle checksums.txt.sigstore.json --certificate-identity "%s" --certificate-oidc-issuer https://token.actions.githubusercontent.com checksums.txt &&\n' "$SIGNING_IDENTITY"
cat <<'VERIFY'
entry=$(awk -v file="$archive" '$2 == file { line=$0; n++ } END { if (n != 1) exit 1; print line }' checksums.txt) &&
printf '%s\n' "$entry" | sha256sum --check -
```

On macOS, select the Darwin archive and use `shasum -a 256 -c -` for the checksum command.

The CLI archives include onboarding, release verification, the license and a binary-derived CycloneDX SBOM. See docs/releases.md for installation and verification on Windows.
VERIFY
