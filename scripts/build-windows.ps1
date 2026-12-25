# Local builds produce both artifacts. CI builds each ZIP on its native
# runner, then runs Inno Setup on x64 using those exact binaries.
[CmdletBinding()]
param(
    [ValidateSet('All', 'Portable', 'Installer')]
    [string] $Mode = 'All',
    [ValidateSet('x64', 'arm64')]
    [string] $Arch,
    [string] $ZipDirectory = 'dist'
)

$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'Run this script on Windows with PowerShell 7.' }

$stage = $null
Push-Location (Split-Path $PSScriptRoot -Parent)
try {
    $versionLine = Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"' | Select-Object -First 1
    if (-not $versionLine) { throw 'Missing Enso version in Cargo.toml.' }
    $version = $versionLine.Matches[0].Groups[1].Value
    if ($Mode -ne 'Installer') {
        $hostLine = rustc -vV | Select-String '^host: (.+)$'
        if ($LASTEXITCODE -ne 0 -or -not $hostLine) { throw 'Cannot determine Rust host.' }
        $triple = $hostLine.Matches[0].Groups[1].Value
        $native = switch -Regex ($triple) {
            '^x86_64-.*-windows-' { 'x64' }
            '^aarch64-.*-windows-' { 'arm64' }
            default { throw "Unsupported Rust host: $triple" }
        }
        if ($Arch -and $Arch -ne $native) { throw "Expected $Arch, but Rust targets $triple." }
        $Arch = $native
    } elseif (-not $Arch) {
        throw 'Specify -Arch x64 or -Arch arm64 when building an installer from a ZIP.'
    }

    if ($Mode -ne 'Portable') {
        $iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
        if (-not $iscc) { $iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" }
        if (-not (Test-Path -LiteralPath $iscc)) { throw 'Install Inno Setup 6 or add ISCC.exe to PATH.' }
    }

    $name = "enso-$version-windows-$Arch"
    $dist = (New-Item -ItemType Directory -Force -Path dist).FullName
    $stage = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
    $folder = Join-Path $stage $name
    $exe = Join-Path $folder 'enso.exe'
    if ($Mode -eq 'Installer') {
        Expand-Archive -LiteralPath (Join-Path $ZipDirectory "$name.zip") -DestinationPath $stage
    } else {
        cargo build --release --locked --bin enso --target $triple --target-dir target
        if ($LASTEXITCODE -ne 0) { throw 'Windows release build failed.' }
        New-Item -ItemType Directory -Path $folder | Out-Null
        Copy-Item "target/$triple/release/enso.exe" $exe
        Copy-Item README.md $folder
        Copy-Item assets/font-licenses.txt $folder
        Compress-Archive -LiteralPath $folder -DestinationPath "$dist/$name.zip" -Force
    }
    if ($Mode -ne 'Portable') {
        if (-not (Test-Path -LiteralPath $exe)) { throw "Missing $name/enso.exe in portable package." }
        & $iscc /Qp "/DVersion=$version" "/DArch=$Arch" "/DSource=$exe" "/DOutput=$dist" installer/windows/enso.iss
        if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed for $Arch." }
    }
    Get-ChildItem "$dist/$name*"
} finally {
    if ($stage -and (Test-Path -LiteralPath $stage)) { Remove-Item -LiteralPath $stage -Recurse -Force }
    Pop-Location
}
