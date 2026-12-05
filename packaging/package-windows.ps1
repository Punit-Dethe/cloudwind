# Builds the Windows release zip: dist\slipstream-v<version>-windows-x86_64.zip with
# cloudwind.exe, cloudwind-app.exe, cloudwind-desktop.exe, README.md and THIRD_PARTY_LICENSES.md.
#
#   .\packaging\package-windows.ps1            # regular build
#   .\packaging\package-windows.ps1 -Shelf     # Shelf preview build (--features shelf)
#
# Needs cargo-about (see packaging\third-party-licenses.ps1). The Slint Royalty-free License also
# requires the "Made with Slint" badge on the download page: copy it from README.md into the
# GitHub release notes of any release that includes cloudwind-desktop.exe or the Shelf.
param(
    [switch]$Shelf
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

Push-Location $root
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value
    $features = @()
    if ($Shelf) { $features = @("--features", "shelf") }

    & cargo build --release --locked -p cloudwind-agent @features
    if ($LASTEXITCODE -ne 0) { throw "cargo build (cloudwind-agent) failed" }

    & cargo build --release --locked -p cloudwind-desktop
    if ($LASTEXITCODE -ne 0) { throw "cargo build (cloudwind-desktop) failed" }

    $name = "slipstream-v$version-windows-x86_64"
    $stage = Join-Path $root "dist\$name"
    if (Test-Path $stage) { Remove-Item $stage -Recurse -Force -Confirm:$false }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    & (Join-Path $PSScriptRoot "third-party-licenses.ps1") -Output (Join-Path $stage "THIRD_PARTY_LICENSES.md")
    Copy-Item target\release\cloudwind.exe, target\release\cloudwind-app.exe, target\release\cloudwind-desktop.exe, README.md -Destination $stage

    $zip = Join-Path $root "dist\$name.zip"
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -Force
    Write-Host "Wrote $zip"
}
finally {
    Pop-Location
}
