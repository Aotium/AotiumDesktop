param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Path
)

# Compression for the Windows release artifact. UPX is pinned so the same
# executable is produced on every run and the download can be verified.
$version = '5.3.1'
$sha256 = '9ff51d1646153b33e8c595b02a4f042fe76be6e7f0abcb752918373ac1f9af04'

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Set-WindowsGuiSubsystem([string]$Executable) {
    # rustc marks the crate GUI via `windows_subsystem`, but the shipped file is
    # rewritten by UPX after linking. Keep the final PE header authoritative so
    # Windows does not allocate a console (and show a cmd window) on launch.
    $bytes = [System.IO.File]::ReadAllBytes($Executable)
    if ($bytes.Length -lt 0x40) {
        throw "Not a valid PE executable: $Executable"
    }

    $peOffset = [BitConverter]::ToInt32($bytes, 0x3c)
    $optionalOffset = $peOffset + 24
    $subsystemOffset = $optionalOffset + 68
    if ($peOffset -lt 0 -or $subsystemOffset + 2 -gt $bytes.Length -or
        $bytes[$peOffset] -ne 0x50 -or $bytes[$peOffset + 1] -ne 0x45 -or
        $bytes[$peOffset + 2] -ne 0 -or $bytes[$peOffset + 3] -ne 0) {
        throw "Not a valid PE executable: $Executable"
    }

    $magic = [BitConverter]::ToUInt16($bytes, $optionalOffset)
    if ($magic -ne 0x10b -and $magic -ne 0x20b) {
        throw "Unsupported PE optional header in $Executable"
    }

    # IMAGE_SUBSYSTEM_WINDOWS_GUI = 2; 3 is the console subsystem.
    $guiSubsystem = [BitConverter]::GetBytes([UInt16]2)
    [Array]::Copy($guiSubsystem, 0, $bytes, $subsystemOffset, $guiSubsystem.Length)
    [System.IO.File]::WriteAllBytes($Executable, $bytes)
    $actualSubsystem = [BitConverter]::ToUInt16(
        [System.IO.File]::ReadAllBytes($Executable), $subsystemOffset
    )
    if ($actualSubsystem -ne 2) {
        throw "Failed to set the Windows GUI subsystem in $Executable"
    }
    Write-Host 'PE subsystem: Windows GUI (no console window)'
}

$target = (Resolve-Path -LiteralPath $Path).Path
$root = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [System.IO.Path]::GetTempPath() }
$dir = Join-Path $root "upx-$version"
$archive = Join-Path $dir "upx-$version-win64.zip"
New-Item -ItemType Directory -Force -Path $dir | Out-Null

if (-not (Test-Path -LiteralPath $archive)) {
    Invoke-WebRequest `
        -Uri "https://github.com/upx/upx/releases/download/v$version/upx-$version-win64.zip" `
        -OutFile $archive
}

$actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actual -ne $sha256) {
    throw "UPX archive checksum mismatch: expected $sha256, got $actual"
}

Expand-Archive -LiteralPath $archive -DestinationPath $dir -Force
$upx = Get-ChildItem -LiteralPath $dir -Recurse -Filter upx.exe | Select-Object -First 1
if (-not $upx) {
    throw "upx.exe not found in $archive"
}

# The build cache can restore an executable that an earlier run already packed,
# and UPX refuses to pack a file twice. A packed binary carries the `UPX0` and
# `UPX1` section headers, so detect those and leave the file alone.
$image = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($target))
if ($image.Contains('UPX0') -and $image.Contains('UPX1')) {
    Write-Host "UPX: $Path is already packed, skipping compression"
    Set-WindowsGuiSubsystem $target
    & $upx.FullName -t $target
    if ($LASTEXITCODE -ne 0) {
        throw "UPX self-test failed with exit code $LASTEXITCODE"
    }
    return
}

$before = (Get-Item -LiteralPath $target).Length
& $upx.FullName --best --lzma $target
if ($LASTEXITCODE -ne 0) {
    throw "UPX failed with exit code $LASTEXITCODE"
}
Set-WindowsGuiSubsystem $target
& $upx.FullName -t $target
if ($LASTEXITCODE -ne 0) {
    throw "UPX self-test failed with exit code $LASTEXITCODE"
}

$after = (Get-Item -LiteralPath $target).Length
Write-Host ("UPX: {0:N0} -> {1:N0} bytes ({2:P1})" -f $before, $after, ($after / $before))
