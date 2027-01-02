# CI only. Use a private Vulkan loader and ICD without registering a driver
# or adding any files to the editor's distribution.
[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$DestinationPath)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$root = [IO.Path]::GetFullPath($DestinationPath)
New-Item -ItemType Directory -Path $root -Force | Out-Null
function Get-VerifiedTestArchive([string]$Uri, [string]$Name, [string]$Digest) {
    $file = Join-Path $root $Name
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        Invoke-WebRequest -Uri $Uri -OutFile $file -MaximumRetryCount 2
    }
    if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $Digest) {
        throw "SHA-256 mismatch for $Name"
    }
    return $file
}

$mesa = Get-VerifiedTestArchive `
    'https://github.com/pal1000/mesa-dist-win/releases/download/26.3.3/mesa3d-26.3.3-release-msvc.7z' `
    'mesa.7z' '13e1eac06eae95235d9fc539479e76249aae620073db2a9f3724c25a4d92f48c'
$loader = Get-VerifiedTestArchive `
    'https://sdk.lunarg.com/sdk/download/1.4.370.0/windows/VulkanRT-X64-1.4.370.0-Components.zip' `
    'rt.zip' 'c6da9e9a9cd77302e93fa4d1c5e1bbe7587abad80108d5dbebebe0d9ee9dd82f'

& "$env:ProgramFiles\7-Zip\7z.exe" x -y "-o$root" $mesa x64/vulkan_lvp.dll x64/lvp_icd.x86_64.json | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Lavapipe extraction failed' }
tar.exe -xf $loader -C $root --strip-components 1 `
    VulkanRT-X64-1.4.370.0-Components/x64/vulkan-1.dll `
    VulkanRT-X64-1.4.370.0-Components/VulkanRT-License.txt
if ($LASTEXITCODE -ne 0) { throw 'Vulkan loader extraction failed' }
$bin = Join-Path $root 'x64'
foreach ($name in @('vulkan-1.dll', 'vulkan_lvp.dll', 'lvp_icd.x86_64.json')) {
    if (-not (Test-Path -LiteralPath (Join-Path $bin $name) -PathType Leaf)) {
        throw "Missing Vulkan runtime file $name"
    }
}
return $bin
