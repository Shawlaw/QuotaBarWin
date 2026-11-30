#requires -Version 7.0
<#
.SYNOPSIS
Regenerates the T01 baseline goldens (CLI stdout/exit codes, on-disk snapshot
cache, config shape) from a built `quotabarwin-cli` binary.

.DESCRIPTION
Everything runs against fake `node` providers inside a throw-away temp
directory: no network, no real accounts, no real config directory is read or
written (every CLI call passes --config except the ones that fail during
argument parsing). Raw stdout/stderr bytes are captured per scenario, then
normalized (see README.md "Normalization rules") and written next to this
script. Each JSON/TXT golden gets a sibling *.meta.json with the exit code.

.EXAMPLE
pwsh -File generate.ps1 -Exe C:\path\to\target\debug\quotabarwin-cli.exe
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$Exe,
    [string]$OutDir = $PSScriptRoot,
    [switch]$KeepTemp
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Exe = (Resolve-Path $Exe).Path
$nodeExe = (Get-Command node -CommandType Application | Select-Object -First 1).Source
$utf8 = [Text.UTF8Encoding]::new($false)

$guid = [guid]::NewGuid().ToString('N')
$root = Join-Path $env:TEMP "qbw-golden-$guid"
$cfgDir = Join-Path $root 'cfg'      # <- <CONFIG_DIR> in the goldens
$workDir = Join-Path $root 'cwd'     # cwd of every CLI call
$rawDir = Join-Path $root 'raw'      # raw byte captures (diagnostics only)
$verifyDir = Join-Path $root 'verify' # byte-identity check of the config splice
$config = Join-Path $cfgDir 'config.quotaBarWin.json'
$appDataConfig = Join-Path $env:APPDATA 'QuotaBarWin\config.quotaBarWin.json'

# Same fake Providers as quota.rs `mod tests` (`remote_provider`,
# `broken_remote_provider`): two healthy node Providers plus one whose cache
# dir is missing and whose manifest URL fails locally.
$fakeProviders = @(
    @{ id = 'golden-ok-a'; name = 'Golden A'; usedPercent = 28; version = '1.0.0'
       manifestUrl = 'https://example.com/provider.json'; sourceUrl = 'https://example.com/provider.cjs'; withCache = $true }
    @{ id = 'golden-ok-b'; name = 'Golden B'; usedPercent = 64; version = '1.0.0'
       manifestUrl = 'https://example.com/provider.json'; sourceUrl = 'https://example.com/provider.cjs'; withCache = $true }
    @{ id = 'golden-broken'; name = 'Golden Broken'; usedPercent = $null; version = $null
       manifestUrl = 'missing-test-manifest/provider.json'; sourceUrl = 'missing-test-manifest/provider.cjs'; withCache = $false }
)

# `remote_provider_commands::remote_provider_dir_for_config_dir` is
# `<config-dir>\providers/remote/<id>`: PathBuf::join("providers/remote") keeps the
# forward slash literally, so the persisted providerDir uses mixed separators
# (PowerShell's Join-Path would normalize them away, hence the string concat).
# The flat legacy layout (provider.json + provider.cjs directly in the provider
# dir, no current.json) is what the quota.rs test helper creates.
function ProviderDir([string]$id) { $cfgDir + '\providers/remote/' + $id }

function Invoke-Cli([string]$Name, [string[]]$CliArgs) {
    $psi = [Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $Exe
    $psi.WorkingDirectory = $workDir
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($a in $CliArgs) { $psi.ArgumentList.Add($a) }
    $p = [Diagnostics.Process]::new()
    $p.StartInfo = $psi
    [void]$p.Start()
    $out = [IO.MemoryStream]::new()
    $err = [IO.MemoryStream]::new()
    $errTask = $p.StandardError.BaseStream.CopyToAsync($err)
    $p.StandardOutput.BaseStream.CopyTo($out)
    $p.WaitForExit()
    [void]$errTask.GetAwaiter().GetResult() # Task (not Task<T>) still yields a VoidTaskResult value
    [IO.File]::WriteAllBytes((Join-Path $rawDir "$Name.stdout"), $out.ToArray())
    [IO.File]::WriteAllBytes((Join-Path $rawDir "$Name.stderr"), $err.ToArray())
    [IO.File]::WriteAllText((Join-Path $rawDir "$Name.exit"), "$($p.ExitCode)")
    $result = @{ name = $Name; args = $CliArgs; stdout = $out.ToArray(); stderr = $err.ToArray(); exit = $p.ExitCode }
    Write-Host ("[{0,3}] {1,-28} stdout={2}B stderr={3}B :: {4}" -f $result.exit, $Name, $out.Length, $err.Length, ($CliArgs -join ' '))
    return $result
}

# Exactly the on-disk bytes the quota.rs helpers write.
function Write-ProviderCache($p) {
    $dir = ProviderDir $p.id
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    # serde_json::json!({...}).to_string() -> compact, key order as written.
    $manifest = '{"schemaVersion":1,"id":"' + $p.id + '","displayName":"' + $p.name + '","version":"1.0.0","runtime":"node","entry":"provider.cjs","requiredEnvVars":[],"output":"provider-snapshot-v1"}'
    $source = 'console.log(JSON.stringify({id:"' + $p.id + '",name:"' + $p.name + '",status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly",usedPercent:' + $p.usedPercent + ',confidence:"exact"}]}));'
    [IO.File]::WriteAllText((Join-Path $dir 'provider.json'), $manifest, $utf8)
    [IO.File]::WriteAllText((Join-Path $dir 'provider.cjs'), $source, $utf8)
}

function Format-ProviderJson($p) {
    $providerDirJson = 'null'
    if ($p.withCache) { $providerDirJson = '"' + ((ProviderDir $p.id).Replace('\', '\\')) + '"' }
    $versionJson = 'null'
    if ($p.version) { $versionJson = '"' + $p.version + '"' }
    # Field order and indentation mirror serde_json::to_string_pretty of
    # ProviderConfig::Remote (tag first, setupLastTestedAt skipped when None).
    @(
        '    {',
        '      "kind": "remote",',
        ('      "id": "{0}",' -f $p.id),
        ('      "name": "{0}",' -f $p.name),
        '      "enabled": true,',
        ('      "version": {0},' -f $versionJson),
        ('      "manifestUrl": "{0}",' -f $p.manifestUrl),
        ('      "sourceUrl": "{0}",' -f $p.sourceUrl),
        ('      "providerDir": {0},' -f $providerDirJson),
        '      "runtime": "node",',
        '      "resolvedRuntime": null,',
        '      "proxyUrl": null,',
        '      "autoUpdate": false,',
        '      "updateIntervalSeconds": 3600,',
        '      "timeoutSeconds": 30,',
        '      "trustedChecksum": null,',
        '      "installedAt": null,',
        '      "updatedAt": null,',
        '      "lastCheckedAt": null,',
        '      "windowLabelOverrides": {},',
        '      "visibleWindowIds": [],',
        '      "showInTray": true,',
        '      "notificationsEnabled": true,',
        '      "showInScreenshot": true,',
        '      "envVars": {},',
        '      "setupState": "ready"',
        '    }'
    ) -join "`n"
}

# Splices the fake providers into the byte-exact default config the CLI wrote.
function New-FakeConfigText([string]$defaultConfigText) {
    $tail = "  `"providers`": []`n}"
    if (-not $defaultConfigText.EndsWith($tail, [StringComparison]::Ordinal)) {
        throw 'Unexpected default config tail; refusing to splice.'
    }
    $head = $defaultConfigText.Substring(0, $defaultConfigText.Length - $tail.Length)
    $providers = ($fakeProviders | ForEach-Object { Format-ProviderJson $_ }) -join ",`n"
    return $head + "  `"providers`": [`n" + $providers + "`n  ]`n}"
}

function Replace-PathForms([string]$text, [string]$path, [string]$token) {
    # JSON-escaped (\\) first because it is the longest, then raw (\), then /.
    foreach ($form in @($path.Replace('\', '\\'), $path, $path.Replace('\', '/'))) {
        $text = [regex]::Replace($text, [regex]::Escape($form), $token, [Text.RegularExpressions.RegexOptions]::IgnoreCase)
    }
    return $text
}

function Normalize-Text([string]$text) {
    # R1: RFC 3339 timestamps -> <TS>
    $text = [regex]::Replace($text, '\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})', '<TS>')
    # R2: non-deterministic run duration -> <DURATION_MS> (kept a JSON string)
    $text = [regex]::Replace($text, '("durationMs"\s*:\s*)\d+', '$1"<DURATION_MS>"')
    # R3: temp config directory -> <CONFIG_DIR>   R4: node -> <NODE_EXE>   R5: CLI exe -> <EXE>
    $text = Replace-PathForms $text $cfgDir '<CONFIG_DIR>'
    $text = Replace-PathForms $text $nodeExe '<NODE_EXE>'
    $text = Replace-PathForms $text $Exe '<EXE>'
    # R6: std::io::Error text is the OS UI-language message ("系统找不到指定的路径。" on a
    # zh-CN Windows, "The system cannot find the path specified." on en-US); keep the code.
    $text = [regex]::Replace($text, '(IO error: ).*?\s(\(os error \d+\))', '$1<OS_ERROR_MESSAGE> $2')
    return $text
}

function Assert-Clean([string]$text, [string]$name) {
    # Path-delimited AppData only: `--help` legitimately says "portable/AppData config".
    $forbidden = @('qbw-golden-', $env:USERNAME, '[/\\]AppData[/\\]', 'Program Files', 'C:\\\\Users', 'C:\\Users', 'C:/Users')
    foreach ($pattern in $forbidden) {
        if ($pattern -and [regex]::IsMatch($text, [regex]::Escape($pattern), [Text.RegularExpressions.RegexOptions]::IgnoreCase)) {
            throw "Golden '$name' still contains a machine-specific value (matched forbidden pattern #$([array]::IndexOf($forbidden, $pattern)))."
        }
    }
}

# A CLI stdout golden: exact bytes after normalization, plus its exit-code meta.
function Write-StdoutGolden([string]$name, [byte[]]$bytes, [int]$exitCode) {
    $text = Normalize-Text ($utf8.GetString($bytes))
    Assert-Clean $text $name
    [IO.File]::WriteAllText((Join-Path $OutDir $name), $text, $utf8)
    [IO.File]::WriteAllText((Join-Path $OutDir ($name -replace '(\.json|\.txt)$', '.meta.json')), ('{{"exitCode": {0}, "stderrEmpty": true}}' -f $exitCode) + "`n", $utf8)
}

# A golden copied from a file the CLI wrote to disk (no exit code of its own).
function Write-DiskGolden([string]$name, [byte[]]$bytes) {
    $text = Normalize-Text ($utf8.GetString($bytes))
    Assert-Clean $text $name
    [IO.File]::WriteAllText((Join-Path $OutDir $name), $text, $utf8)
}

function Get-Sha256([string]$path) { (Get-FileHash -Algorithm SHA256 -Path $path).Hash }

$appDataBefore = if (Test-Path $appDataConfig) { (Get-Item $appDataConfig).LastWriteTimeUtc } else { 'absent' }
try {
    foreach ($d in $cfgDir, $workDir, $rawDir, $verifyDir) { New-Item -ItemType Directory -Path $d -Force | Out-Null }
    Write-Host "temp root: $root"

    # 1. First --cached run: load_or_create_config writes the default schema-29
    #    config, then --cached fails because no snapshot exists yet.
    $r = Invoke-Cli 'step1-get-cached-no-cache-default' @('get', '--config', $config, '--cached')
    if ($r.stderr.Length -ne 0) { throw 'step1 wrote to stderr' }
    if ($r.exit -ne 20) { throw "step1 expected exit 20, got $($r.exit)" }
    $defaultConfigBytes = [IO.File]::ReadAllBytes($config)
    Write-DiskGolden 'config-default-schema29.json' $defaultConfigBytes
    $step1Stdout = $r.stdout

    # 2. Splice the fake providers and create the two healthy provider caches.
    $fakeConfigText = New-FakeConfigText ($utf8.GetString($defaultConfigBytes))
    [IO.File]::WriteAllText($config, $fakeConfigText, $utf8)
    foreach ($p in $fakeProviders | Where-Object { $_.withCache }) { Write-ProviderCache $p }
    $configShaBefore = Get-Sha256 $config

    # Prove the splice is byte-identical to what save_config_to_path emits: a
    # schema-28 copy gets migrated to 29 by the CLI itself (28->29 only adds
    # showInScreenshot when absent), so the rewritten file is Rust's rendering.
    $verifyConfig = Join-Path $verifyDir 'config.quotaBarWin.json'
    [IO.File]::WriteAllText($verifyConfig, $fakeConfigText.Replace('"schemaVersion": 29', '"schemaVersion": 28'), $utf8)
    $null = Invoke-Cli 'verify-migrate-28-to-29' @('get', '--config', $verifyConfig, '--cached')
    $rustBytes = [IO.File]::ReadAllBytes($verifyConfig)
    $spliceSha = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($utf8.GetBytes($fakeConfigText)))
    $rustSha = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($rustBytes))
    if ($spliceSha -ne $rustSha) {
        [IO.File]::WriteAllBytes((Join-Path $rawDir 'rust-written-config.json'), $rustBytes)
        throw "Spliced config is not byte-identical to the Rust-written config; keeping temp for diff (rust-written-config.json)."
    }
    Write-Host 'config splice verified byte-identical to save_config_to_path output'

    # 3. Scenarios (see README table).
    $r = Invoke-Cli 'cli-get-cached-no-cache' @('get', '--config', $config, '--cached')
    if ($r.exit -ne 20) { throw "cli-get-cached-no-cache expected exit 20, got $($r.exit)" }
    if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($r.stdout)) -ne [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($step1Stdout))) {
        throw 'step1 and step3 --cached outputs differ'
    }
    Write-StdoutGolden 'cli-get-cached-no-cache.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-get-refresh' @('get', '--config', $config)
    if ($r.exit -ne 0) { throw "cli-get-refresh expected exit 0, got $($r.exit)" }
    Write-StdoutGolden 'cli-get-refresh.json' $r.stdout $r.exit

    # On-disk artefacts written by the refresh.
    $cachePath = Join-Path $cfgDir 'last_snapshot.quotaBarWin.json'
    $eventsPath = Join-Path $cfgDir 'events.quotaBarWin.json'
    Write-DiskGolden 'cache-after-refresh.json' ([IO.File]::ReadAllBytes($cachePath))
    if (Test-Path $eventsPath) {
        Write-DiskGolden 'events-after-refresh.json' ([IO.File]::ReadAllBytes($eventsPath))
    } else {
        # The baseline does not create the event history on a first refresh:
        # detect_provider_events only diffs Providers present in both the previous
        # and the current snapshot, and append_events writes nothing for an empty batch.
        [IO.File]::WriteAllText((Join-Path $OutDir 'events-after-refresh.json'), "{`n  `"exists`": false,`n  `"note`": `"The baseline does not write events.quotaBarWin.json on a first refresh: detect_provider_events only diffs Providers present in both the previous and the current snapshot, and append_events persists nothing for an empty batch.`"`n}`n", $utf8)
    }
    if ((Get-Sha256 $config) -ne $configShaBefore) { throw 'refresh rewrote the config file' }
    Write-DiskGolden 'config-schema29-fake.json' ([IO.File]::ReadAllBytes($config))

    Write-Host 'config dir after refresh:'
    Get-ChildItem $cfgDir -Recurse -Force -File | ForEach-Object { Write-Host ("  {0,8}  {1}" -f $_.Length, $_.FullName.Substring($cfgDir.Length + 1)) }
    Write-Host '--- quotabarwin.log (temp config dir replaced) ---'
    (Get-Content (Join-Path $cfgDir 'quotabarwin.log')) -replace [regex]::Escape($cfgDir), '<CONFIG_DIR>' | ForEach-Object { Write-Host "  $_" }
    Write-Host '---'

    $r = Invoke-Cli 'cli-get-cached-after-refresh' @('get', '--config', $config, '--cached')
    if ($r.exit -ne 0) { throw "cli-get-cached-after-refresh expected exit 0, got $($r.exit)" }
    Write-StdoutGolden 'cli-get-cached-after-refresh.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-get-provider-cached' @('get', '--config', $config, '--provider', 'golden-ok-a', '--cached')
    Write-StdoutGolden 'cli-get-provider-cached.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-get-provider-missing' @('get', '--config', $config, '--provider', 'does-not-exist', '--cached')
    Write-StdoutGolden 'cli-get-provider-missing.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-check-ready' @('check', '--config', $config, '--provider', 'golden-ok-a', '--window', 'weekly', '--min-remaining-percent', '50', '--cached')
    Write-StdoutGolden 'cli-check-ready.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-check-low' @('check', '--config', $config, '--provider', 'golden-ok-b', '--window', 'weekly', '--min-remaining-percent', '50', '--cached')
    Write-StdoutGolden 'cli-check-low.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-check-unknown' @('check', '--config', $config, '--provider', 'golden-broken', '--window', 'weekly', '--min-remaining-percent', '50', '--cached')
    Write-StdoutGolden 'cli-check-unknown.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-check-invalid-threshold' @('check', '--config', $config, '--min-remaining-percent', '200', '--cached')
    Write-StdoutGolden 'cli-check-invalid-threshold.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-get-usage' @('get', '--bogus-flag')
    Write-StdoutGolden 'cli-get-usage.json' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-version' @('--version')
    Write-StdoutGolden 'cli-version.txt' $r.stdout $r.exit

    $r = Invoke-Cli 'cli-help' @('--help')
    Write-StdoutGolden 'cli-help.txt' $r.stdout $r.exit

    if ((Get-Sha256 $config) -ne $configShaBefore) { throw 'a cached scenario rewrote the config file' }
}
finally {
    $appDataAfter = if (Test-Path $appDataConfig) { (Get-Item $appDataConfig).LastWriteTimeUtc } else { 'absent' }
    Write-Host "AppData config untouched: $($appDataBefore -eq $appDataAfter) ($appDataAfter)"
    if ($KeepTemp) {
        Write-Host "keeping temp root (raw captures under $rawDir): $root"
    } elseif ($root.StartsWith((Join-Path $env:TEMP 'qbw-golden-'), [StringComparison]::OrdinalIgnoreCase) -and (Test-Path $root)) {
        Remove-Item -Recurse -Force $root
        Write-Host "removed temp root $root"
    }
}
