param(
    [Parameter(Mandatory = $true)]
    [string] $Output,
    [string] $Tag,
    [string] $Repository = 'DogDogWoW/game-client-driver',
    [switch] $Candidate,
    [switch] $Offline
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$target = 'x86_64-pc-windows-msvc'
$x86Target = 'i686-pc-windows-msvc'
$root = Split-Path -Parent $PSScriptRoot
$destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
if (!$env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = Join-Path (Split-Path -Parent $destination) 'rust-target'
}
$env:CARGO_TARGET_DIR = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:CARGO_TARGET_DIR)
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$sysroot = (rustc --print sysroot).Trim()
$remap = @($root, (Join-Path $cargoHome 'registry/src'), $env:CARGO_TARGET_DIR, $sysroot)
$flags = foreach ($path in $remap) {
    "--remap-path-prefix=$path=/build"
    $slash = $path.Replace('\', '/')
    if ($slash -cne $path) { "--remap-path-prefix=$slash=/build" }
}
$env:CARGO_ENCODED_RUSTFLAGS = (@($flags) + '-Clink-arg=/DEBUG:NONE') -join [char]31
$env:CARGO_PROFILE_RELEASE_DEBUG = '0'
$env:PYTHONDONTWRITEBYTECODE = '1'
$env:PYTHONUTF8 = '1'
$commonArgs = @('--locked', '--release')
if ($Offline) {
    $commonArgs += '--offline'
    $env:CARGO_NET_OFFLINE = 'true'
}
$cargoArgs = $commonArgs + @('--target', $target)

Push-Location -LiteralPath $root
try {
    if (!$Tag -and $Candidate) {
        $version = python -c "import tomllib; print(tomllib.load(open('Cargo.toml','rb'))['workspace']['package']['version'])"
        $Tag = "v$version"
    }
    if (!$Tag) { throw 'A formal release requires its version tag.' }
    if (!$Candidate) {
        $commit = git rev-parse --verify "refs/tags/$Tag^{commit}"
        if ($commit -cne (git rev-parse HEAD)) { throw 'The checkout does not match the requested tag.' }
        python -c "import sys,tomllib; assert sys.argv[1]=='v'+tomllib.load(open('Cargo.toml','rb'))['workspace']['package']['version'], 'tag/version mismatch'" $Tag
    }
    ./scripts/check-repository.ps1
    ./scripts/check-architecture.ps1
    foreach ($driver in @('s9a5', 's5a3')) {
        python -B scripts/check_driver_interface_reference.py --driver $driver
    }

    cargo build @cargoArgs -p game-driverctl -p driver-mock -p driver-signal-garden -p driver-s9a5
    cargo build @commonArgs --target $x86Target -p driver-s5a3
    $test = 'tests::public_agent_api_negotiates_without_pinning_driver_release'
    $report = cargo test @cargoArgs -p automation-runtime --lib $test -- --exact
    $report
    if ($report -notcontains "test $test ... ok") { throw 'Public protocol test did not run.' }
    cargo test @cargoArgs -p automation-runtime --test generic_transport
    cargo test @cargoArgs -p driver-contract -p driver-dnf-core -p driver-mock -p game-driverctl -p driver-s9a5 -p driver-s5a3 --lib --tests
    $bin = Join-Path (Join-Path $env:CARGO_TARGET_DIR $target) 'release'
    $x86Bin = Join-Path (Join-Path $env:CARGO_TARGET_DIR $x86Target) 'release'
    $packArgs = @('--bin', $bin, '--bin-x86', $x86Bin, '--output', $destination, '--tag', $Tag, '--repository', $Repository)
    if ($Candidate) { $packArgs += '--candidate' }
    python -B scripts/package_release.py @packArgs
    python -B scripts/check_release.py --dist $destination
} finally {
    Pop-Location
}
