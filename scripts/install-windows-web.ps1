# Install the optional browser beside a Windows x64 portable editor.
# The editor never downloads code when opening a project or a panel.
[CmdletBinding()]
param(
    [string]$EditorDirectory,
    [string]$ArchivePath
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$version = '45.8.2'
$sha256 = '995589212d0daceb6e37e828dcc565765c343aba9bf2b7acbc4f912c8b1be3b3'
$name = "electron-v$version-win32-x64.zip"
if (-not $EditorDirectory) { $EditorDirectory = $PSScriptRoot }
$root = (Get-Item -LiteralPath $EditorDirectory).FullName
$target = Join-Path $root 'mondrian-web'
if (-not (Test-Path -LiteralPath (Join-Path $root 'mondrian.exe') -PathType Leaf)) {
    throw "No Mondrian editor in $root"
}
if (Test-Path -LiteralPath $target) {
    throw "Already present: $target. Close the editor and move the existing runtime aside before replacing it."
}

# Keep staging on the same volume. Never overlay a partial install or
# allow a second installer to replace the directory we are publishing.
$stage = Join-Path $root ('.web-stage-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    if ([string]::IsNullOrEmpty($ArchivePath)) {
        $archive = Join-Path $stage $name
        Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/electron/electron/releases/download/v$version/$name" -OutFile $archive -TimeoutSec 300
    } else {
        $archive = (Get-Item -LiteralPath $ArchivePath).FullName
    }
    $expanded = Join-Path $stage 'runtime'
    # Hash and extract from the same read-only handle, including offline installs.
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $stream = [IO.File]::OpenRead($archive)
    try {
        if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ne $sha256) {
            throw "SHA-256 mismatch for $name"
        }
        $stream.Position = 0
        $zip = [IO.Compression.ZipArchive]::new($stream, [IO.Compression.ZipArchiveMode]::Read)
        try {
            [IO.Compression.ZipFileExtensions]::ExtractToDirectory($zip, $expanded)
        } finally {
            $zip.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
    foreach ($file in 'electron.exe', 'resources/default_app.asar', 'LICENSE', 'LICENSES.chromium.html') {
        if (-not (Test-Path -LiteralPath (Join-Path $expanded $file) -PathType Leaf)) {
            throw "Incomplete browser archive: $file"
        }
    }
    if ((Get-Content -LiteralPath (Join-Path $expanded 'version') -Raw).Trim() -ne $version) {
        throw 'Unexpected browser version'
    }
    [IO.Directory]::Move($expanded, $target)
    Write-Host "Installed Electron $version. Run mondrian.exe --extension verify-web to check the renderer."
} finally {
    $item = Get-Item -LiteralPath $stage -Force
    if ($item.Parent.FullName -ne $root -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unexpected staging path: $stage"
    }
    Remove-Item -LiteralPath $item.FullName -Recurse -Force
}
