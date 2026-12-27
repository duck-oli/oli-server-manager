# Builds ../assets/net-agent.jar from the sources beside this script.
#
#   ./build.ps1 -Jdk <folder of a JDK 25>
#
# With Eclipse Temurin 25.0.5.1+2 it gives the jar of the repository, byte for byte.
# `-Out` writes it somewhere else, to compare the two.
param(
    [Parameter(Mandatory)] [string] $Jdk,
    [string] $Out = (Join-Path $PSScriptRoot '..\assets\net-agent.jar')
)
$ErrorActionPreference = 'Stop'

function Invoke-Tool([string] $Name, [string[]] $Arguments) {
    & (Join-Path $Jdk "bin\$Name.exe") @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Name failed with code $LASTEXITCODE" }
}

$source = Join-Path $PSScriptRoot 'src'
$build = Join-Path ([IO.Path]::GetTempPath()) "net-agent-$([guid]::NewGuid())"
$classes = Join-Path $build 'classes'
New-Item -ItemType Directory $classes | Out-Null
try {
    # The warnings are about Java 8, which the first one is for on purpose.
    $common = '-Xlint:-options', '-encoding', 'UTF-8', '-g:none', '-d', $classes
    Invoke-Tool javac ($common + '-source', '8', '-target', '8', "$source\NetAgent.java")
    Invoke-Tool javac ($common + '--release', '14', '-cp', $classes, "$source\Streaming.java")

    $manifest = Join-Path $build 'manifest.txt'
    [IO.File]::WriteAllText($manifest, "Created-By: build.ps1`nPremain-Class: NetAgent`n")
    # Fixed times and a fixed order, whatever the folder gives.
    $names = [string[]] (Get-ChildItem $classes -File).Name
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $files = $names | ForEach-Object { '-C', $classes, $_ }
    $jar = Join-Path $build 'net-agent.jar'
    Invoke-Tool jar (@('--create', '--file', $jar, '--manifest', $manifest,
            '--date', '2026-01-01T00:00:00Z') + $files)
    Copy-Item $jar $Out -Force
}
finally {
    Remove-Item $build -Recurse -Force
}
$sha256 = [Security.Cryptography.SHA256]::Create()
$hash = $sha256.ComputeHash([IO.File]::ReadAllBytes((Resolve-Path $Out).Path))
[BitConverter]::ToString($hash).Replace('-', '').ToLowerInvariant()
