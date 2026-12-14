using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates

function Assert-DesktopSigningRunner {
    if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
        $env:RUNNER_OS -cne 'Windows') {
        throw 'SelfSigned mode requires a GitHub-hosted Windows runner.'
    }
}

function Read-DesktopSigningIdentity {
    $base64 = $env:DESKTOP_SIGNING_PFX_BASE64
    $password = $env:DESKTOP_SIGNING_PFX_PASSWORD
    # Keep the PFX and password out of the environment inherited by every child process.
    $env:DESKTOP_SIGNING_PFX_BASE64 = $null
    $env:DESKTOP_SIGNING_PFX_PASSWORD = $null
    $thumbprint = $env:DESKTOP_SIGNING_CERT_SHA256
    if ($thumbprint -notmatch '\A[0-9a-f]{64}\z') {
        throw 'DESKTOP_SIGNING_CERT_SHA256 must be the 64-digit SHA-256 hash of the public DER certificate.'
    }
    if ($base64 -cnotmatch '\A[A-Za-z0-9+/]+={0,2}\z' -or [string]::IsNullOrWhiteSpace($password)) {
        throw 'SelfSigned mode requires DESKTOP_SIGNING_PFX_BASE64 and DESKTOP_SIGNING_PFX_PASSWORD.'
    }

    $pfx = $null
    $identity = $null
    $certificates = [X509Certificate2Collection]::new()
    try {
        try {
            $pfx = [Convert]::FromBase64String($base64)
            if ([X509Certificate2]::GetCertContentType($pfx) -ne [X509ContentType]::Pfx) {
                throw 'Expected a PKCS#12 file.'
            }
            $certificates.Import($pfx, $password, [X509KeyStorageFlags]::EphemeralKeySet)
        } catch {
            throw 'Could not open the desktop signing PFX with the configured password.'
        }
        if ($certificates.Count -ne 1 -or !$certificates[0].HasPrivateKey) {
            throw 'The desktop signing PFX must contain one certificate and its private key.'
        }
        $certificate = $certificates[0]
        $der = $certificate.RawData
        $sha256 = [SHA256]::Create()
        try {
            $hash = [BitConverter]::ToString($sha256.ComputeHash($der)).Replace('-', '')
        } finally {
            $sha256.Dispose()
        }
        if ($hash -ne $thumbprint) {
            throw 'The desktop signing PFX certificate does not match DESKTOP_SIGNING_CERT_SHA256.'
        }
        $now = [DateTime]::UtcNow
        if ($now -lt $certificate.NotBefore.ToUniversalTime() -or $now -ge $certificate.NotAfter.ToUniversalTime()) {
            throw 'The desktop signing certificate is outside its validity period.'
        }
        $usage = $certificate.Extensions['2.5.29.15']
        $eku = $certificate.Extensions['2.5.29.37']
        $constraints = $certificate.Extensions['2.5.29.19']
        if ($null -eq $usage -or $usage.KeyUsages -ne [X509KeyUsageFlags]::DigitalSignature -or
            $null -eq $eku -or $eku.EnhancedKeyUsages.Count -ne 1 -or
            $eku.EnhancedKeyUsages[0].Value -ne '1.3.6.1.5.5.7.3.3' -or
            ($null -ne $constraints -and $constraints.CertificateAuthority) -or
            $null -ne $certificate.Extensions['2.5.29.10']) {
            throw 'The certificate must be dedicated to code signing and must not be a CA.'
        }

        if (!('BearforgeSigningCertificate' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class BearforgeSigningCertificate
{
    [DllImport("crypt32.dll")]
    private static extern bool CryptVerifyCertificateSignatureEx(IntPtr provider, uint encoding,
        uint subjectType, IntPtr subject, uint issuerType, IntPtr issuer, uint flags, IntPtr extra);

    public static bool VerifySelfSignature(IntPtr certificate)
    {
        return CryptVerifyCertificateSignatureEx(IntPtr.Zero, 1 /* X509_ASN_ENCODING */,
            2 /* SUBJECT_CERT */, certificate, 2 /* ISSUER_CERT */, certificate, 0, IntPtr.Zero);
    }
}
'@
        }
        if ([Convert]::ToBase64String($certificate.SubjectName.RawData) -cne
            [Convert]::ToBase64String($certificate.IssuerName.RawData) -or
            ![BearforgeSigningCertificate]::VerifySelfSignature($certificate.Handle)) {
            throw 'The desktop signing certificate must be self-signed.'
        }
        $identity = [pscustomobject]@{
            Der = $der
            Thumbprint = $certificate.Thumbprint
            Pfx = $pfx
            Password = ConvertTo-SecureString $password -AsPlainText -Force
        }
        return $identity
    } finally {
        foreach ($certificate in $certificates) {
            $certificate.Dispose()
        }
        if ($null -eq $identity -and $null -ne $pfx) {
            [Array]::Clear($pfx, 0, $pfx.Length)
        }
    }
}

function Clear-DesktopSigningIdentity {
    param($Identity)
    if ($null -ne $Identity.Pfx) {
        [Array]::Clear($Identity.Pfx, 0, $Identity.Pfx.Length)
        $Identity.Pfx = $null
        $Identity.Password.Dispose()
        $Identity.Password = $null
    }
}

function Remove-DesktopSigningKey {
    param($Session)
    try {
        if ($Session.KeyInStore) {
            $entry = "Cert:\CurrentUser\My\$($Session.Thumbprint)"
            if (Test-Path -LiteralPath $entry) {
                Remove-Item -LiteralPath $entry -DeleteKey
            }
            $Session.KeyInStore = $false
        }
    } finally {
        if ($null -ne $Session.Certificate) {
            $Session.Certificate.Dispose()
            $Session.Certificate = $null
        }
    }
}

function Remove-DesktopSigningSession {
    param($Session)
    $failures = @()
    try {
        Remove-DesktopSigningKey $Session
    } catch {
        $failures += 'CurrentUser My'
    }
    if ($Session.RootInStore) {
        try {
            $entry = "Cert:\LocalMachine\Root\$($Session.Thumbprint)"
            if (Test-Path -LiteralPath $entry) {
                Remove-Item -LiteralPath $entry
            }
            $Session.RootInStore = $false
        } catch {
            $failures += 'LocalMachine Root'
        }
    }
    if ($failures.Count -ne 0) {
        throw "Could not clean up the temporary desktop signing identity in $($failures -join ', ')."
    }
}

function New-DesktopSigningSession {
    param($Identity, [string]$PublicCertificatePath)
    Assert-DesktopSigningRunner
    $personalEntry = "Cert:\CurrentUser\My\$($Identity.Thumbprint)"
    $rootEntry = "Cert:\LocalMachine\Root\$($Identity.Thumbprint)"
    foreach ($entry in @($personalEntry, $rootEntry, "Cert:\CurrentUser\Root\$($Identity.Thumbprint)")) {
        if (Test-Path -LiteralPath $entry) {
            throw "A matching signing certificate already exists at $entry. Use a fresh runner."
        }
    }

    # Omit Exportable and PersistKeySet. The key is available to SignTool while the
    # certificate is live and its container is released even if adding it to My fails.
    try {
        $certificate = [X509Certificate2]::new($Identity.Pfx, $Identity.Password, [X509KeyStorageFlags]::UserKeySet)
    } finally {
        Clear-DesktopSigningIdentity $Identity
    }

    $session = [pscustomobject]@{
        Certificate = $certificate
        Thumbprint = $Identity.Thumbprint
        KeyInStore = $false
        RootInStore = $false
    }
    try {
        $my = [X509Store]::new([StoreName]::My, [StoreLocation]::CurrentUser)
        try {
            $my.Open([OpenFlags]::ReadWrite)
            $session.KeyInStore = $true
            $my.Add($certificate)
        } finally {
            $my.Dispose()
        }

        [IO.File]::WriteAllBytes($PublicCertificatePath, $Identity.Der)
        # The hosted Windows runner is an administrator. A CurrentUser Root
        # import prompts for consent, so use its temporary machine trust store.
        $session.RootInStore = $true
        & "$env:SystemRoot\System32\certutil.exe" -f -addstore Root $PublicCertificatePath | Write-Host
        Assert-ExitCode 'Signing certificate import into the runner LocalMachine Root store' $LASTEXITCODE
        $expectedDer = [Convert]::ToBase64String($Identity.Der)
        foreach ($entry in @($personalEntry, $rootEntry)) {
            $stored = Get-Item -LiteralPath $entry
            try {
                if ([Convert]::ToBase64String($stored.RawData) -cne $expectedDer) {
                    throw "The installed certificate at $entry does not match the pinned signing certificate."
                }
            } finally {
                $stored.Dispose()
            }
        }
        return $session
    } catch {
        Remove-DesktopSigningSession $session
        throw
    }
}
