# Requires Rust (MSVC), Visual Studio C++ Build Tools and the Windows SDK.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $exe = $null
    $icon = $null
    cargo build --locked --release -p retag-gui --bin Retag --message-format=json-render-diagnostics |
        ForEach-Object {
            $event = $_ | ConvertFrom-Json
            if ($event.reason -eq 'compiler-artifact' -and $event.target.name -eq 'Retag' -and $event.executable) {
                $exe = $event.executable
            }
            if ($event.reason -eq 'build-script-executed') {
                $candidate = Join-Path $event.out_dir 'Retag.ico'
                if (Test-Path -LiteralPath $candidate) { $icon = $candidate }
            }
        }
    if ($LASTEXITCODE -ne 0 -or !$exe -or !$icon) {
        throw 'Failed to build Retag.exe and Retag.ico'
    }
    $dist = Join-Path $root 'dist\windows'
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    Copy-Item -LiteralPath $exe, $icon -Destination $dist -Force
    Get-Item -LiteralPath (Join-Path $dist 'Retag.exe'), (Join-Path $dist 'Retag.ico')
} finally {
    Pop-Location
}
