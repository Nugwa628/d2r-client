# Run from GITHUB_WORKSPACE on a fresh hosted runner. Keep the Cargo trees,
# launcher inputs and executable directories separate until packaging.
#Requires -Version 7.4
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -notin @('Linux', 'Windows') -or $env:RUNNER_ARCH -ne 'X64') {
    throw 'This build requires Linux x64 or Windows x64 on GitHub Actions'
}
$cross = $env:RUNNER_OS -eq 'Linux'

& "$PSScriptRoot/windows-pins.ps1" Verify
python -I -B d2r-client/tools/translator_source.py check
python -I -B d2r-client/scripts/native_deps_guard.py --worktree .
python -I -B d2r-client/scripts/bevy_guard.py --worktree .

$triple = 'x86_64-pc-windows-msvc'
$out = Get-Item -LiteralPath components
python -I -B d2r-client/scripts/package_server.py verify "$out/d2-server-stage" --rev $env:SERVER_REV
$bin = New-Item -ItemType Directory -Path "$out/target/$triple/release"
python -I -B "$PSScriptRoot/fetch_dxc.py" --out "$out/runtime"
if ($LASTEXITCODE -ne 0) { throw 'DXC verification failed' }

$launchers = @(
    'Play.cmd', 'Play-1.14d-MadWars-online.cmd', 'Play-1.14d-Gateway.cmd', 'Play-1.14d-TCPIP.cmd',
    'Play-3.4-Gateway.cmd', 'Play-3.4-TCPIP.cmd', 'LocalRealm.ps1'
)
foreach ($name in $launchers) {
    Copy-Item -LiteralPath "d2r-client/tools/package/$name" -Destination "$out/runtime"
}
Copy-Item -LiteralPath 'd2r-client/ids.cmd' -Destination "$out/runtime"
Copy-Item -LiteralPath 'd2r-client/ids.sh' -Destination "$out/runtime"

function Get-ReleaseRemaps([string] $Workspace) {
    # Resolve relative Cargo paths from the current checkout. Keep the slash
    # on drive roots and cover the verbatim paths produced by canonicalize().
    $prefixes = [Collections.Hashtable]::new([StringComparer]::Ordinal)
    function Add-Prefix([string] $Path, [string] $Destination) {
        if (!$Path) { return }
        $full = [IO.Path]::GetFullPath([IO.Path]::Combine($PWD.Path, $Path))
        $prefixes[$full] = $Destination
        if ($full -match '^[A-Za-z]:\\') {
            $prefixes["\\?\$full"] = $Destination
        } elseif ($full.StartsWith('\\') -and !$full.StartsWith('\\?\')) {
            $prefixes['\\?\UNC\' + $full.Substring(2)] = $Destination
        }
    }
    if ($env:OS -ne 'Windows_NT') {
        Add-Prefix '/root' '/user'
    }
    Add-Prefix $HOME '/user'
    Add-Prefix $env:HOME '/user'
    Add-Prefix $env:USERPROFILE '/user'
    Add-Prefix $env:TMPDIR '/tmp'
    Add-Prefix $env:TEMP '/tmp'
    Add-Prefix $env:TMP '/tmp'
    Add-Prefix $env:RUNNER_TEMP '/tmp'
    Add-Prefix $env:RUNNER_TOOL_CACHE '/tools'
    Add-Prefix $env:XWIN_CACHE_DIR '/xwin'
    foreach ($homeDir in @($HOME, $env:HOME, $env:USERPROFILE)) {
        if ($homeDir) {
            Add-Prefix ([IO.Path]::Combine($homeDir, '.cargo')) '/cargo'
            Add-Prefix ([IO.Path]::Combine($homeDir, '.rustup')) '/rustup'
        }
    }
    Add-Prefix $env:CARGO_HOME '/cargo'
    Add-Prefix $env:RUSTUP_HOME '/rustup'
    Add-Prefix $env:GITHUB_WORKSPACE '/src'
    Add-Prefix $Workspace '/src'
    Add-Prefix $env:CARGO_TARGET_DIR '/target'
    Add-Prefix $env:CARGO_BUILD_TARGET_DIR '/target'
    Add-Prefix $env:CARGO_BUILD_BUILD_DIR '/target'
    # rustc takes the last matching prefix, so nested roots go last.
    foreach ($src in ($prefixes.Keys | Sort-Object Length, { $_ })) {
        "--remap-path-prefix=$src=$($prefixes[$src])"
    }
}

# Each workspace uses its own rust-toolchain.toml, .cargo/config.toml,
# Cargo.lock and target directory. Fetch also fills the offline metadata cache.
$workspace = $PWD.Path
$workspaces = @('d2r-client', 'dxbc-shader-translator', 'd2-gateway')
foreach ($ws in $workspaces) {
    Push-Location $ws
    $encoded = $env:CARGO_ENCODED_RUSTFLAGS
    try {
        rustc -Vv
        if ($cross) {
            rustup target add $triple
        }
        if ($cross) {
            cargo fetch --locked --target $triple --target x86_64-unknown-linux-gnu
        } else {
            cargo fetch --locked --target $triple
        }
        $build = if ($cross) {
            @('xwin', 'build', '--frozen', '--release', '--xwin-arch', 'x86_64', '--target', $triple)
        } else {
            @('build', '--frozen', '--release', '--target', $triple)
        }
        $remaps = @(Get-ReleaseRemaps $workspace)
        # Merge into target flags so Cargo preserves each workspace's static
        # CRT and any runner flags. Explicit environment overrides win instead.
        if ($null -ne $encoded -or $null -ne $env:RUSTFLAGS) {
            $prior = $encoded
            if ($null -eq $prior) {
                $prior = $env:RUSTFLAGS.Split(' ', [StringSplitOptions]::RemoveEmptyEntries) -join [char]31
            }
            if ($prior) { $remaps = @($prior) + $remaps }
            $env:CARGO_ENCODED_RUSTFLAGS = $remaps -join [char]31
        } else {
            $build += @('--config', "target.$triple.rustflags=$(ConvertTo-Json -Compress -InputObject $remaps)")
        }
        switch ($ws) {
            'd2r-client' {
                cargo @build -p d2r-client --bin d2r-client --features world
                $env:D2R_REALM_REVISION = $env:GITHUB_SHA
                cargo @build -p d2r-realm --bin d2r-realm
                Remove-Item Env:D2R_REALM_REVISION
                Copy-Item -LiteralPath "target/$triple/release/d2r-client.exe", "target/$triple/release/d2r-realm.exe" -Destination $bin
                cargo run --frozen --release -p d2r-test-saves -- --out "$out/saves"
            }
            'd2-gateway' {
                cargo @build -p d2-gateway --bin d2-gateway
                $exe = "target/$triple/release/d2-gateway.exe"
                $env:GATEWAY_SHA256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
                Copy-Item -LiteralPath $exe -Destination "$out/runtime"
                Copy-Item -LiteralPath NOTICE.md -Destination "$out/runtime/gateway-NOTICE.md"
            }
            'dxbc-shader-translator' {
                cargo @build -p dxbc-shader-translator --bin dxbc-shader-translator
                Copy-Item -LiteralPath "target/$triple/release/dxbc-shader-translator.exe" -Destination $bin
            }
        }
    } finally {
        $env:CARGO_ENCODED_RUSTFLAGS = $encoded
        Pop-Location
    }
}

& "$PSScriptRoot/windows-pins.ps1" Verify
python -I -B -X utf8 d2r-client/scripts/package_licences.py collect --worktree . --out "$out/licence-stage" --exe-dir $bin
& "$PSScriptRoot/windows-stage.ps1"
& python -I -B -X utf8 "$PSScriptRoot/package_release.py"
if ($LASTEXITCODE -ne 0) { throw 'Windows release packaging failed' }
Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value "gateway_sha256=$env:GATEWAY_SHA256" -Encoding utf8
