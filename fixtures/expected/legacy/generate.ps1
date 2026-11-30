#requires -Version 7.0
<#
.SYNOPSIS
Regenerates the T01 baseline goldens (CLI stdout/exit codes, on-disk snapshot
cache, config shape, Local Integration API bodies) from a built
`quotabarwin-cli` binary.

.DESCRIPTION
Everything runs against fake `node` providers inside a throw-away temp
directory: no network, no real accounts, no real config directory is read or
written (every CLI call passes --config except the ones that fail during
argument parsing). Raw stdout/stderr bytes are captured per scenario, then
normalized (see README.md "Normalization rules") and written next to this
script. Each CLI JSON/TXT golden gets a sibling *.meta.json with the exit code.

Point -Exe at the BASELINE build (fc3bea3, prints `QuotaBarWin CLI 1.9.1(fc3bea3)`)
to reproduce the committed goldens, or at a candidate build to diff against them.

.EXAMPLE
pwsh -File generate.ps1 -Exe C:\path\to\target\debug\quotabarwin-cli.exe

.EXAMPLE
pwsh -File generate.ps1 -Exe C:\path\to\target\debug\quotabarwin-cli.exe -WithApi
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$Exe,
    [string]$OutDir = $PSScriptRoot,
    [switch]$KeepTemp,
    # Also regenerate the api-*.json goldens with the throwaway harness in
    # api-harness.rs.txt (appended to src-tauri/src/local_api.rs, run via
    # `cargo test --lib api_golden_harness`, then restored byte-for-byte).
    [switch]$WithApi
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Exe = (Resolve-Path $Exe).Path
$nodeExe = (Get-Command node -CommandType Application | Select-Object -First 1).Source
$utf8 = [Text.UTF8Encoding]::new($false)
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path

$guid = [guid]::NewGuid().ToString('N')
$root = Join-Path $env:TEMP "qbw-golden-$guid"
$cfgDir = Join-Path $root 'cfg'      # <- <CONFIG_DIR> in the goldens
$workDir = Join-Path $root 'cwd'     # cwd of every CLI call
$rawDir = Join-Path $root 'raw'      # raw byte captures (diagnostics only)
$apiRawDir = Join-Path $rawDir 'api' # raw HTTP responses of the API harness
$verifyDir = Join-Path $root 'verify' # byte-identity check of the config splice
$config = Join-Path $cfgDir 'config.quotaBarWin.json'
$appDataConfig = Join-Path $env:APPDATA 'QuotaBarWin\config.quotaBarWin.json'

# Same fake Providers as quota.rs `mod tests` (`remote_provider`,
# `broken_remote_provider`): two healthy node Providers plus one whose cache
# dir is missing and whose manifest URL fails locally.
$healthyManifest = 'https://example.com/provider.json'
$healthySource = 'https://example.com/provider.cjs'
$missingManifest = 'missing-test-manifest/provider.json'
$missingSource = 'missing-test-manifest/provider.cjs'
$fakeProviders = @(
    @{ id = 'golden-ok-a'; name = 'Golden A'; usedPercent = 28; version = '1.0.0'; withCache = $true
       manifestUrl = $healthyManifest; sourceUrl = $healthySource; source = $null }
    @{ id = 'golden-ok-b'; name = 'Golden B'; usedPercent = 64; version = '1.0.0'; withCache = $true
       manifestUrl = $healthyManifest; sourceUrl = $healthySource; source = $null }
    @{ id = 'golden-broken'; name = 'Golden Broken'; usedPercent = $null; version = $null; withCache = $false
       manifestUrl = $missingManifest; sourceUrl = $missingSource; source = $null }
)
# Fourth fake Provider used only by the missing-percentage scenario: its window
# carries no percentages at all, so `check` cannot assess it.
$noPctProvider = @{ id = 'golden-nopct'; name = 'Golden NoPct'; usedPercent = $null; version = '1.0.0'; withCache = $true
    manifestUrl = $healthyManifest; sourceUrl = $healthySource
    source = 'console.log(JSON.stringify({id:"golden-nopct",name:"Golden NoPct",status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly"}]}));' }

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
    $shownArgs = ($CliArgs | ForEach-Object { $_ -replace [regex]::Escape($cfgDir), '<CONFIG_DIR>' }) -join ' '
    Write-Host ("[{0,3}] {1,-32} stdout={2,4}B stderr={3}B :: {4}" -f $p.ExitCode, $Name, $out.Length, $err.Length, $shownArgs)
    return @{ name = $Name; args = $CliArgs; stdout = $out.ToArray(); stderr = $err.ToArray(); exit = $p.ExitCode }
}

# Exactly the on-disk bytes the quota.rs helpers write (source override for golden-nopct).
function Write-ProviderCache($p) {
    $dir = ProviderDir $p.id
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    # serde_json::json!({...}).to_string() -> compact, key order as written.
    $manifest = '{"schemaVersion":1,"id":"' + $p.id + '","displayName":"' + $p.name + '","version":"1.0.0","runtime":"node","entry":"provider.cjs","requiredEnvVars":[],"output":"provider-snapshot-v1"}'
    $source = $p.source
    if (-not $source) {
        $source = 'console.log(JSON.stringify({id:"' + $p.id + '",name:"' + $p.name + '",status:"ok",updatedAt:null,windows:[{id:"weekly",label:"Weekly",usedPercent:' + $p.usedPercent + ',confidence:"exact"}]}));'
    }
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

# Splices the given providers into the byte-exact default config the CLI wrote.
function New-FakeConfigText([string]$defaultConfigText, $providers) {
    $tail = "  `"providers`": []`n}"
    if (-not $defaultConfigText.EndsWith($tail, [StringComparison]::Ordinal)) {
        throw 'Unexpected default config tail; refusing to splice.'
    }
    $head = $defaultConfigText.Substring(0, $defaultConfigText.Length - $tail.Length)
    $providersText = ($providers | ForEach-Object { Format-ProviderJson $_ }) -join ",`n"
    return $head + "  `"providers`": [`n" + $providersText + "`n  ]`n}"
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
    # R7: API health reports the build's display version (CARGO_PKG_VERSION + git short hash).
    $text = [regex]::Replace($text, '("appVersion":")[^"]*(")', '$1<APP_VERSION>$2')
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
function Get-Sha256Hex([byte[]]$bytes) { [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)) }

# Runs one CLI scenario, asserts exit code and empty stderr, and writes its
# stdout golden (unless -NoGolden: internal steps only).
function Invoke-Scenario([string]$name, [int]$expectedExit, [string[]]$cliArgs, [switch]$NoGolden, [string]$ext = 'json') {
    $r = Invoke-Cli $name $cliArgs
    if ($r.exit -ne $expectedExit) { throw "$name expected exit $expectedExit, got $($r.exit)" }
    if ($r.stderr.Length -ne 0) { throw "$name wrote to stderr" }
    if (-not $NoGolden) { Write-StdoutGolden "$name.$ext" $r.stdout $r.exit }
    return $r
}

# Removes a provider cache dir only when it really is the expected temp path.
function Remove-ProviderCacheDir([string]$id) {
    $expected = [IO.Path]::GetFullPath((ProviderDir $id))
    if (-not (Test-Path -LiteralPath $expected)) { return }
    $resolved = [IO.Path]::GetFullPath((Resolve-Path -LiteralPath $expected).Path)
    if ($resolved -ne $expected -or -not $resolved.StartsWith($cfgDir, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to remove unexpected path $resolved"
    }
    Remove-Item -Recurse -Force -LiteralPath $resolved
}

# Appends api-harness.rs.txt to src-tauri/src/local_api.rs, runs each harness case
# in its own `cargo test` process (fresh in-memory snapshot cache, like a fresh
# app start), and restores the source byte-for-byte (also on failure).
function Invoke-ApiHarness {
    $source = Join-Path $repoRoot 'src-tauri/src/local_api.rs'
    $original = [IO.File]::ReadAllBytes($source)
    New-Item -ItemType Directory -Path $apiRawDir -Force | Out-Null
    Push-Location $repoRoot
    try {
        [IO.File]::AppendAllText($source, "`n" + [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'api-harness.rs.txt')), $utf8)
        $env:QBW_GOLDEN_API_OUT = $apiRawDir
        $env:QBW_GOLDEN_API_CFG = $cfgDir
        foreach ($case in 'a_healthy_state', 'b_no_snapshot', 'c_snapshot_unavailable', 'd_refresh_in_progress', 'e_network_auth') {
            Write-Host "running throwaway API harness case $case (cargo test --lib api_golden_harness::$case)..."
            & cargo test --manifest-path src-tauri/Cargo.toml --lib "api_golden_harness::$case" -- --nocapture 2>&1 |
                ForEach-Object { if ("$_" -match 'captured |test result|^error|panicked|FAILED') { Write-Host "  $_" } }
            if ($LASTEXITCODE -ne 0) { throw "API harness case $case failed (cargo exit $LASTEXITCODE)" }
        }
    } finally {
        Pop-Location
        [IO.File]::WriteAllBytes($source, $original)
        Remove-Item Env:QBW_GOLDEN_API_OUT, Env:QBW_GOLDEN_API_CFG -ErrorAction SilentlyContinue
    }
    if ((Get-Sha256Hex $original) -ne (Get-Sha256 $source)) { throw 'local_api.rs was not restored' }
}

# Turns one raw HTTP response of the harness into an api-*.json body golden
# (exact body bytes, no trailing newline) plus a status/headers meta file.
# The Date header is real but non-deterministic and deliberately not recorded.
function Import-ApiGolden([string]$name, [int]$expectedStatus, [string]$method, [string]$path) {
    $raw = $utf8.GetString([IO.File]::ReadAllBytes((Join-Path $apiRawDir "$name.http")))
    $split = $raw.IndexOf("`r`n`r`n", [StringComparison]::Ordinal)
    if ($split -lt 0) { throw "no header terminator in $name.http" }
    $head = $raw.Substring(0, $split)
    $body = Normalize-Text $raw.Substring($split + 4)
    Assert-Clean $body $name
    $status = [int][regex]::Match($head, '^HTTP/1\.1 (\d{3})').Groups[1].Value
    if ($status -ne $expectedStatus) { throw "$name expected HTTP $expectedStatus, got $status" }
    $server = [regex]::Match($head, '(?im)^Server:\s*(.+?)\r?$').Groups[1].Value
    $contentType = [regex]::Match($head, '(?im)^Content-Type:\s*(.+?)\r?$').Groups[1].Value
    $cacheControl = [regex]::Match($head, '(?im)^Cache-Control:\s*(.+?)\r?$').Groups[1].Value
    if ($server -ne 'tiny-http (Rust)' -or $contentType -ne 'application/json; charset=utf-8' -or $cacheControl -ne 'no-store') { throw "$name has unexpected headers: $head" }
    [IO.File]::WriteAllText((Join-Path $OutDir "$name.json"), $body, $utf8)
    $meta = [ordered]@{ status = $status; method = $method; path = $path; server = $server; contentType = $contentType; cacheControl = $cacheControl }
    [IO.File]::WriteAllText((Join-Path $OutDir "$name.meta.json"), ($meta | ConvertTo-Json -Compress) + "`n", $utf8)
    Write-Host ("[{0,3}] {1,-32} body={2,4}B :: {3} {4}" -f $status, $name, $body.Length, $method, $path)
}

$appDataBefore = if (Test-Path $appDataConfig) { (Get-Item $appDataConfig).LastWriteTimeUtc } else { 'absent' }
try {
    foreach ($d in $cfgDir, $workDir, $rawDir, $verifyDir) { New-Item -ItemType Directory -Path $d -Force | Out-Null }
    Write-Host "temp root: $root"

    # ---- Phase 1: default config, fake providers, full refresh, cached reads ----
    # load_or_create_config writes the default schema-29 config on the first --cached
    # call (--cached does create the config file when none exists), then --cached fails
    # with exit 20 because no snapshot exists yet.
    $r = Invoke-Scenario 'step1-get-cached-no-cache-default' 20 @('get', '--config', $config, '--cached') -NoGolden
    $defaultConfigBytes = [IO.File]::ReadAllBytes($config)
    Write-DiskGolden 'config-default-schema29.json' $defaultConfigBytes
    $step1Stdout = $r.stdout

    # Splice the fake providers and create the two healthy provider caches.
    $fakeConfigText = New-FakeConfigText ($utf8.GetString($defaultConfigBytes)) $fakeProviders
    [IO.File]::WriteAllText($config, $fakeConfigText, $utf8)
    foreach ($p in $fakeProviders | Where-Object { $_.withCache }) { Write-ProviderCache $p }
    $configShaBefore = Get-Sha256 $config

    # Prove the splice is byte-identical to what save_config_to_path emits: a
    # schema-28 copy gets migrated to 29 by the CLI itself (28->29 only adds
    # showInScreenshot when absent), so the rewritten file is Rust's rendering.
    $verifyConfig = Join-Path $verifyDir 'config.quotaBarWin.json'
    [IO.File]::WriteAllText($verifyConfig, $fakeConfigText.Replace('"schemaVersion": 29', '"schemaVersion": 28'), $utf8)
    $null = Invoke-Scenario 'verify-migrate-28-to-29' 20 @('get', '--config', $verifyConfig, '--cached') -NoGolden
    if ((Get-Sha256Hex $utf8.GetBytes($fakeConfigText)) -ne (Get-Sha256Hex ([IO.File]::ReadAllBytes($verifyConfig)))) {
        throw 'Spliced config is not byte-identical to the Rust-written config.'
    }
    Write-Host 'config splice verified byte-identical to save_config_to_path output'

    $r = Invoke-Scenario 'cli-get-cached-no-cache' 20 @('get', '--config', $config, '--cached')
    if ((Get-Sha256Hex $r.stdout) -ne (Get-Sha256Hex $step1Stdout)) { throw 'step1 and cli-get-cached-no-cache outputs differ' }

    $null = Invoke-Scenario 'cli-get-refresh' 0 @('get', '--config', $config)

    # On-disk artefacts written by the refresh.
    $cachePath = Join-Path $cfgDir 'last_snapshot.quotaBarWin.json'
    $eventsPath = Join-Path $cfgDir 'events.quotaBarWin.json'
    Write-DiskGolden 'cache-after-refresh.json' ([IO.File]::ReadAllBytes($cachePath))
    if (Test-Path $eventsPath) {
        Write-DiskGolden 'events-after-refresh.json' ([IO.File]::ReadAllBytes($eventsPath))
    } else {
        # The baseline does not create the event history on a first refresh:
        # detect_provider_events only diffs Providers present in both the previous
        # and the current snapshot, and append_events persists nothing for an empty batch.
        [IO.File]::WriteAllText((Join-Path $OutDir 'events-after-refresh.json'), "{`n  `"exists`": false,`n  `"note`": `"The baseline does not write events.quotaBarWin.json on a first refresh: detect_provider_events only diffs Providers present in both the previous and the current snapshot, and append_events persists nothing for an empty batch.`"`n}`n", $utf8)
    }
    if ((Get-Sha256 $config) -ne $configShaBefore) { throw 'refresh rewrote the config file' }
    Write-DiskGolden 'config-schema29-fake.json' ([IO.File]::ReadAllBytes($config))

    Write-Host 'config dir after refresh:'
    Get-ChildItem $cfgDir -Recurse -Force -File | ForEach-Object { Write-Host ("  {0,8}  {1}" -f $_.Length, $_.FullName.Substring($cfgDir.Length + 1)) }

    $null = Invoke-Scenario 'cli-get-cached-after-refresh' 0 @('get', '--config', $config, '--cached')
    $null = Invoke-Scenario 'cli-get-provider-cached' 0 @('get', '--config', $config, '--provider', 'golden-ok-a', '--cached')
    $null = Invoke-Scenario 'cli-get-provider-missing' 20 @('get', '--config', $config, '--provider', 'does-not-exist', '--cached')
    $null = Invoke-Scenario 'cli-check-ready' 0 @('check', '--config', $config, '--provider', 'golden-ok-a', '--window', 'weekly', '--min-remaining-percent', '50', '--cached')
    $null = Invoke-Scenario 'cli-check-low' 10 @('check', '--config', $config, '--provider', 'golden-ok-b', '--window', 'weekly', '--min-remaining-percent', '50', '--cached')
    $null = Invoke-Scenario 'cli-check-unknown' 20 @('check', '--config', $config, '--provider', 'golden-broken', '--window', 'weekly', '--min-remaining-percent', '50', '--cached')
    $null = Invoke-Scenario 'cli-check-invalid-threshold' 64 @('check', '--config', $config, '--min-remaining-percent', '200', '--cached')
    $null = Invoke-Scenario 'cli-get-usage' 64 @('get', '--bogus-flag')
    $null = Invoke-Scenario 'cli-version' 0 @('--version') -ext 'txt'
    $null = Invoke-Scenario 'cli-help' 0 @('--help') -ext 'txt'

    # ---- Phase 1b: Local Integration API bodies from the healthy post-refresh state ----
    if ($WithApi) {
        Invoke-ApiHarness
        Import-ApiGolden 'api-health' 200 'GET' '/v1/health'
        Import-ApiGolden 'api-snapshot-200' 200 'GET' '/v1/snapshot'
        Import-ApiGolden 'api-refresh-202' 202 'POST' '/v1/refresh'
        Import-ApiGolden 'api-404-route' 404 'GET' '/v1/nope'
        Import-ApiGolden 'api-health-no-snapshot' 200 'GET' '/v1/health'
        Import-ApiGolden 'api-snapshot-404' 404 'GET' '/v1/snapshot'
        Import-ApiGolden 'api-snapshot-503' 503 'GET' '/v1/snapshot'
        Import-ApiGolden 'api-refresh-in-progress' 202 'POST' '/v1/refresh'
        Import-ApiGolden 'api-401' 401 'GET' '/v1/snapshot'
    }

    # ---- Phase 2: single-provider refresh path ----
    $null = Invoke-Scenario 'cli-get-provider-refresh' 0 @('get', '--config', $config, '--provider', 'golden-ok-a', '--refresh')
    $null = Invoke-Scenario 'cli-get-provider-missing-refresh' 20 @('get', '--config', $config, '--provider', 'does-not-exist', '--refresh')

    # ---- Phase 3: validate ----
    $manifestA = (ProviderDir 'golden-ok-a') + '\provider.json'
    $sourceA = (ProviderDir 'golden-ok-a') + '\provider.cjs'
    $null = Invoke-Scenario 'cli-validate-manifest-ok' 0 @('validate', '--manifest', $manifestA, '--source', $sourceA)
    # A manifest whose checksums.source does not match the source file.
    $badDir = Join-Path $cfgDir 'validate-fixtures\bad-checksum'
    New-Item -ItemType Directory -Path $badDir -Force | Out-Null
    [IO.File]::WriteAllText((Join-Path $badDir 'provider.json'), '{"schemaVersion":1,"id":"golden-ok-a","displayName":"Golden A","version":"1.0.0","runtime":"node","entry":"provider.cjs","requiredEnvVars":[],"output":"provider-snapshot-v1","checksums":{"source":"sha256:deadbeef"}}', $utf8)
    [IO.File]::WriteAllBytes((Join-Path $badDir 'provider.cjs'), [IO.File]::ReadAllBytes($sourceA))
    $null = Invoke-Scenario 'cli-validate-manifest-bad' 30 @('validate', '--manifest', (Join-Path $badDir 'provider.json'), '--source', (Join-Path $badDir 'provider.cjs'))
    $null = Invoke-Scenario 'cli-validate-run' 0 @('validate', '--provider', 'golden-ok-a', '--run', '--config', $config)
    $null = Invoke-Scenario 'cli-validate-provider-missing-cache' 20 @('validate', '--provider', 'golden-broken', '--config', $config)

    # ---- Phase 4: parser conflict and window lookup ----
    $null = Invoke-Scenario 'cli-get-refresh-and-cached' 64 @('get', '--refresh', '--cached', '--config', $config)
    $null = Invoke-Scenario 'cli-check-window-missing' 20 @('check', '--provider', 'golden-ok-a', '--window', 'nope', '--min-remaining-percent', '50', '--cached', '--config', $config)

    # ---- Phase 5: a window without percentages (transient fourth provider) ----
    [IO.File]::WriteAllText($config, (New-FakeConfigText ($utf8.GetString($defaultConfigBytes)) ($fakeProviders + @($noPctProvider))), $utf8)
    Write-ProviderCache $noPctProvider
    $null = Invoke-Scenario 'cli-get-nopct-refresh' 0 @('get', '--config', $config, '--provider', 'golden-nopct', '--refresh')
    $null = Invoke-Scenario 'cli-check-missing-percent' 11 @('check', '--provider', 'golden-nopct', '--window', 'weekly', '--min-remaining-percent', '50', '--cached', '--config', $config)
    # Remove golden-nopct again so the stale phase starts from the canonical config.
    [IO.File]::WriteAllText($config, $fakeConfigText, $utf8)
    Remove-ProviderCacheDir 'golden-nopct'

    # ---- Phase 6 (last): stale fallback with windows -> exit 11, then restore ----
    # Point golden-ok-b at a locally failing manifest so the self-heal never
    # touches the network, delete its cache, and refresh: the failed run is merged
    # with the cached row, which keeps its windows but becomes `stale`.
    $brokenB = $fakeProviders[1].Clone()
    $brokenB.manifestUrl = $missingManifest
    $brokenB.sourceUrl = $missingSource
    [IO.File]::WriteAllText($config, (New-FakeConfigText ($utf8.GetString($defaultConfigBytes)) @($fakeProviders[0], $brokenB, $fakeProviders[2])), $utf8)
    Remove-ProviderCacheDir 'golden-ok-b'
    $null = Invoke-Scenario 'cli-get-refresh-stale' 0 @('get', '--config', $config)
    $null = Invoke-Scenario 'cli-check-stale-unknown' 11 @('check', '--provider', 'golden-ok-b', '--window', 'weekly', '--min-remaining-percent', '50', '--cached', '--config', $config)
    # Restore the healthy golden-ok-b cache and the canonical config.
    Write-ProviderCache $fakeProviders[1]
    [IO.File]::WriteAllText($config, $fakeConfigText, $utf8)
    if ((Get-Sha256 $config) -ne $configShaBefore) { throw 'config was not restored after the stale phase' }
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
