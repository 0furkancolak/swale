# Builds the installer of Swale. Run it on Windows, see docs/WINDOWS.md. Nobody has run it yet.
#   SWALE_SIGN_THUMBPRINT  the code signing certificate in the store of this user. Without it nothing is signed.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

function Invoke-Checked([string] $Program, [string[]] $Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program failed with $LASTEXITCODE" }
}

function Add-Signature([string] $File) {
    if (-not $env:SWALE_SIGN_THUMBPRINT) { return }
    Invoke-Checked 'signtool' @('sign', '/sha1', $env:SWALE_SIGN_THUMBPRINT, '/fd', 'SHA256',
        '/tr', 'http://timestamp.digicert.com', '/td', 'SHA256', $File)
}

$metadata = cargo metadata --format-version 1 --no-deps | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$version = $metadata.packages[0].version
$release = Join-Path $metadata.target_directory 'release'

# Otherwise Swale starts only where the Visual C++ runtime is installed.
$env:RUSTFLAGS = '-C target-feature=+crt-static'
Invoke-Checked 'cargo' @('build', '--release', '--locked')
Add-Signature (Join-Path $release 'swale.exe')
Invoke-Checked 'iscc' @("/DVersion=$version", "/DRelease=$release", 'scripts\Swale.iss')

$installer = Join-Path $release "Swale-$version-setup.exe"
Add-Signature $installer
Write-Output $installer
