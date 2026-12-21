# Explicit optional browser installation for a Windows editor.
[CmdletBinding()]
param(
    [string]$EditorDirectory,
    [string]$ArchivePath,
    [string]$Version
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $EditorDirectory) { $EditorDirectory = $PSScriptRoot }
$root = (Get-Item -LiteralPath $EditorDirectory).FullName
$editor = Join-Path $root 'mondrian.exe'
if (-not (Test-Path -LiteralPath $editor -PathType Leaf)) {
    throw "No Mondrian editor in $root"
}

$temporary = $null
try {
    if ([string]::IsNullOrEmpty($ArchivePath)) {
        $webArgs = @('--extension','web-runtime-info')
        if ($Version) { $webArgs += $Version }
        $json = & $editor @webArgs
        if ($LASTEXITCODE -ne 0) { throw 'Unable to read official Web runtime catalog' }
        $catalog = $json | ConvertFrom-Json
        $release = $catalog.releases | Where-Object {$_.version -eq $catalog.selected}
        if (-not $release.download_url) { throw 'No official Web archive for this editor architecture' }
        Write-Host "Download $($release.version) for $($release.arch): $($release.download_bytes) bytes"
        $temporary = Join-Path ([IO.Path]::GetTempPath()) ("mondrian-web-" + [Guid]::NewGuid().ToString('N') + ".zip")
        Invoke-WebRequest -UseBasicParsing -Uri $release.download_url -OutFile $temporary -TimeoutSec 300
        $ArchivePath = $temporary
    } else {
        $ArchivePath = (Get-Item -LiteralPath $ArchivePath).FullName
    }
    $webArgs = @('--extension','install-web',$ArchivePath)
    if ($Version) { $webArgs += $Version }
    & $editor @webArgs
    if ($LASTEXITCODE -ne 0) { throw 'Official Web runtime installation failed' }
    Write-Host "Run mondrian.exe --extension verify-web to check the renderer."
} finally {
    if ($temporary -and (Test-Path -LiteralPath $temporary -PathType Leaf)) {
        Remove-Item -LiteralPath $temporary -Force
    }
}
