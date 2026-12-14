[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutputDirectory)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$key = [System.Security.Cryptography.RSA]::Create(3072)
try {
    $request = [System.Security.Cryptography.X509Certificates.CertificateRequest]::new(
        'CN=Bearforge CI rehearsal only',
        $key,
        [System.Security.Cryptography.HashAlgorithmName]::SHA256,
        [System.Security.Cryptography.RSASignaturePadding]::Pkcs1
    )
    $request.CertificateExtensions.Add(
        [System.Security.Cryptography.X509Certificates.X509BasicConstraintsExtension]::new($false, $false, 0, $true)
    )
    $request.CertificateExtensions.Add(
        [System.Security.Cryptography.X509Certificates.X509KeyUsageExtension]::new(
            [System.Security.Cryptography.X509Certificates.X509KeyUsageFlags]::DigitalSignature, $true
        )
    )
    $purposes = [System.Security.Cryptography.OidCollection]::new()
    [void]$purposes.Add([System.Security.Cryptography.Oid]::new('1.3.6.1.5.5.7.3.3'))
    $request.CertificateExtensions.Add(
        [System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($purposes, $true)
    )
    $certificate = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddMinutes(-5), [DateTimeOffset]::UtcNow.AddDays(7))
    try {
        $certificatePin = $certificate.GetCertHashString([System.Security.Cryptography.HashAlgorithmName]::SHA256)
        $password = [Convert]::ToHexString([System.Security.Cryptography.RandomNumberGenerator]::GetBytes(24))
        $secretPfx = [Convert]::ToBase64String($certificate.Export(
            [System.Security.Cryptography.X509Certificates.X509ContentType]::Pfx, $password
        ))
        Write-Host "::add-mask::$secretPfx"
        Write-Host "::add-mask::$password"
        $storePaths = @('My', 'Root', 'TrustedPublisher') | ForEach-Object {
            "Cert:\CurrentUser\$_\$($certificate.Thumbprint)"
        }
        $env:DESKTOP_PREVIEW_PFX_BASE64 = $secretPfx
        $env:DESKTOP_PREVIEW_PFX_PASSWORD = $password
        $env:DESKTOP_PREVIEW_CERT_SHA256 = '0' * 64
        $invalidOutput = Join-Path $env:RUNNER_TEMP 'rejected-preview'
        $rejected = $false
        try {
            ./.github/scripts/package-desktop.ps1 -Version '0.0.1' -OutputDirectory $invalidOutput -Mode SelfSigned
        } catch {
            if ($_.Exception.Message -notmatch 'fingerprint|SHA-?256') { throw }
            $rejected = $true
        }
        if (!$rejected -or (Test-Path -LiteralPath $invalidOutput)) {
            throw 'The mismatched certificate did not fail before publishing files.'
        }
        foreach ($storePath in $storePaths) {
            if (Test-Path -LiteralPath $storePath) { throw 'The rejected certificate changed a Windows certificate store.' }
        }
        $env:DESKTOP_PREVIEW_PFX_BASE64 = $secretPfx
        $env:DESKTOP_PREVIEW_PFX_PASSWORD = $password
        $env:DESKTOP_PREVIEW_CERT_SHA256 = $certificatePin
        $script:installerLaunches = 0
        function Start-Process {
            [CmdletBinding()]
            param([string]$FilePath, [string[]]$ArgumentList, [string]$WindowStyle, [switch]$PassThru)
            if (Test-Path -LiteralPath $storePaths[0]) {
                throw 'A smoke test process would have access to the private signing key.'
            }
            $script:installerLaunches++
            Microsoft.PowerShell.Management\Start-Process @PSBoundParameters
        }
        ./.github/scripts/package-desktop.ps1 -Version '0.0.1' -OutputDirectory $OutputDirectory -Mode SelfSigned
        if ($script:installerLaunches -ne 3) {
            throw 'Expected install, launch, and uninstall to run without the private key present.'
        }
        $public = Join-Path $OutputDirectory 'bearforge-desktop_0.0.1_windows_amd64.cer'
        if ((Get-FileHash -LiteralPath $public -Algorithm SHA256).Hash -cne $certificatePin) {
            throw 'Published public certificate differs from the pinned signer.'
        }
        foreach ($storePath in $storePaths) {
            if (Test-Path -LiteralPath $storePath) { throw 'Temporary test certificates remain in a Windows certificate store.' }
        }
        Write-Host "Verified rehearsal certificate SHA-256 $certificatePin"
    } finally {
        $certificate.Dispose()
    }
} finally {
    Remove-Item Env:DESKTOP_PREVIEW_PFX_BASE64,Env:DESKTOP_PREVIEW_PFX_PASSWORD -ErrorAction SilentlyContinue
    $key.Dispose()
}
