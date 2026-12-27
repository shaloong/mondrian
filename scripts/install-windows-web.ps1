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

if ([string]::IsNullOrEmpty($ArchivePath)) {
    $webArgs = @('--extension','download-web')
} else {
    $ArchivePath = (Get-Item -LiteralPath $ArchivePath).FullName
    $webArgs = @('--extension','install-web',$ArchivePath)
}
if ($Version) { $webArgs += $Version }
& $editor @webArgs
if ($LASTEXITCODE -ne 0) { throw 'Official Web runtime installation failed' }
Write-Host "Run mondrian.exe --extension verify-web to check the renderer."
