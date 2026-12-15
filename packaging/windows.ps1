param(
    [string]$MakeNsis = 'makensis.exe',
    [string]$Version = '0.1.0',
    [string]$Binary = 'target/release/artstorm.exe'
)

$ErrorActionPreference = 'Stop'
$repository = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repository
try {
    $executable = (Resolve-Path -LiteralPath $Binary).Path
    $dist = (New-Item -ItemType Directory -Force -Path 'dist').FullName
    $installer = Join-Path $dist "ArtStorm-$Version-x64-setup.exe"
    $icon = (Resolve-Path -LiteralPath 'assets/artstorm.ico').Path
    & $MakeNsis "/DVERSION=$Version" "/DINSTALLER=$installer" "/DBINARY=$executable" "/DAPP_ICON=$icon" "$PSScriptRoot\ArtStorm.nsi"
    if ($LASTEXITCODE -ne 0) {
        throw "makensis exited with code $LASTEXITCODE"
    }
}
finally {
    Pop-Location
}
