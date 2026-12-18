# Windows PowerShell 5.1. Only the two Gateway presets start a private realm.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('1.14d', '3.4')][string]$RealmProfile,
    [switch]$Check,
    [switch]$PackageCapabilities
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$env:D2R_REALM_PASSWORD = $null
$env:D2R_REALM_GAME_PASSWORD = $null

function Assert-PackageFile([string]$Name, $Digest) {
    $file = Get-Item -LiteralPath (Join-Path $PSScriptRoot $Name) -Force
    if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $Digest -isnot [string] -or $Digest -cnotmatch '\A[0-9a-f]{64}\z' -or
        (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ne $Digest) {
        throw "$Name does not match BUILD.json. Extract the full package again."
    }
}

function Confirm-NativeCommand([string[]]$LaunchArgs, $Build) {
    $extra = if ($LaunchArgs -ccontains '--realm-terror-zones') { ' --realm-terror-zones' } else { '' }
    if ($LaunchArgs -ccontains '--shared-stash') { $extra += ' --shared-stash' }
    $proof = @(& "$PSScriptRoot\d2r-realm.exe" launch --check @LaunchArgs)
    $result = $LASTEXITCODE
    $proof | ForEach-Object { Write-Host $_ }
    if ($result -ne 0 -or
        $proof -cnotcontains "Client revision $($build.client_tree)" -or
        $proof -cnotcontains "Source d2-server $($build.d2_server.revision)" -or
        $proof -cnotcontains "Source d2-gateway $($build.gateway_rev)" -or
        $proof -cnotcontains 'Server d2-server.exe SHA-256 verified.' -or
        $proof -cnotcontains "3.4 gateway client arguments: --rust-gateway --d2r$extra realm --server 127.0.0.1" -or
        $proof -cnotcontains 'Packaged client SHA-256 verified. No realm connection made.') {
        throw 'The packaged launcher could not verify the 3.4 gateway command and package.'
    }
}

function Confirm-Package([string[]]$LaunchArgs, $Build) {
    Assert-PackageFile 'd2-gateway.exe' $build.gateway_sha256
    Assert-PackageFile 'd2r-realm.exe' $build.launcher_sha256
    Assert-PackageFile 'Play.cmd' $build.play_cmd_sha256
    # The Rust preflight verifies the client and any listed server. Require that server here.
    $manifest = Get-Content -LiteralPath "$PSScriptRoot\d2r-realm.manifest" -Encoding UTF8
    if ($build.gateway_rev -cnotmatch '\A[0-9a-f]{40}\z' -or
        $manifest -cnotcontains "source d2-gateway $($build.gateway_rev)" -or
        $build.d2_server.sha256 -cnotmatch '\A[0-9a-f]{64}\z' -or
        $manifest -cnotcontains "server-sha256 $($build.d2_server.sha256)") {
        throw 'Missing or inconsistent gateway revision or game server hash. Extract the full package again.'
    }
    if ($RealmProfile -eq '3.4') {
        Assert-PackageFile 'd2-server.exe' $build.d2_server.sha256
        Assert-PackageFile 'd2r-client.exe' $build.client_sha256
        if ($build.d2_server.revision -cnotmatch '\A[0-9a-f]{40}\z' -or
            $manifest -cnotcontains "source d2-server $($build.d2_server.revision)" -or
            $manifest -cnotcontains "client-sha256 $($build.client_sha256)" -or
            $manifest -cnotcontains "revision $($build.client_tree)") {
            throw 'Inconsistent 3.4 package references. Extract the full package again.'
        }
        Confirm-NativeCommand $LaunchArgs $Build
    } else {
        & "$PSScriptRoot\d2r-realm.exe" launch --check @LaunchArgs
        if ($LASTEXITCODE -ne 0) { throw 'Package verification failed. Extract the full package again.' }
    }
    Write-Host "Gateway $($build.gateway_rev) SHA-256 verified."
}

function Find-ClassicInstall {
    # Match classic114 discovery. serve-realm opens both expansion and base archives.
    if ($env:D2R_CLASSIC_DIR) {
        $paths = @($env:D2R_CLASSIC_DIR)
    } else {
        $paths = foreach ($key in 'HKEY_CURRENT_USER\Software', 'HKEY_LOCAL_MACHINE\Software',
                                  'HKEY_LOCAL_MACHINE\Software\WOW6432Node') {
            [Microsoft.Win32.Registry]::GetValue("$key\Blizzard Entertainment\Diablo II", 'InstallPath', $null)
        }
        $paths = @($paths) + @('C:\Program Files (x86)\Diablo II', 'C:\Program Files\Diablo II')
    }
    foreach ($path in $paths) {
        if (!$path -or $path -notmatch '^[A-Za-z]:[\\/]' -or $path -match '["\x00-\x1f]') { continue }
        if ([IO.File]::Exists("$path\d2data.mpq") -and [IO.File]::Exists("$path\d2exp.mpq")) {
            return [IO.Path]::GetFullPath($path)
        }
    }
    throw 'Set D2R_CLASSIC_DIR to the 1.14d installation folder containing d2data.mpq and d2exp.mpq.'
}

function Assert-NativeBuild([string[]]$Lines) {
    # Match the CASC reader's named columns and single active row. Never accept
    # a build number in an inactive row, another field or a longer number.
    $bad = '3.4 private realms require an active build 95032 installation. Check D2R_GAME and .build.info.'
    if ($Lines.Count -lt 2) { throw $bad }
    $columns = @($Lines[0].Split('|') | ForEach-Object { $_.Split('!')[0] })
    $active = [Array]::IndexOf($columns, 'Active')
    $version = [Array]::IndexOf($columns, 'Version')
    if ($active -lt 0 -or $version -lt 0 -or
        $active -ne [Array]::LastIndexOf($columns, 'Active') -or
        $version -ne [Array]::LastIndexOf($columns, 'Version')) { throw $bad }
    $found = $false
    for ($i = 1; $i -lt $Lines.Count; $i++) {
        $row = $Lines[$i].Split('|')
        if ($row.Count -le $active -or $row[$active] -cne '1') { continue }
        if ($found -or $row.Count -le $version -or $row[$version] -cnotmatch '\A(?:[0-9]+\.)*95032\z') { throw $bad }
        $found = $true
    }
    if (!$found) { throw $bad }
}

function Find-NativeInstall {
    # D2R_GAME_FILES is a cache, not the installed CASC directory.
    $path = if ($env:D2R_GAME) { $env:D2R_GAME } else { 'C:\Program Files (x86)\Diablo II Resurrected' }
    if ($path -notmatch '^[A-Za-z]:[\\/]' -or $path -match '["\x00-\x1f]' -or
        ![IO.File]::Exists("$path\.build.info") -or ![IO.Directory]::Exists("$path\Data\data")) {
        throw 'Set D2R_GAME to the installed build 95032 folder containing .build.info and Data\data.'
    }
    $info = Get-Item -LiteralPath "$path\.build.info" -Force
    if ($info.Length -gt 1MB -or ($info.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Invalid .build.info for 3.4. Check D2R_GAME.'
    }
    Assert-NativeBuild ([IO.File]::ReadAllLines($info.FullName, [Text.UTF8Encoding]::new($false, $true)))
    return [IO.Path]::GetFullPath($path)
}

function Assert-NativeCapabilities([string]$GatewayHelp, [string]$ServerHelp) {
    # Early native hosts could serve a world but lacked the two one-shot
    # character operations used by this gateway after sign-in.
    # Match advertised options and commands, not longer names or version banners.
    $option = '(?m)^[ \t]*'
    if ($GatewayHelp -cnotmatch ($option + '--profile[ \t=][^\r\n]*(?<![\w.-])3\.4(?![\w.-])') -or
        $GatewayHelp -cnotmatch ($option + '--server-exe(?=[ \t=])') -or
        $GatewayHelp -cnotmatch ($option + '--data-dir(?=[ \t=])')) {
        throw 'The packaged gateway lacks 3.4 profile support. Extract the full 3.4 package.'
    }
    if ($GatewayHelp -cnotmatch '(?<![\w.-])realm-terror-zones-v1(?![\w.-])') {
        throw 'The packaged gateway lacks realm-terror-zones-v1. Extract the full 3.4 package.'
    }
    if ($GatewayHelp -cnotmatch '(?<![\w.-])shared-stash-v1(?![\w.-])') {
        throw 'The packaged gateway lacks shared-stash-v1. Extract the full 3.4 package.'
    }
    $command = '(?m)^[ \t]*(?:d2-server(?:\.exe)?[ \t]+)?'
    # Both presets use this server. Require exact options on each command's usage line.
    # Data options may precede --d2r. Keep the command boundary and native switch order.
    $nativeStash = '(?=[ \t])[^\r\n]*[ \t](?:\[--d2r\]|--d2r)(?=[ \t])[^\r\n]*[ \t](?:\[--shared-stash\]|--shared-stash)(?=\s|$)'
    if ($ServerHelp -cnotmatch ($command + 'serve-realm' + $nativeStash) -or
        $ServerHelp -cnotmatch ($command + 'serve-control' + $nativeStash) -or
        $ServerHelp -cnotmatch '(?<![\w.-])--realm-proof-cert(?=[ \t=])' -or
        $ServerHelp -cnotmatch '(?<![\w.-])--realm-proof-key(?=[ \t=])' -or
        $ServerHelp -cnotmatch ($command + 'create-realm-character(?=\s|$)') -or
        $ServerHelp -cnotmatch ($command + 'inspect-realm-character(?=\s|$)')) {
        throw 'The packaged server lacks 3.4 realm, login proof or character support. Extract the full 3.4 package.'
    }
}

function Get-ServiceArguments([string]$Profile, [string]$Database, [string]$DataDir, [string]$ServerExe, [string]$ProofCert = '', [string]$ProofKey = '') {
    # A final dot keeps even a drive root from escaping the closing quote.
    $gatewayMode = ''
    $serverMode = 'serve-realm'
    if ($Profile -eq '3.4') {
        $gatewayMode = "--profile 3.4 --server-exe ""$ServerExe"" --data-dir ""$DataDir\."" "
        $serverMode = 'serve-realm --d2r --shared-stash'
    }
    $proofArgs = ''
    if ($ProofCert -and $ProofKey) {
        $proofArgs = " --realm-proof-cert ""$ProofCert"" --realm-proof-key ""$ProofKey"""
    }
    return @{
        Gateway = ($gatewayMode + "--database ""$Database"" --bind 127.0.0.1:6112 --mcp-bind 127.0.0.1:6113 " +
                   '--store-bind 127.0.0.1:6380 --game-port 4000 --exit-on-input-end')
        Server = ("$serverMode --data-dir ""$DataDir\."" --store 127.0.0.1:6380 --listen 127.0.0.1:4000 " +
                  "--gsid 1 --game-id 1 --game-count 100 --game-slots 4 --seats 8 --live-world --write-saves --exit-on-input-end$proofArgs")
    }
}

function Assert-Listeners($Gateway, $Server) {
    $ownedIds = foreach ($child in $Gateway, $Server) {
        if ($null -eq $child) { continue }
        if ($child.Id -isnot [int] -or $child.Id -le 0 -or $child.HasExited -isnot [bool] -or $child.HasExited) {
            throw 'Cannot verify the private realm process identity.'
        }
        $child.Id
    }
    if ($null -ne $Gateway -and $null -ne $Server -and $Gateway.Id -eq $Server.Id) {
        throw 'The gateway and game host must be distinct processes.'
    }
    # Read the local Windows listener table. A successful connect would also accept a foreign service.
    $rows = Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetTCPConnection -OperationTimeoutSec 5 -Filter (
        'State = 2 AND (LocalPort = 6112 OR LocalPort = 6113 OR LocalPort = 6380 OR LocalPort = 4000)')
    # Only a different process on an unambiguous, non-loopback IPv4 unicast
    # address can coexist. Keep both children's rows even on the wrong port.
    $relevant = foreach ($row in $rows) {
        $id = $row.OwningProcess
        if (($id -isnot [uint32] -and $id -isnot [int]) -or $id -le 0 -or $id -gt [int]::MaxValue -or
            ($row.LocalPort -isnot [uint16] -and $row.LocalPort -isnot [int]) -or
            $row.LocalPort -notin 6112, 6113, 6380, 4000) {
            throw 'Cannot verify the private realm listener identity.'
        }
        $ip = $null
        if ($row.LocalAddress -isnot [string] -or ![Net.IPAddress]::TryParse($row.LocalAddress, [ref]$ip) -or
            $ip.AddressFamily -ne [Net.Sockets.AddressFamily]::InterNetwork -or !$ip.ToString().Equals($row.LocalAddress)) {
            throw "Cannot verify the listener address on port $($row.LocalPort)."
        }
        $first = $ip.GetAddressBytes()[0]
        if ($id -notin $ownedIds -and $first -ge 1 -and $first -lt 224 -and $first -ne 127) { continue }
        $row
    }
    foreach ($port in 6112, 6113, 6380, 4000) {
        $owner = if ($port -eq 4000) { $Server } else { $Gateway }
        $found = @($relevant | Where-Object { $_ -and $_.LocalPort -eq $port })
        if (!$owner) {
            if ($found.Count) { throw "Port $port is in use. Close the other service and try again." }
        } elseif ($owner.HasExited -or $found.Count -ne 1 -or $found[0].LocalAddress -ne '127.0.0.1' -or
                  $found[0].OwningProcess -ne $owner.Id) {
            throw "Could not verify the private realm listener on port $port. No other service will be used."
        }
    }
}

function Start-RealmProcess([string]$Name, [string]$Arguments) {
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $PSScriptRoot $Name), $Arguments)
    $start.WorkingDirectory = $PSScriptRoot
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    return [Diagnostics.Process]::Start($start)
}

function Get-RealmHelp([string]$Name) {
    $child = Start-RealmProcess $Name '--help'
    try {
        $child.StandardInput.Close()
        $stdout = $child.StandardOutput.ReadToEndAsync()
        $stderr = $child.StandardError.ReadToEndAsync()
        if (!$child.WaitForExit(15000)) {
            $child.Kill()
            throw "$Name --help timed out."
        }
        if ($child.ExitCode -ne 0 -or !$stdout.Wait(1000) -or !$stderr.Wait(1000)) {
            throw "Cannot check 3.4 capabilities with $Name --help."
        }
        return $stdout.Result
    } finally { $child.Dispose() }
}

function Confirm-NativeCapabilities {
    $gatewayHelp = Get-RealmHelp 'd2-gateway.exe'
    $serverHelp = Get-RealmHelp 'd2-server.exe'
    Assert-NativeCapabilities $gatewayHelp $serverHelp
}

function Wait-RealmService($Service, [string]$ReadyLine, $Gateway) {
    # The host binds before building its first world and publishing to the store.
    # Only the owned child's flushed announcement confirms that work finished.
    $null = $Service.StandardError.BaseStream.CopyToAsync([Console]::OpenStandardError())
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $read = $Service.StandardOutput.ReadLineAsync()
    while ($timer.ElapsedMilliseconds -lt 120000) {
        if ($Gateway.HasExited) { throw "Gateway exited during startup (code $($Gateway.ExitCode))." }
        if ($Service.HasExited) { throw "Game host exited during startup (code $($Service.ExitCode))." }
        if (!$read.Wait(200)) { continue }
        if ($null -eq $read.Result) { throw "Output closed before '$ReadyLine'." }
        if ($read.Result -ceq $ReadyLine) {
            $null = $Service.StandardOutput.BaseStream.CopyToAsync([Console]::OpenStandardOutput())
            return
        }
        $read = $Service.StandardOutput.ReadLineAsync()
    }
    throw "Timed out waiting for '$ReadyLine'."
}

function Stop-RealmService($Service, [string]$Name) {
    if (!$Service) { return }
    try {
        if (!$Service.HasExited) {
            $Service.StandardInput.Close()
            if (!$Service.WaitForExit(60000)) {
                $Service.Kill()
                $null = $Service.WaitForExit(5000)
                throw "$Name did not stop in 60 seconds. Shutdown was forced. Recent progress may be lost."
            }
        }
        if ($Service.ExitCode -ne 0) { throw "$Name exited with code $($Service.ExitCode)." }
    } finally {
        $Service.Dispose()
    }
}

$gateway = $server = $play = $null
$tlsDir = $proofCert = $proofKey = $null
$code = 1
$locks = [Collections.Generic.List[IO.FileStream]]::new()
try {
    if ($PackageCapabilities -and (!$Check -or $RealmProfile -ne '3.4' -or $PSScriptRoot -notmatch '^[A-Za-z]:\\')) {
        throw 'Package capability verification requires -RealmProfile 3.4 -Check on a local drive.'
    }
    $launchArgs = @('--server', '127.0.0.1', '--in-window', '--rust-gateway')
    if ($RealmProfile -eq '3.4') {
        $launchArgs += '--d2r'
        # Hold the exact package files read-only across verification, service startup
        # and the gateway's later use of the server executable for character creation.
        foreach ($name in 'BUILD.json', 'd2r-realm.manifest', 'Play.cmd', 'd2r-realm.exe',
                          'd2r-client.exe', 'd2-gateway.exe', 'd2-server.exe') {
            $locks.Add([IO.File]::Open((Join-Path $PSScriptRoot $name), 'Open', 'Read', 'Read'))
        }
    }
    $build = Get-Content -LiteralPath "$PSScriptRoot\BUILD.json" -Raw -Encoding UTF8 | ConvertFrom-Json
    Confirm-Package $launchArgs $build
    # Ordinary --check ends before installation discovery or any service help probes.
    if ($Check -and !$PackageCapabilities) { exit 0 }

    # cmd.exe cannot keep a UNC working directory for the relative Play.cmd command.
    if ($PSScriptRoot -notmatch '^[A-Za-z]:\\') { throw 'Extract the package to a local drive before playing.' }
    if ($RealmProfile -eq '3.4') {
        if (!$Check) { $dataDir = Find-NativeInstall }
        # The exact files remain locked. Only forward the extension after positive
        # help evidence, then verify the final command before starting services.
        Confirm-NativeCapabilities
        $launchArgs += '--realm-terror-zones', '--shared-stash'
        Confirm-NativeCommand $launchArgs $build
        if ($PackageCapabilities) {
            [Console]::Out.WriteLine("3.4 realm CLI verified: $($build.gateway_sha256) $($build.d2_server.sha256)")
            exit 0
        }
        $env:D2R_GAME = $dataDir
        $env:D2R_GAME_FILES_OFFLINE = $null
        Write-Host '3.4 installation build 95032 selected.'
    } else {
        $dataDir = Find-ClassicInstall
        $env:D2R_CLASSIC_DIR = $dataDir
    }
    $local = [Environment]::GetFolderPath('LocalApplicationData')
    if ($local -notmatch '^[A-Za-z]:\\') { throw 'The local application data folder is unavailable.' }
    $folder = Join-Path $local "d2r-client\realms\$RealmProfile"
    $database = Join-Path $folder 'realm.redb'
    Assert-Listeners $null $null
    $null = [IO.Directory]::CreateDirectory($folder)
    # Generate a per-run ephemeral self-signed localhost identity in a private temp dir
    # so the local private realm runs TLS 1.3 + 0xED v2 proof without shipping any static CA.
    $tlsDir = Join-Path $folder ("tls-$PID-" + [Guid]::NewGuid().ToString('N'))
    $null = [IO.Directory]::CreateDirectory($tlsDir)
    $proofCert = Join-Path $tlsDir 'cert.pem'
    $proofKey = Join-Path $tlsDir 'key.pem'
    & "$PSScriptRoot\d2r-realm.exe" ephemeral-cert --cert $proofCert --key $proofKey --name localhost
    if ($LASTEXITCODE -ne 0 -or ![IO.File]::Exists($proofCert) -or ![IO.File]::Exists($proofKey)) {
        throw 'Could not generate the ephemeral TLS certificate for the local private realm.'
    }
    $serviceArgs = Get-ServiceArguments $RealmProfile $database $dataDir (Join-Path $PSScriptRoot 'd2-server.exe') $proofCert $proofKey
    Write-Host "Starting the $RealmProfile local realm. Use a unique local test password and keep realm.redb private."
    # Both pinned services must accept their profile-specific switches, announce
    # readiness and own the expected listeners. Never retry with classic arguments.
    $gateway = Start-RealmProcess 'd2-gateway.exe' $serviceArgs.Gateway
    Wait-RealmService $gateway 'gateway listening 127.0.0.1:6112 127.0.0.1:6113' $gateway
    Assert-Listeners $gateway $null

    $server = Start-RealmProcess 'd2-server.exe' $serviceArgs.Server
    Wait-RealmService $server 'listening on 127.0.0.1:4000' $gateway
    Assert-Listeners $gateway $server

    # Fixed command, no credentials. Play.cmd selects the checked window and the launcher records the revisions.
    $clientLaunchArgs = @($launchArgs) + @('--realm-proof-ca', """$proofCert""", '--realm-proof-server-name', 'localhost')
    $start = [Diagnostics.ProcessStartInfo]::new(
        (Join-Path ([Environment]::SystemDirectory) 'cmd.exe'),
        ('/d /c .\Play.cmd ' + ($clientLaunchArgs -join ' ')))
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $PSScriptRoot
    $play = [Diagnostics.Process]::Start($start)
    while (!$play.WaitForExit(250)) {
        if ($gateway.HasExited -or $server.HasExited) { throw 'A private realm service stopped unexpectedly.' }
    }
    $code = $play.ExitCode
} catch {
    [Console]::Error.WriteLine("Local realm: $($_.Exception.Message)")
} finally {
    # On a service failure, also close the sign-in tree we started. Never target a process by name.
    if ($play) {
        try {
            if (!$play.HasExited) {
                & "$([Environment]::SystemDirectory)\taskkill.exe" /PID $play.Id /T /F
                if ($LASTEXITCODE -ne 0 -and !$play.HasExited) { throw 'Close the game window manually.' }
            }
        } catch {
            [Console]::Error.WriteLine("Local realm: $($_.Exception.Message)")
            $code = 1
        } finally { $play.Dispose() }
    }
    foreach ($service in $server, $gateway) {
        if (!$service) { continue }
        try {
            Stop-RealmService $service ([IO.Path]::GetFileName($service.StartInfo.FileName))
        } catch {
            [Console]::Error.WriteLine("Local realm: $($_.Exception.Message)")
            $code = 1
        }
    }
    foreach ($lock in $locks) { $lock.Dispose() }
    if ($tlsDir -and [IO.Directory]::Exists($tlsDir)) {
        try {
            if ($proofKey -and [IO.File]::Exists($proofKey)) {
                $len = (Get-Item -LiteralPath $proofKey -Force).Length
                if ($len -gt 0 -and $len -le 65536) {
                    [IO.File]::WriteAllBytes($proofKey, [byte[]]::new($len))
                }
            }
            [IO.Directory]::Delete($tlsDir, $true)
        } catch {
            [Console]::Error.WriteLine("Local realm: $($_.Exception.Message)")
        }
    }
}
exit $code
