# Fetch the pinned standalone CPython that mercury-python-host embeds and the Windows package
# ships (python-build-standalone, install_only_stripped), verify it, and print python.exe's
# path. Build with PYO3_PYTHON set to it:  $env:PYO3_PYTHON = ./scripts/python-runtime.ps1
$ErrorActionPreference = "Stop"
$release = "20261026"
$version = "3.14.10"
$triple = "x86_64-pc-windows-msvc"
$sha = "c1876a9795d3a94ee49a1499a69cd91e26ca3e2829593f93fa6e4db90d05402b"
$root = Join-Path (Join-Path $PSScriptRoot "..") "target/python-runtime/$version-$triple"
$python = Join-Path $root "python/python.exe"
# The stamp of the installed packages: a copy of the pin file they came from.
$stamp = Join-Path $root "python-packages.lock"
if (!(Test-Path $python)) {
    $archive = "cpython-$version+$release-$triple-install_only_stripped.tar.gz"
    $null = New-Item -ItemType Directory -Path $root -Force
    if (Test-Path $stamp) { Remove-Item -Force $stamp }
    $file = Join-Path $root $archive
    Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/astral-sh/python-build-standalone/releases/download/$release/$archive" -OutFile $file
    if ((Get-FileHash -Algorithm SHA256 $file).Hash.ToLower() -ne $sha) { throw "Checksum mismatch for $archive" }
    tar -xzf $file -C $root
    if ($LASTEXITCODE -ne 0) { throw "Could not unpack $archive" }
}
# The Python packages that the runtime ships, installed into its site-packages from pinned wheels.
$pins = Join-Path $PSScriptRoot "python-runtime-packages.lock"
if (!(Test-Path $stamp) -or (Get-FileHash $pins).Hash -ne (Get-FileHash $stamp).Hash) {
    $wheels = Join-Path $root "wheels"
    foreach ($old in $stamp, $wheels) { if (Test-Path $old) { Remove-Item -Recurse -Force $old } }
    $null = New-Item -ItemType Directory -Path $wheels -Force
    $packages = foreach ($line in Get-Content $pins) {
        $target, $digest, $url = -split $line
        if ($target -ne "any" -and $target -ne $triple) { continue }
        $name = $url.Substring($url.LastIndexOf("/") + 1)
        $wheel = Join-Path $wheels $name
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $wheel
        if ((Get-FileHash -Algorithm SHA256 $wheel).Hash.ToLower() -ne $digest) { throw "Checksum mismatch for $name" }
        $parts = $name -split "-"
        "$($parts[0])==$($parts[1])"
    }
    # No network from here. These packages add no .pyc (-B, --no-compile). Packages are named, not
    # given as files, so pip records no path of this build folder in them. Out-Host: this script's
    # only output is the interpreter path.
    & $python -I -B -m pip install --isolated --quiet --disable-pip-version-check --no-cache-dir `
        --no-index --no-deps --no-compile --force-reinstall --find-links $wheels $packages | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Could not install the runtime's Python packages" }
    & $python -I -B -m pip check --disable-pip-version-check | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "The runtime's Python packages are incomplete" }
    Remove-Item -Recurse -Force $wheels
    Copy-Item $pins $stamp
}
(Resolve-Path $python).Path
