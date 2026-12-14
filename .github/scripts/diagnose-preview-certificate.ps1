Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/desktop-preview-signing.ps1"

function Assert-ExitCode([string]$Step, [int]$Code) {
    if ($Code -ne 0) { throw "$Step failed with exit code $Code." }
}

$scratch = Join-Path $env:RUNNER_TEMP 'preview-cert-probe'
New-Item -ItemType Directory -Path $scratch | Out-Null
$source = Join-Path $scratch 'Hello.cs'
$binary = Join-Path $scratch 'Hello.exe'
[IO.File]::WriteAllText($source, 'public class Hello { public static void Main() {} }')
$compiler = "$env:windir/Microsoft.NET/Framework64/v4.0.30319/csc.exe"
& $compiler /nologo /target:exe "/out:$binary" $source
Assert-ExitCode 'Build test executable' $LASTEXITCODE
$sdk = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin'
$signTool = Get-ChildItem $sdk -Directory | Where-Object Name -Match '\A\d+\.\d+\.\d+\.\d+\z' |
    Sort-Object { [version]$_.Name } -Descending |
    ForEach-Object { Join-Path $_.FullName 'x64/signtool.exe' } | Where-Object { Test-Path $_ } | Select-Object -First 1

$identity = $null
$session = $null
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Bearforge Disposable Certificate Probe' `
    -CertStoreLocation 'Cert:/CurrentUser/My' -KeyExportPolicy ExportableEncrypted -KeyUsage DigitalSignature `
    -NotAfter (Get-Date).AddDays(1)
$raw = $cert.RawData
$password = [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(24))
$pfx = [Convert]::ToBase64String($cert.Export('Pfx', $password))
Write-Host "::add-mask::$pfx"
Write-Host "::add-mask::$password"
Remove-Item -LiteralPath "Cert:/CurrentUser/My/$($cert.Thumbprint)" -DeleteKey
$cert.Dispose()
try {
    $env:DESKTOP_PREVIEW_PFX_BASE64 = $pfx
    $env:DESKTOP_PREVIEW_PFX_PASSWORD = $password
    $env:DESKTOP_PREVIEW_CERT_SHA256 = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($raw))
    Write-Host 'Reading and pinning the certificate'
    $identity = Read-DesktopPreviewIdentity
    Write-Host 'Importing the certificate and trust'
    $session = New-DesktopPreviewSigningSession $identity (Join-Path $scratch 'probe.cer')
    Write-Host 'Signing fixture PE'
    & $signTool sign /fd SHA256 /s My /sha1 $identity.Thumbprint $binary
    Assert-ExitCode 'Sign PE' $LASTEXITCODE
    Write-Host 'Removing the private signing key'
    Remove-DesktopPreviewSigningKey $session
    if (Test-Path -LiteralPath "Cert:/CurrentUser/My/$($identity.Thumbprint)") { throw 'Signing key still present.' }
    Write-Host 'Verifying signature on the fixture after private key removal'
    & $signTool verify /pa /v $binary
    Assert-ExitCode 'Verify PE' $LASTEXITCODE
    $signature = Get-AuthenticodeSignature -LiteralPath $binary
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -cne $identity.Thumbprint) {
        throw 'Windows did not verify the pinned embedded signature.'
    }
} finally {
    if ($null -ne $session) { Remove-DesktopPreviewSigningSession $session }
    if ($null -ne $identity) { Clear-DesktopPreviewIdentity $identity }
}
if (Test-Path -LiteralPath "Cert:/LocalMachine/Root/$($identity.Thumbprint)") { throw 'Runner still trusts the probe certificate.' }
