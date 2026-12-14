# Build and verify Bearforge releases

The CLI and Windows desktop app have independent release tags and workflows. Both publish to the same GitHub Releases page, and both require the tag to identify a commit merged into `main`. The **Latest** label is reserved for stable CLI releases. Use **Find a release** to search for `desktop-v` or a specific tag such as `tag:v1.2.0` or `tag:desktop-v0.1.0`. [GitHub Releases](https://github.com/devjvao/bearforge/releases) · [Search release tags](https://docs.github.com/en/repositories/releasing-projects-on-github/searching-a-repositorys-releases)

| Product | Tag and version | Workflow |
| --- | --- | --- |
| CLI and terminal dashboard | `vX.Y.Z` for stable CLI releases, plus supported prerelease and build-metadata tags. This tag series supplies versions for the `github.com/devjvao/bearforge` Go module. | [CLI release](../.github/workflows/release.yml) |
| Windows x64 desktop app | Strict `desktop-vX.Y.Z`. The tag `desktop-v0.1.0` builds desktop version `0.1.0`. | [Desktop release](../.github/workflows/desktop-release.yml) |

The CLI workflow gates publication on Go CI and the disposable 60-repository validation. The desktop workflow gates publication on desktop CI and the Windows packaging, signing, installer smoke test and asset verification checks. Each workflow handles its own release for the triggering tag.

The CLI release build runs on macOS with the exact Go version pinned in `go.mod`, `-trimpath`, `-mod=readonly` and `-buildvcs=false`. It injects the version, commit and dirty state explicitly. Darwin builds enable cgo and link Apple's Security.framework for saved Keychain credentials. Linux and Windows builds use pure Go. The workflow records the selected Apple clang and macOS SDK versions and paths. Production source must be clean and the version must match a tag at HEAD. The CLI archives use the commit timestamp and fixed archive metadata. [CLI source build instructions](development/README.md#build-from-source)

## Artifacts

| Product | Asset | Contents |
| --- | --- | --- |
| CLI | Archives | Linux and macOS `.tar.gz` and Windows `.zip`, for amd64 and arm64. Each contains the executable, documentation, MIT license and a CycloneDX SBOM derived from the linked Go modules. |
| CLI | Metadata | Standalone SBOM for each CLI binary and `manifest.json`, which records the source commit, dirty/snapshot status, toolchain, targets and binary hashes. |
| Desktop | `bearforge-desktop_X.Y.Z_windows_amd64_setup.exe` | Per-user NSIS installer for Windows x64 with a self-signed Authenticode signature. It includes the MIT license and vendored frontend notices. |
| Desktop | `bearforge-desktop_X.Y.Z_windows_amd64.sbom.cdx.json` | CycloneDX inventory of Cargo dependencies for the Windows x64 build. Its `bearforge:release-version` property records the desktop release version alongside the Cargo crate version. |
| Desktop | `bearforge-desktop_X.Y.Z_windows_amd64.cer` | Public DER certificate matching the installer signer. |

The desktop app requires Git 2.40 or later on `PATH` and the Microsoft Edge WebView2 Runtime. If the runtime is missing, the installer downloads it and needs an internet connection. Automatic recreation of a missing checkout requires Git 2.46 or later. [Desktop installation guide](../desktop/README.md#install-on-windows)

Each workflow signs its own sorted `checksums.txt` with Cosign and GitHub OIDC, verifies the `checksums.txt.sigstore.json` bundle, and checks the staged hashes again. The retained CI artifact and GitHub release for that tag contain the verified product files, the checksums and the signature bundle. GitHub build provenance attestations cover the checksummed files. [Sigstore signing](https://docs.sigstore.dev/cosign/signing/signing_with_blobs/) · [GitHub artifact attestations](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations)

## Verify before extracting or installing

Download your files, `checksums.txt` and `checksums.txt.sigstore.json` from the same product release. Install Cosign from a trusted source and check the certificate against the exact workflow and tag. The CLI uses `release.yml@refs/tags/vX.Y.Z`. The desktop uses `desktop-release.yml@refs/tags/desktop-vX.Y.Z`. The POSIX example uses CLI tag `v0.2.0`. Substitute the tag and filename for your CLI download. [GitHub Releases](https://github.com/devjvao/bearforge/releases)

```sh
archive='bearforge_0.2.0_linux_amd64.tar.gz'  # Set this to your downloaded archive.
cosign verify-blob --bundle checksums.txt.sigstore.json \
  --certificate-identity 'https://github.com/devjvao/bearforge/.github/workflows/release.yml@refs/tags/v0.2.0' \
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \
  checksums.txt &&
entry=$(awk -v file="$archive" '$2 == file { line=$0; n++ } END { if (n != 1) exit 1; print line }' checksums.txt) &&
printf '%s\n' "$entry" | sha256sum --check -
```

On macOS, set `archive` to the downloaded Darwin filename and replace `sha256sum --check -` with `shasum -a 256 -c -`.

The PowerShell example verifies the Windows installer and its public certificate for `desktop-v0.1.0`. For a different desktop release, use its tag and filenames. For a Windows CLI ZIP, set `$workflow = 'release.yml'`, set `$tag` to the CLI tag, and set `$fileNames` to the exact ZIP filename, such as `@('bearforge_0.2.0_windows_amd64.zip')` for `v0.2.0`. Set `$fileNames` to the exact SBOM filename to verify a standalone SBOM from either product.

```powershell
$tag = 'desktop-v0.1.0'
$workflow = 'desktop-release.yml'
$name = 'bearforge-desktop_0.1.0_windows_amd64'
$installer = "${name}_setup.exe"
$cer = "$name.cer"
$fileNames = @($installer, $cer)
cosign verify-blob --bundle checksums.txt.sigstore.json `
  --certificate-identity "https://github.com/devjvao/bearforge/.github/workflows/$workflow@refs/tags/$tag" `
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' checksums.txt
if ($LASTEXITCODE -ne 0) { throw 'Signature verification failed' }
foreach ($fileName in $fileNames) {
  $entries = @(Get-Content -LiteralPath checksums.txt -ErrorAction Stop |
    Where-Object { ($_ -split '  ', 2)[1] -ceq $fileName })
  if ($entries.Count -ne 1) { throw "Missing or duplicate signed checksum for $fileName" }
  $actual = (Get-FileHash -LiteralPath $fileName -Algorithm SHA256 -ErrorAction Stop).Hash
  $expected = ($entries[0] -split '  ', 2)[0]
  if ($actual -ne $expected) { throw "Checksum mismatch for $fileName" }
}
```

To verify build provenance, run `gh attestation verify FILE --repo devjvao/bearforge --signer-workflow devjvao/bearforge/.github/workflows/WORKFLOW --source-ref refs/tags/TAG`. Substitute the exact download filename, workflow and tag for the product. [GitHub CLI attestation verification](https://cli.github.com/manual/gh_attestation_verify) · [Sigstore verification](https://docs.sigstore.dev/cosign/verifying/verify/)

### Verify the Windows installer

First run the PowerShell checksum verification above for both the installer and its matching `.cer`. Continue in the same PowerShell session. Use the SHA-256 fingerprint you previously recorded or obtained from the maintainer through a trusted channel.

If you choose to trust the verified signing identity for your Windows account, run this check and import. It adds the certificate to your Trusted Root Certification Authorities store, allowing Windows to trust code signed by that identity for your account. Import it once per signing certificate. [Microsoft certificate import](https://learn.microsoft.com/en-us/powershell/module/pki/import-certificate)

```powershell
$fingerprint = (Read-Host 'Known certificate SHA-256 fingerprint').Trim()
if ($fingerprint -notmatch '^[0-9a-fA-F]{64}$') { throw 'Enter a 64-digit SHA-256 fingerprint' }
$downloaded = (Get-FileHash -LiteralPath $cer -Algorithm SHA256 -ErrorAction Stop).Hash
if ($downloaded -ne $fingerprint) { throw 'Certificate fingerprint mismatch' }
Import-Certificate -FilePath $cer -CertStoreLocation 'Cert:\CurrentUser\Root' -ErrorAction Stop | Out-Null
```

Verify the installer's Authenticode signature and compare its signer with the known fingerprint before running it. These signatures have no timestamp and rely on the certificate's current validity. Microsoft Defender SmartScreen may still show a warning. [Microsoft Authenticode verification](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.security/get-authenticodesignature) · [Microsoft SmartScreen reputation](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation)

```powershell
$signature = Get-AuthenticodeSignature -LiteralPath $installer -ErrorAction Stop
if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
    $null -eq $signature.SignerCertificate) {
  throw "Installer Authenticode verification failed ($($signature.Status))"
}
$sha256 = [Security.Cryptography.SHA256]::Create()
try {
  $signer = [BitConverter]::ToString($sha256.ComputeHash($signature.SignerCertificate.RawData)).Replace('-', '')
  if ($signer -ne $fingerprint) { throw 'Installer signer fingerprint mismatch' }
} finally {
  $sha256.Dispose()
}
```

## Local snapshot and reproducibility checks

The release helper builds CLI artifacts locally. Building all six default targets requires a macOS host with Apple clang and the macOS SDK selected through `xcode-select` to support saved authentication on Darwin. Use a new or empty output directory for each run.

```sh
go run ./cmd/release --snapshot --version v0.2.0-snapshot --out .tmp/release-one
go run ./cmd/release --snapshot --version v0.2.0-snapshot --out .tmp/release-two
```

Compare both `checksums.txt` files. The Go CLI release helper produces byte-for-byte identical artifacts with identical source, toolchain, targets and inputs. Darwin reproducibility also requires the same Apple clang, selected SDK and runner image recorded by the build run. The helper fixes the compiler to `/usr/bin/clang`, controls cgo flags and discards inherited compiler/SDK overrides. On Linux or Windows, add `--targets windows/amd64,linux/amd64` to each command for a supported local smoke build. Snapshot mode allows dirty source or a different supported Go patch and records both in the manifest. Snapshots carry no production signature bundle. Native CI checks behavior on each platform.

`bearforge version --json` reports the injected version, commit, dirty state, actual Go toolchain and platform. Production rebuilds need a clean tagged checkout and the exact Go version pinned in `go.mod`. CI and release workflows read that version directly from `go.mod`.

## Preview the desktop installer

Run **Desktop package preview** manually in GitHub Actions on the ref you want to test. Download the unsigned installer and Cargo SBOM from the `desktop-windows-amd64-unsigned` workflow artifact. [Desktop package preview](../.github/workflows/desktop-package-preview.yml) · [Downloading workflow artifacts](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/download-workflow-artifacts)

## Configure Windows signing

In the repository's **Settings → Environments**, create `desktop-signing`. Under **Deployment branches and tags**, choose **Selected branches and tags** and add the tag rule `desktop-v[0-9]*`. The desktop release job validates the version and confirms that the tagged commit is on `main`. [GitHub Actions environments](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments)

Prepare a dedicated self-signed RSA leaf certificate with the code-signing extended key usage and digital-signature key usage. Reuse the same signing identity across releases. Store its private key in a password-protected PFX that contains one signing certificate. The following PowerShell example creates the certificate and exports a PFX to a private directory outside the checkout. Keep the PFX and its Base64 encoding private. [Microsoft certificate creation](https://learn.microsoft.com/en-us/powershell/module/pki/new-selfsignedcertificate) · [Microsoft PFX export](https://learn.microsoft.com/en-us/powershell/module/pki/export-pfxcertificate)

```powershell
$privateDirectory = Join-Path $env:LOCALAPPDATA 'BearforgeReleaseSigning'
New-Item -ItemType Directory -Path $privateDirectory -Force -ErrorAction Stop | Out-Null
$pfx = Join-Path $privateDirectory 'bearforge-desktop.pfx'
$cer = Join-Path $privateDirectory 'bearforge-desktop.cer'
if (Test-Path -LiteralPath $pfx) { throw 'The release PFX already exists' }
$password = Read-Host 'Release PFX password' -AsSecureString
$certificate = New-SelfSignedCertificate -Type CodeSigningCert `
  -Subject 'CN=Bearforge Desktop' -CertStoreLocation 'Cert:\CurrentUser\My' `
  -KeyAlgorithm RSA -KeyLength 3072 -KeyUsage DigitalSignature -HashAlgorithm SHA256 `
  -KeyExportPolicy ExportableEncrypted -ErrorAction Stop
Export-PfxCertificate -Cert $certificate -FilePath $pfx -Password $password `
  -ChainOption EndEntityCertOnly -NoProperties -NoClobber -CryptoAlgorithmOption AES256_SHA256 `
  -ErrorAction Stop | Out-Null
```

To use an existing signing identity, set `$pfx` to that file and enter its password in `$password`. Export the public certificate from the PFX and record the SHA-256 of the exact DER bytes. Share this fingerprint with people who install the app through a trusted channel. [Microsoft certificate export](https://learn.microsoft.com/en-us/powershell/module/pki/export-certificate)

```powershell
$pfxData = Get-PfxData -FilePath $pfx -Password $password -ErrorAction Stop
$certificates = @($pfxData.EndEntityCertificates)
if ($certificates.Count -ne 1) { throw 'Expected one signing certificate in the release PFX' }
Export-Certificate -Cert $certificates[0] -FilePath $cer -Type CERT -Force -ErrorAction Stop | Out-Null
$fingerprint = (Get-FileHash -LiteralPath $cer -Algorithm SHA256 -ErrorAction Stop).Hash
$fingerprint
```

Add the two environment secrets and the variable in `desktop-signing`.

| Name | Type | Value |
| --- | --- | --- |
| `DESKTOP_SIGNING_PFX_BASE64` | Secret | Base64-encoded PFX for the dedicated signing identity. |
| `DESKTOP_SIGNING_PFX_PASSWORD` | Secret | Password for that PFX. |
| `DESKTOP_SIGNING_CERT_SHA256` | Variable | SHA-256 fingerprint of the exported DER `.cer`. |

With authenticated GitHub CLI, send the encoded PFX over standard input so its contents stay out of command arguments. Enter the PFX password as an environment secret in GitHub. [GitHub CLI secrets](https://cli.github.com/manual/gh_secret_set) · [GitHub CLI variables](https://cli.github.com/manual/gh_variable_set)

```powershell
$repository = 'devjvao/bearforge'
$environment = 'desktop-signing'
[Convert]::ToBase64String([IO.File]::ReadAllBytes($pfx)) |
  gh secret set DESKTOP_SIGNING_PFX_BASE64 --repo $repository --env $environment
if ($LASTEXITCODE -ne 0) { throw 'Could not save the release PFX' }
gh variable set DESKTOP_SIGNING_CERT_SHA256 --repo $repository --env $environment --body $fingerprint
if ($LASTEXITCODE -ne 0) { throw 'Could not save the release certificate fingerprint' }
```

The Windows job matches the PFX certificate to the pinned SHA-256, signs locally on the hosted runner, then removes the private key before the install smoke test. It verifies the same signer on the installer, installed executable and uninstaller. The published `.cer` contains the public certificate only. Before the certificate expires, replace the two secrets and the fingerprint together and communicate the new fingerprint through the same trusted channel.

## Publish a version

For a broader rehearsal, use a clean Windows VM to test WebView2 installation, create and reopen a workspace, clone a disposable local Git repository, upgrade between test versions, and uninstall while preserving the workspace. A disposable repository with a test identity can also exercise tagged signing and draft publication.

After review and merge, choose an unused tag for the product you are releasing and push that tag on the merged commit. Use a CLI tag such as `v1.2.0` for the Go module and CLI artifacts. Use a desktop tag such as `desktop-v0.1.0` for the Windows installer, desktop SBOM and public certificate. Each numeric desktop version component must fit in the Windows range from 0 through 65535.

The product's workflow checks that the remote tag resolves to the built commit and that the tag has no existing release or draft. It uploads the verified assets to a draft, compares their names, upload states and GitHub-reported SHA-256 digests against the local files, and rechecks the tag before publishing. Stable CLI releases set GitHub's **Latest** label. Desktop releases publish with `make_latest=false`.

Independently verify a downloaded archive against its CLI release's signed checksums. For a desktop release, verify the installer and public certificate against its own signed checksums, and verify Authenticode before announcing the release.

### Recover an interrupted draft

1. Review the failed run in the CLI or desktop release workflow for the exact tag that failed. Confirm that the corresponding GitHub release is still a draft and inspect its assets.
2. Fix the cause of the failure and delete only that incomplete draft, preserving its remote tag. With GitHub CLI, run `gh release delete TAG` without `--cleanup-tag`. Use the full tag, including `desktop-v` for a desktop draft. [GitHub CLI release deletion](https://cli.github.com/manual/gh_release_delete)
3. Confirm that the remote tag still identifies the built commit and rerun that product's failed workflow for the same tag.

The disposable scale test exercises the release gate with local fixtures. Company private-repository validation was deferred until after Phase 2 is merged.
