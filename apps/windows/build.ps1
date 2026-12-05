# Builds BitSpring Torrent for Windows into one folder: the engine's DLL (crates/door) and the
# WinUI app around it.
#
#   apps\windows\build.ps1            # Native AOT, trimmed: what ships (target\windows\BitSpring Torrent)
#   apps\windows\build.ps1 -Quick     # the usual build, quicker, for working on it
#   apps\windows\build.ps1 -Run       # and start it
#   apps\windows\build.ps1 -Run -Demo # start it on the design's data, not your torrents
#
# Needs Rust (rustup, the MSVC toolchain), the .NET 10 SDK, and for Native AOT Visual Studio's
# "Desktop development with C++" (its linker). Run from anywhere inside the repository.
param(
  [switch] $Quick,
  [switch] $Run,
  [switch] $Demo,
  [ValidateSet("x64", "ARM64")] [string] $Platform = "x64"
)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$rid = if ($Platform -eq "ARM64") { "win-arm64" } else { "win-x64" }
$rustTarget = if ($Platform -eq "ARM64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
$out = Join-Path $root "target\windows\BitSpring Torrent"

Write-Host "== The engine ($rustTarget)"
& cargo build --release -p torrent-door --target $rustTarget --manifest-path "$root\Cargo.toml"
if ($LASTEXITCODE) { throw "cargo build failed" }
$dll = Join-Path $root "target\$rustTarget\release\bitspring_torrent.dll"

$project = Join-Path $root "apps\windows\BitSpringTorrent\BitSpringTorrent.csproj"
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
if ($Quick) {
  Write-Host "== The app (usual build)"
  & dotnet publish $project -c Release -p:Platform=$Platform -p:RuntimeIdentifier=$rid "-p:EngineDll=$dll" -o $out
} else {
  Write-Host "== The app (Native AOT)"
  & dotnet publish $project -c Release -p:Platform=$Platform -p:RuntimeIdentifier=$rid -p:PublishAot=true "-p:EngineDll=$dll" -o $out
}
if ($LASTEXITCODE) { throw "dotnet publish failed" }

$size = Get-ChildItem $out -Recurse -File | Measure-Object Length -Sum
Write-Host ("== {0}: {1} files, {2:N1} MB" -f $out, $size.Count, ($size.Sum / 1MB))

if ($Run) {
  # Start-Process refuses an empty -ArgumentList: given only when there is one.
  $program = Join-Path $out "BitSpringTorrent.exe"
  if ($Demo) { Start-Process $program -ArgumentList "--demo" } else { Start-Process $program }
}
