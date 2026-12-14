[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$Version,
    [Parameter(Mandatory)]
    [string]$OutputDirectory,
    [Parameter(Mandatory)]
    [ValidateSet('Preview', 'SelfSigned', 'Release')]
    [string]$Mode
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$target = 'x86_64-pc-windows-msvc'
$rustVersion = '1.100.1'
$rustToolchain = "$rustVersion-$target"
$tauriVersion = '2.13.0'
$cycloneDxVersion = '0.5.9'
$productName = 'Bearforge Desktop'
$publisher = 'Bearforge'
$binaryName = 'bearforge-tauri'
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$productName"

function Assert-ExitCode {
    param([string]$Operation, [int]$ExitCode)
    if ($ExitCode -ne 0) {
        throw "$Operation failed with exit code $ExitCode."
    }
}

function Get-SignTool {
    $sdkBin = Join-Path ([Environment]::GetEnvironmentVariable('ProgramFiles(x86)')) 'Windows Kits\10\bin'
    foreach ($kit in (Get-ChildItem -LiteralPath $sdkBin -Directory |
            Where-Object Name -Match '\A\d+\.\d+\.\d+\.\d+\z' |
            Sort-Object { [version]$_.Name } -Descending)) {
        $tool = Join-Path $kit.FullName 'x64\signtool.exe'
        if (Test-Path -LiteralPath $tool -PathType Leaf) {
            return $tool
        }
    }
    throw 'SignTool from the Windows SDK is required for a signed desktop package.'
}

function Assert-PackageSignature {
    param([string]$Path)
    if ($Mode -ne 'Preview') {
        $verifyOptions = @('/pa')
        if ($Mode -eq 'Release') {
            $verifyOptions += '/tw'
        }
        $verification = & $signTool verify @verifyOptions /v $Path
        $exitCode = $LASTEXITCODE
        $verification | Write-Host
        Assert-ExitCode "SignTool verification of $Path" $exitCode
        if (($verification -join [Environment]::NewLine) -notmatch '\(sha256\):\s*[a-f0-9]{64}\b') {
            throw "SignTool did not verify a SHA-256 Authenticode signature on $Path."
        }
    }

    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($Mode -eq 'Preview') {
        if ($signature.Status -ne 'NotSigned') {
            throw "Expected an unsigned preview binary at $Path."
        }
        return
    }
    if ($Mode -eq 'SelfSigned') {
        if ($signature.Status -ne 'Valid' -or $signature.SignatureType -ne 'Authenticode' -or
            $null -eq $signature.SignerCertificate -or
            [Convert]::ToBase64String($signature.SignerCertificate.RawData) -cne
                [Convert]::ToBase64String($previewIdentity.Der)) {
            throw "Expected a valid embedded Authenticode signature from the pinned preview certificate on $Path."
        }
        return
    }
    if ($signature.Status -ne 'Valid' -or
        $null -eq $signature.SignerCertificate -or
        ![string]::Equals($signature.SignerCertificate.Subject, $signerSubject, [StringComparison]::Ordinal) -or
        $null -eq $signature.TimeStamperCertificate) {
        throw "Expected a valid timestamped Authenticode signature from the configured publisher on $Path."
    }
}

function Assert-ProductVersion {
    param([string]$Path)
    $metadata = [Diagnostics.FileVersionInfo]::GetVersionInfo($Path)
    if (![string]::Equals($metadata.ProductVersion, $Version, [StringComparison]::Ordinal) -or
        ![string]::Equals($metadata.ProductName, $productName, [StringComparison]::Ordinal)) {
        throw "Expected $productName $Version in the version resources at $Path."
    }
}

function Assert-EmptyOutputDirectory {
    param([string]$Path)
    if (Test-Path -LiteralPath $Path) {
        $item = Get-Item -LiteralPath $Path -Force
        if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-ChildItem -LiteralPath $Path -Force | Select-Object -First 1)) {
            throw "The output path must be an empty directory at $Path."
        }
    }
}

function Assert-X64Executable {
    param([string]$Path)
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) {
            throw "Missing executable header at $Path."
        }
        $reader.BaseStream.Position = 0x3C
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected an AMD64 executable at $Path."
        }
    } finally {
        $reader.Dispose()
    }
}

function Invoke-SilentInstaller {
    param([string]$Path, [string]$Arguments)
    $process = Start-Process -FilePath $Path -ArgumentList $Arguments -WindowStyle Hidden -PassThru
    try {
        if (!$process.WaitForExit(300000)) {
            $process.Kill()
            throw "Timed out running $Path."
        }
        Assert-ExitCode $Path $process.ExitCode
    } finally {
        $process.Dispose()
    }
}

function Test-InstalledApplication {
    param([string]$Executable)
    $application = Start-Process -FilePath $Executable -PassThru
    try {
        $timer = [Diagnostics.Stopwatch]::StartNew()
        while ($timer.Elapsed.TotalSeconds -lt 60) {
            $application.Refresh()
            if ($application.HasExited) {
                throw "$productName exited before opening a window with exit code $($application.ExitCode)."
            }
            if ($application.MainWindowHandle -ne [IntPtr]::Zero -and $application.MainWindowTitle -ceq $productName) {
                Write-Host "$productName opened its window."
                return
            }
            Start-Sleep -Milliseconds 250
        }
        throw "$productName did not open its window within 60 seconds."
    } finally {
        if (!$application.HasExited) {
            [void]$application.CloseMainWindow()
            if (!$application.WaitForExit(10000)) {
                $application.Kill()
                if (!$application.WaitForExit(10000)) {
                    throw "$productName did not exit after the smoke test."
                }
            }
        }
        $application.Dispose()
    }
}

function Test-Installer {
    param([string]$Installer, [string]$Scratch)
    $installDirectory = Join-Path $Scratch 'installed'
    $executable = Join-Path $installDirectory "$binaryName.exe"
    $uninstaller = Join-Path $installDirectory 'uninstall.exe'
    $uninstallCopy = Join-Path $Scratch 'uninstall.exe'

    Assert-PackageSignature $Installer
    Assert-ProductVersion $Installer
    if (Test-Path -LiteralPath $uninstallKey) {
        throw "Use a fresh Windows user profile for the installer smoke test. $productName is already registered."
    }
    try {
        # NSIS requires /D= last with an unquoted absolute path, including spaces.
        Invoke-SilentInstaller $Installer "/S /NS /D=$installDirectory"
        $entry = Get-ItemProperty -LiteralPath $uninstallKey
        if ($entry.DisplayName -cne $productName -or $entry.DisplayVersion -cne $Version -or
            $entry.Publisher -cne $publisher -or $entry.InstallLocation.Trim('"') -ne $installDirectory) {
            throw "Unexpected installed package metadata for $productName $Version."
        }
        Assert-X64Executable $executable
        Assert-ProductVersion $executable
        Assert-PackageSignature $executable
        foreach ($notice in @('LICENSE', 'web-awesome.LICENSES.txt')) {
            if (!(Test-Path -LiteralPath (Join-Path $installDirectory $notice) -PathType Leaf)) {
                throw "Expected the installed distribution to include $notice."
            }
        }
        Test-InstalledApplication $executable
    } finally {
        if (Test-Path -LiteralPath $uninstaller -PathType Leaf) {
            Assert-PackageSignature $uninstaller
            # Run the copy in place so NSIS reports the actual uninstaller's exit code.
            [IO.File]::Copy($uninstaller, $uninstallCopy)
            Invoke-SilentInstaller $uninstallCopy "/S _?=$installDirectory"
        }
        if ((Test-Path -LiteralPath $installDirectory) -or (Test-Path -LiteralPath $uninstallKey)) {
            throw "The $productName smoke-test installation was not fully removed."
        }
    }
}

function New-DesktopSbom {
    param([string]$Scratch, [string]$Destination)
    # cargo-cyclonedx writes beside the manifest and invokes metadata without --locked.
    # Give it the same package inputs in a disposable directory and check its lockfile.
    $manifestDirectory = Join-Path $Scratch 'sbom-source'
    [void][IO.Directory]::CreateDirectory($manifestDirectory)
    Copy-Item -LiteralPath @('Cargo.toml', 'Cargo.lock', 'build.rs', 'src') -Destination $manifestDirectory -Recurse
    $manifest = Join-Path $manifestDirectory 'Cargo.toml'
    $lockfile = Join-Path $manifestDirectory 'Cargo.lock'
    $lockHash = (Get-FileHash -LiteralPath $lockfile -Algorithm SHA256).Hash
    & cargo cyclonedx --format json --describe binaries --target $target --spec-version 1.5 --manifest-path $manifest
    Assert-ExitCode 'Cargo CycloneDX' $LASTEXITCODE
    if ((Get-FileHash -LiteralPath $lockfile -Algorithm SHA256).Hash -cne $lockHash) {
        throw 'Cargo CycloneDX changed the dependency lockfile.'
    }

    $bomFile = Join-Path $manifestDirectory "$($binaryName)_bin.cdx.json"
    $bom = Get-Content -LiteralPath $bomFile -Raw | ConvertFrom-Json
    if ($bom.bomFormat -cne 'CycloneDX' -or $bom.metadata.component.name -cne $binaryName) {
        throw 'Cargo CycloneDX did not generate a BOM for the expected desktop binary.'
    }
    $properties = @()
    if ($bom.metadata.PSObject.Properties['properties']) {
        $properties = @($bom.metadata.properties)
    }
    $properties += @{ name = 'bearforge:release-version'; value = $Version }
    $bom.metadata | Add-Member -MemberType NoteProperty -Name 'properties' -Value $properties -Force
    [IO.File]::WriteAllText($Destination, ($bom | ConvertTo-Json -Depth 100))
}

if ($Version -cnotmatch '\A(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}\z') {
    throw 'Use a numeric X.Y.Z version with no leading zeros and components in 0..65535.'
}
foreach ($part in $Version.Split('.')) {
    if ([int]$part -gt 65535) {
        throw 'Each Windows version component must be in 0..65535.'
    }
}

$signCommand = $env:BEARFORGE_WINDOWS_SIGN_COMMAND
$signerSubject = $env:BEARFORGE_WINDOWS_SIGNER_SUBJECT
if ($Mode -eq 'Release') {
    if ([string]::IsNullOrWhiteSpace($signCommand) -or [string]::IsNullOrWhiteSpace($signerSubject)) {
        throw 'Release mode requires BEARFORGE_WINDOWS_SIGN_COMMAND and BEARFORGE_WINDOWS_SIGNER_SUBJECT.'
    }
    if ($signCommand.TrimStart().StartsWith('{')) {
        try {
            $signCommand = ConvertFrom-Json -InputObject $signCommand
            if ($signCommand.cmd -isnot [string] -or [string]::IsNullOrWhiteSpace($signCommand.cmd) -or
                $signCommand.args -isnot [array] -or
                ($signCommand.args | Where-Object { $_ -isnot [string] })) {
                throw 'Invalid signing configuration.'
            }
        } catch {
            throw 'BEARFORGE_WINDOWS_SIGN_COMMAND must be a Tauri command or a JSON object with cmd and args.'
        }
        $signArguments = $signCommand.args
    } else {
        $signArguments = $signCommand.Split(' ') | Select-Object -Skip 1
    }
    if ($signArguments -cnotcontains '%1') {
        throw 'BEARFORGE_WINDOWS_SIGN_COMMAND must include a literal %1 as a separate argument.'
    }
} elseif ($Mode -eq 'SelfSigned') {
    . (Join-Path $PSScriptRoot 'desktop-preview-signing.ps1')
    Assert-DesktopPreviewRunner
}

$outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
Assert-EmptyOutputDirectory $outputPath

$checkout = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).ProviderPath
$tauriDirectory = Join-Path $checkout 'desktop\tauri'
$tempRoot = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).ProviderPath
$scratchName = 'bf-desktop-' + [guid]::NewGuid().ToString('N')
$scratch = Join-Path $tempRoot $scratchName
if ($scratch.StartsWith("$checkout\", [StringComparison]::OrdinalIgnoreCase)) {
    throw 'The desktop packaging temporary directory must be outside the checkout.'
}
if ($Mode -eq 'Release') {
    $signTool = Get-SignTool
}

$localAppData = [Environment]::GetFolderPath('LocalApplicationData')
if ((Test-Path -LiteralPath $uninstallKey) -or
    (Test-Path -LiteralPath (Join-Path $localAppData 'com.bearforge.desktop'))) {
    throw "Use a fresh Windows user profile for the installer smoke test. Found an existing $productName installation or app data."
}
$previousToolchain = $env:RUSTUP_TOOLCHAIN
$previousTargetDir = $env:CARGO_TARGET_DIR
$previousPath = $env:PATH
$previewIdentity = $null
$previewSession = $null
$locationPushed = $false
try {
    if ($Mode -eq 'SelfSigned') {
        $previewIdentity = Read-DesktopPreviewIdentity
        $signTool = Get-SignTool
    }
    $gitVersion = & git --version
    Assert-ExitCode 'Git version check' $LASTEXITCODE
    if ($gitVersion -notmatch '\Agit version ([0-9]+\.[0-9]+\.[0-9]+)' -or [version]$Matches[1] -lt [version]'2.40.0') {
        throw "Git 2.40 or later is required on PATH. Found $gitVersion."
    }
    Write-Host $gitVersion

    [void][IO.Directory]::CreateDirectory($scratch)
    Push-Location -LiteralPath $tauriDirectory
    $locationPushed = $true
    $env:RUSTUP_TOOLCHAIN = $rustToolchain
    $toolsRoot = Join-Path $scratch 'tools'
    $env:CARGO_TARGET_DIR = Join-Path $scratch 'tools-target'
    & rustup toolchain install $rustToolchain --profile minimal --target $target
    Assert-ExitCode 'Rust toolchain installation' $LASTEXITCODE
    $rustInfo = & rustc --version --verbose
    Assert-ExitCode 'Rust version check' $LASTEXITCODE
    $rustInfo | Write-Host
    if ($rustInfo -cnotcontains "release: $rustVersion" -or $rustInfo -cnotcontains "host: $target") {
        throw 'Rustup resolved an unexpected packaging toolchain.'
    }
    & cargo --version
    Assert-ExitCode 'Cargo version check' $LASTEXITCODE
    & cargo install tauri-cli --version "=$tauriVersion" --locked --root $toolsRoot
    Assert-ExitCode 'Tauri CLI installation' $LASTEXITCODE
    & cargo install cargo-cyclonedx --version "=$cycloneDxVersion" --locked --root $toolsRoot
    Assert-ExitCode 'Cargo CycloneDX installation' $LASTEXITCODE
    $env:PATH = "$(Join-Path $toolsRoot 'bin');$previousPath"
    $actualTauri = & cargo tauri --version
    Assert-ExitCode 'Tauri CLI version check' $LASTEXITCODE
    $actualCycloneDx = & cargo cyclonedx --version
    Assert-ExitCode 'Cargo CycloneDX version check' $LASTEXITCODE
    Write-Host $actualTauri
    Write-Host $actualCycloneDx
    # Clap displays tool and subcommand names differently for the two CLIs.
    if (![string]::Equals(([string]$actualTauri -split '\s+')[-1], $tauriVersion, [StringComparison]::Ordinal) -or
        ![string]::Equals(([string]$actualCycloneDx -split '\s+')[-1], $cycloneDxVersion, [StringComparison]::Ordinal)) {
        throw 'Cargo resolved an unexpected packaging tool version.'
    }

    $overlay = @{ version = $Version }
    $flags = @()
    $assetName = "bearforge-desktop_$($Version)_windows_amd64"
    $publicCertificate = Join-Path $scratch "$assetName.cer"
    if ($Mode -eq 'Release') {
        $overlay.bundle = @{ windows = @{ signCommand = $signCommand } }
    } elseif ($Mode -eq 'Preview') {
        $flags += '--no-sign'
    }
    $overlayPath = Join-Path $scratch 'version.json'
    [IO.File]::WriteAllText($overlayPath, ($overlay | ConvertTo-Json -Depth 8))
    $env:CARGO_TARGET_DIR = Join-Path $scratch 'app-target'
    $tauriOptions = @('--ci', '--target', $target, '--config', 'tauri.release.windows.conf.json', '--config', $overlayPath)
    if ($Mode -eq 'SelfSigned') {
        # Complete compilation before making the signing key available to SignTool.
        & cargo tauri build @tauriOptions --no-bundle --no-sign -- --locked
        Assert-ExitCode 'Tauri Windows build' $LASTEXITCODE
        $previewSession = New-DesktopPreviewSigningSession $previewIdentity $publicCertificate
        $overlay.bundle = @{ windows = @{ signCommand = @{
            cmd = $signTool
            args = @('sign', '/fd', 'SHA256', '/s', 'My', '/sha1', $previewIdentity.Thumbprint, '%1')
        } } }
        [IO.File]::WriteAllText($overlayPath, ($overlay | ConvertTo-Json -Depth 8))
        & cargo tauri bundle @tauriOptions --bundles nsis
        Assert-ExitCode 'Tauri Windows bundling' $LASTEXITCODE
        Remove-DesktopPreviewSigningKey $previewSession
    } else {
        & cargo tauri build @tauriOptions --bundles nsis @flags -- --locked
        Assert-ExitCode 'Tauri Windows build' $LASTEXITCODE
    }

    $nsisOutput = Join-Path $env:CARGO_TARGET_DIR "$target\release\bundle\nsis"
    $setups = @(Get-ChildItem -LiteralPath $nsisOutput -File -Force -Filter '*.exe')
    if ($setups.Count -ne 1 -or $setups[0].Name -cne "$($productName)_$($Version)_x64-setup.exe") {
        throw 'Expected exactly one versioned NSIS setup from the x64 target.'
    }

    $installer = Join-Path $scratch "$($assetName)_setup.exe"
    $sbom = Join-Path $scratch "$assetName.sbom.cdx.json"
    [IO.File]::Copy($setups[0].FullName, $installer)
    Test-Installer $installer $scratch
    if ($null -ne $previewSession) {
        try {
            Remove-DesktopPreviewSigningSession $previewSession
        } finally {
            $previewSession = $null
        }
    }
    New-DesktopSbom $scratch $sbom
    Assert-EmptyOutputDirectory $outputPath
    [void][IO.Directory]::CreateDirectory($outputPath)
    [IO.File]::Copy($installer, (Join-Path $outputPath (Split-Path -Leaf $installer)))
    [IO.File]::Copy($sbom, (Join-Path $outputPath (Split-Path -Leaf $sbom)))
    if ($Mode -eq 'SelfSigned') {
        [IO.File]::WriteAllBytes((Join-Path $outputPath (Split-Path -Leaf $publicCertificate)), $previewIdentity.Der)
    }
    Write-Host "Verified Windows $Mode assets for $productName $Version in $outputPath."
} finally {
    try {
        if ($null -ne $previewIdentity) {
            Clear-DesktopPreviewIdentity $previewIdentity
        }
        if ($null -ne $previewSession) {
            Remove-DesktopPreviewSigningSession $previewSession
        }
    } finally {
        if ($locationPushed) {
            Pop-Location
        }
        $env:RUSTUP_TOOLCHAIN = $previousToolchain
        $env:CARGO_TARGET_DIR = $previousTargetDir
        $env:PATH = $previousPath
        if (Test-Path -LiteralPath $scratch) {
            $temporary = Get-Item -LiteralPath $scratch -Force
            if ($temporary.Name -ceq $scratchName -and $temporary.Parent.FullName -eq $tempRoot.TrimEnd('\') -and
                !($temporary.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                Remove-Item -LiteralPath $temporary.FullName -Recurse -Force
            }
        }
    }
}
