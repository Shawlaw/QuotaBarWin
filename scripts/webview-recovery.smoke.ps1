param(
  [string]$Exe = (Join-Path $PSScriptRoot '..\src-tauri\target\release\quotabarwin.exe')
)

# Live check of the WebView2 fault tolerance (src-tauri/src/webview_health.rs
# and main_window_close.rs) against a Dev-identity build.
#
#   npm run tauri:preview
#   pwsh -NoProfile -File scripts/webview-recovery.smoke.ps1
#
# The script starts the exe, kills its WebView2 processes in several ways and
# verifies, after each step, the app's own log, its process tree and the page
# it renders. It never touches another QuotaBarWin instance: it only works on
# a build under this repository's src-tauri/target directory, which
# `npm run tauri:preview` produces with the Dev identity.
#
# The Dev instance's config and log are written beside its exe, so the run
# leaves them in src-tauri/target/release.

$ErrorActionPreference = 'Stop'
$script:results = New-Object System.Collections.Generic.List[object]

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class Win32 {
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hWnd, StringBuilder text, int count);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hWnd, StringBuilder text, int count);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hWnd, IntPtr after, int x, int y, int width, int height, uint flags);

  public static string[] WindowsOf(uint pid) {
    var found = new List<string>();
    EnumWindows((hWnd, lParam) => {
      uint owner;
      GetWindowThreadProcessId(hWnd, out owner);
      if (owner == pid) {
        var title = new StringBuilder(256);
        GetWindowText(hWnd, title, title.Capacity);
        var cls = new StringBuilder(256);
        GetClassName(hWnd, cls, cls.Capacity);
        found.Add(hWnd.ToInt64() + "|" + IsWindowVisible(hWnd) + "|" + cls + "|" + title);
      }
      return true;
    }, IntPtr.Zero);
    return found.ToArray();
  }
}
'@
[Win32]::SetProcessDPIAware() | Out-Null

function Check([string]$Name, [bool]$Ok, [string]$Evidence) {
  $script:results.Add([pscustomobject]@{ Check = $Name; Result = $(if ($Ok) { 'PASS' } else { 'FAIL' }); Evidence = $Evidence })
  if ($Ok) { Write-Host ("  ok    {0}" -f $Name) } else { Write-Host ("  FAIL  {0}  <-- {1}" -f $Name, $Evidence) -ForegroundColor Red }
}

function Now-Ms { [DateTimeOffset]::Now.ToUnixTimeMilliseconds() }

function Get-AppProcesses {
  @(Get-CimInstance Win32_Process -Filter "Name='QuotaBarWin.exe'" | Where-Object { $_.ExecutablePath -eq $script:exe })
}

function Get-WebViewProcesses([int]$ForApp) {
  $all = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'")
  $browsers = @($all | Where-Object { $_.ParentProcessId -eq $ForApp })
  $children = @($all | Where-Object { $browsers.ProcessId -contains $_.ParentProcessId })
  foreach ($p in $browsers) { $p }
  foreach ($p in $children) { $p }
}

function Get-WebViewType($Process) {
  if ($Process.CommandLine -match '--type=([\w-]+)') { return $Matches[1] }
  return 'browser'
}

function Get-MainWindow([int]$ForApp) {
  [Win32]::WindowsOf([uint32]$ForApp) | ForEach-Object {
    $parts = $_ -split '\|', 4
    [pscustomobject]@{ Handle = [IntPtr][long]$parts[0]; Visible = ($parts[1] -eq 'True'); Class = $parts[2]; Title = $parts[3] }
  } | Where-Object { $_.Title -like 'QuotaBarWin DEV*' } | Select-Object -First 1
}

function Get-MainRect([IntPtr]$Handle) {
  $rect = New-Object Win32+RECT
  [Win32]::GetWindowRect($Handle, [ref]$rect) | Out-Null
  [pscustomobject]@{ X = $rect.Left; Y = $rect.Top; Width = $rect.Right - $rect.Left; Height = $rect.Bottom - $rect.Top }
}

function Read-Log([long]$Since) {
  if (-not (Test-Path -LiteralPath $script:log)) { return @() }
  @(Get-Content -LiteralPath $script:log -Tail 2500 | ForEach-Object {
    try { $_ | ConvertFrom-Json -ErrorAction Stop } catch {}
  } | Where-Object { $_.timestamp -ge $Since })
}

function Wait-Log([long]$Since, [string]$Pattern, [int]$TimeoutSeconds = 25) {
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  do {
    $hit = Read-Log $Since | Where-Object { $_.message -match $Pattern } | Select-Object -First 1
    if ($hit) { return $hit }
    Start-Sleep -Milliseconds 150
  } while ((Get-Date) -lt $deadline)
  return $null
}

function Wait-Browser([int]$ForApp, [int]$TimeoutSeconds = 30, [int[]]$Exclude = @()) {
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  do {
    $browser = Get-WebViewProcesses $ForApp |
      Where-Object { (Get-WebViewType $_) -eq 'browser' -and $Exclude -notcontains $_.ProcessId } |
      Select-Object -First 1
    if ($browser) { return $browser }
    Start-Sleep -Milliseconds 150
  } while ((Get-Date) -lt $deadline)
  return $null
}

function Get-MainPage([IntPtr]$Handle) {
  $root = [System.Windows.Automation.AutomationElement]::FromHandle($Handle)
  $documentCondition = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Document)
  $buttonCondition = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
  $documents = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $documentCondition)
  $buttons = 0
  foreach ($document in $documents) {
    $buttons += $document.FindAll([System.Windows.Automation.TreeScope]::Descendants, $buttonCondition).Count
  }
  [pscustomobject]@{ Documents = $documents.Count; Buttons = $buttons }
}

function Wait-MainRendered([IntPtr]$Handle, [int]$TimeoutSeconds = 20) {
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  $page = $null
  do {
    try { $page = Get-MainPage $Handle } catch { $page = $null }
    if ($page -and $page.Documents -ge 1 -and $page.Buttons -gt 0) { return $page }
    Start-Sleep -Milliseconds 250
  } while ((Get-Date) -lt $deadline)
  return $page
}

function Show-MainWindow {
  $main = Get-MainWindow $script:appProcessId
  if ($main -and $main.Visible) { return $main.Handle }
  # The app's own show path: a second launch is handed to the running instance
  # and shows the main window, exactly like the tray menu's "Show Main Window".
  # (A raw ShowWindow from here is unreliable: Windows overrides the first
  # call on a window with the launching process's startup information.)
  Start-Process -FilePath $script:exe -WorkingDirectory $script:exeDir | Out-Null
  $deadline = (Get-Date).AddSeconds(15)
  do {
    Start-Sleep -Milliseconds 200
    $main = Get-MainWindow $script:appProcessId
  } while ($main -and -not $main.Visible -and (Get-Date) -lt $deadline)
  $main.Handle
}

function Wait-MainHidden([int]$TimeoutSeconds = 4) {
  # A hide requested from a background thread reaches the window a moment later.
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  do {
    $main = Get-MainWindow $script:appProcessId
    if ($main -and -not $main.Visible) { return $main }
    Start-Sleep -Milliseconds 100
  } while ((Get-Date) -lt $deadline)
  $main
}

function Invoke-CloseButton([IntPtr]$Handle) {
  # WM_CLOSE: what the title bar's close button sends.
  [Win32]::PostMessage($Handle, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
}

function Stop-Browser {
  $browser = Get-WebViewProcesses $script:appProcessId | Where-Object { (Get-WebViewType $_) -eq 'browser' } | Select-Object -First 1
  if (-not $browser) { throw 'No WebView2 browser process to stop.' }
  Stop-Process -Id $browser.ProcessId -Force
  $browser.ProcessId
}

function Stop-Renderers {
  $renderers = @(Get-WebViewProcesses $script:appProcessId | Where-Object { (Get-WebViewType $_) -eq 'renderer' })
  if ($renderers.Count -eq 0) { throw 'No WebView2 renderer process to stop.' }
  $renderers | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  $renderers.Count
}

function Test-BrowserCrashRecovery([string]$Step, [bool]$ExpectVisibleMain) {
  Write-Host "`n[$Step] kill the WebView2 browser process (expect an in-place rebuild)"
  $since = Now-Ms
  $oldBrowserId = Stop-Browser

  $failure = Wait-Log $since 'webview process failure label=\S+ kind=browserProcessExited .*action=rebuildWebviews' 15
  Check "$Step failure is recorded with kind, reason and exit code" ($null -ne $failure) $(if ($failure) { "$($failure.level) $($failure.message)" } else { 'no failure line within 15s' })

  $rebuilt = Wait-Log $since 'webview rebuild succeeded' 30
  Check "$Step webviews rebuilt without restarting the app" ($null -ne $rebuilt) $(if ($rebuilt) { $rebuilt.message } else { 'no rebuild success line within 30s' })

  $appAlive = Get-AppProcesses | Where-Object { $_.ProcessId -eq $script:appProcessId }
  Check "$Step same app process still running" ($null -ne $appAlive) "appProcessId=$script:appProcessId"

  $newBrowser = Wait-Browser $script:appProcessId 15 -Exclude @($oldBrowserId)
  Check "$Step a new WebView2 browser process serves the same app process" ($null -ne $newBrowser) $(if ($newBrowser) { "old=$oldBrowserId new=$($newBrowser.ProcessId)" } else { 'none within 15s' })

  $monitors = @(Read-Log $since | Where-Object { $_.message -match '^process monitor attached' })
  Check "$Step both recreated webviews are monitored again" ($monitors.Count -ge 2) (($monitors | ForEach-Object { $_.message }) -join ' | ')

  $popup = Read-Log $since | Where-Object { $_.message -match '^create popup succeeded' } | Select-Object -First 1
  Check "$Step tray popup recreated" ($null -ne $popup) $(if ($popup) { $popup.message } else { 'no create popup succeeded line' })

  $main = Get-MainWindow $script:appProcessId
  Check "$Step main window visible state preserved (visible=$ExpectVisibleMain)" ($null -ne $main -and $main.Visible -eq $ExpectVisibleMain) $(if ($main) { "visible=$($main.Visible) title=$($main.Title)" } else { 'main window not found' })

  $handle = Show-MainWindow
  $page = Wait-MainRendered $handle
  Check "$Step main window renders the app again" ($null -ne $page -and $page.Buttons -gt 0) $(if ($page) { "documents=$($page.Documents) buttons=$($page.Buttons)" } else { 'no accessible document' })

  $renderers = @(Get-WebViewProcesses $script:appProcessId | Where-Object { (Get-WebViewType $_) -eq 'renderer' })
  Check "$Step both webviews have a renderer again" ($renderers.Count -ge 2) "renderers=$($renderers.Count)"
}

function Start-DevInstance([string]$Step) {
  $launch = Now-Ms
  $app = Start-Process -FilePath $script:exe -WorkingDirectory $script:exeDir -PassThru
  $script:appProcessId = $app.Id
  Write-Host "`n[$Step] baseline (app process $script:appProcessId)"

  $started = Wait-Log $launch 'app started version=' 30
  Check "$Step app started" ($null -ne $started) $(if ($started) { $started.message } else { 'no startup line within 30s' })
  $browser = Wait-Browser $script:appProcessId 30
  Check "$Step WebView2 browser process runs under the app" ($null -ne $browser) $(if ($browser) { "pid=$($browser.ProcessId)" } else { 'none within 30s' })
  $deadline = (Get-Date).AddSeconds(20)
  do {
    $monitors = @(Read-Log $launch | Where-Object { $_.message -match '^process monitor attached' })
    if ($monitors.Count -ge 2) { break }
    Start-Sleep -Milliseconds 150
  } while ((Get-Date) -lt $deadline)
  Check "$Step both webviews are monitored at startup" ($monitors.Count -ge 2) (($monitors | ForEach-Object { $_.message }) -join ' | ')
  $deadline = (Get-Date).AddSeconds(15)
  do { $main = Get-MainWindow $script:appProcessId; if ($main) { break }; Start-Sleep -Milliseconds 200 } while ((Get-Date) -lt $deadline)
  $page = Wait-MainRendered $main.Handle
  Check "$Step main window renders" ($null -ne $page -and $page.Buttons -gt 0) $(if ($page) { "documents=$($page.Documents) buttons=$($page.Buttons) title=$($main.Title)" } else { 'no accessible document' })
}

function Stop-DevInstance {
  Get-AppProcesses | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  # The WebView2 processes follow their host; give them a moment before the
  # next launch reopens the same user data folder.
  $deadline = (Get-Date).AddSeconds(10)
  while (@(Get-WebViewProcesses $script:appProcessId).Count -gt 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
}

$script:exe = (Resolve-Path -LiteralPath $Exe).Path
$script:exeDir = Split-Path $script:exe
$script:log = Join-Path $script:exeDir 'quotabarwin.log'
$script:appProcessId = 0

$targetDir = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\src-tauri\target')) + [IO.Path]::DirectorySeparatorChar
if (-not $script:exe.StartsWith($targetDir, [StringComparison]::OrdinalIgnoreCase)) {
  throw "Refusing to run against '$script:exe': only a Dev-identity build under '$targetDir' is supported. Build one with: npm run tauri:preview"
}
if (Get-AppProcesses) { throw 'The Dev instance is already running. Quit it first.' }

Write-Host "Starting $script:exe"
try {
  # The budget allows 3 automatic recoveries per 10 minutes, so each group
  # runs in its own process to keep the accounting exact.
  #
  # ---------------------------------------------------------------- group A
  # browser crash, normal close, renderer crash, then the budget running out
  # over renderer crashes
  Start-DevInstance 'S0'
  try {
    Test-BrowserCrashRecovery 'S1' $true

    Write-Host "`n[S2] close button with a healthy renderer"
    $handle = Show-MainWindow
    $since = Now-Ms
    Invoke-CloseButton $handle
    $ack = Wait-Log $since 'main window close acknowledged by renderer requestId=' 8
    Check 'S2 renderer acknowledges the close request' ($null -ne $ack) $(if ($ack) { $ack.message } else { 'no acknowledgement within 8s' })
    $hide = Wait-Log $since 'main window hide requested by renderer ok=true' 8
    Check 'S2 renderer still owns the normal close flow' ($null -ne $hide) $(if ($hide) { $hide.message } else { 'no renderer hide within 8s' })
    $main = Wait-MainHidden
    Check 'S2 main window hidden' ($null -ne $main -and -not $main.Visible) "visible=$($main.Visible)"
    $fallback = @(Read-Log $since | Where-Object { $_.message -match 'hidden by backend|hiding it directly' })
    Check 'S2 backend did not need its fallback' ($fallback.Count -eq 0) (($fallback | ForEach-Object { $_.message }) -join ' | ')

    Write-Host "`n[S4] kill the renderer processes while the main window is hidden (expect a reload, no rebuild)"
    $browserBefore = (Wait-Browser $script:appProcessId 5).ProcessId
    $since = Now-Ms
    $killed = Stop-Renderers
    $reload = Wait-Log $since 'webview process failure label=main kind=renderProcessExited .*action=reloadWindow' 15
    Check 'S4 renderer exit is recorded and the window is reloaded' ($null -ne $reload) $(if ($reload) { $reload.message } else { 'no reload line within 15s' })
    Start-Sleep -Milliseconds 800
    $reports = @(Read-Log $since | Where-Object { $_.message -match '^webview process failure label=\S+ kind=renderProcessExited' })
    $reloadDecisions = @($reports | Where-Object { $_.message -match 'action=reloadWindow' })
    $reloadRequests = @(Read-Log $since | Where-Object { $_.message -match '^webview reload requested' })
    $rebuilds = @(Read-Log $since | Where-Object { $_.message -match 'rebuildWebviews|webview rebuild' })
    Check 'S4 every affected window is reloaded, not rebuilt' ($reports.Count -ge 1 -and $reloadDecisions.Count -eq $reports.Count -and $reloadRequests.Count -eq $reports.Count -and $rebuilds.Count -eq 0) "renderersKilled=$killed reports=$($reports.Count) reloads=$($reloadDecisions.Count) rebuilds=$($rebuilds.Count)"
    $browserAfter = (Wait-Browser $script:appProcessId 5).ProcessId
    Check 'S4 browser process survives a renderer crash' ($browserBefore -eq $browserAfter) "before=$browserBefore after=$browserAfter"
    $main = Get-MainWindow $script:appProcessId
    Check 'S4 main window stays hidden through the reload' ($null -ne $main -and -not $main.Visible) "visible=$($main.Visible)"
    $handle = Show-MainWindow
    $page = Wait-MainRendered $handle
    Check 'S4 main window renders after the reload' ($null -ne $page -and $page.Buttons -gt 0) $(if ($page) { "documents=$($page.Documents) buttons=$($page.Buttons)" } else { 'no accessible document' })

    Write-Host "`n[S5] renderer dies until the budget is spent (expect no retry, close falls back to the timeout)"
    $since = Now-Ms
    $skipped = $null
    $rounds = 0
    while (-not $skipped -and $rounds -lt 4) {
      $rounds++
      $handle = Show-MainWindow
      Stop-Renderers | Out-Null
      $deadline = (Get-Date).AddSeconds(20)
      do {
        $skipped = Read-Log $since | Where-Object { $_.message -match 'kind=renderProcessExited .*reason=recoveryBudgetExhausted' } | Select-Object -First 1
        if ($skipped) { break }
        $lastReload = Read-Log $since | Where-Object { $_.message -match '^webview reload requested' } | Select-Object -Last 1
        if ($lastReload) {
          # The page came back: wait for its renderer before the next round.
          Start-Sleep -Milliseconds 1200
          if (@(Get-WebViewProcesses $script:appProcessId | Where-Object { (Get-WebViewType $_) -eq 'renderer' }).Count -gt 0) { break }
        }
        Start-Sleep -Milliseconds 250
      } while ((Get-Date) -lt $deadline)
    }
    Check 'S5 recovery stops once the budget is spent' ($null -ne $skipped) $(if ($skipped) { "rounds=$rounds $($skipped.message)" } else { "still reloading after $rounds rounds" })
    Start-Sleep -Milliseconds 1500
    $lateRetry = @(Read-Log $since | Where-Object { ($_.timestamp -gt $skipped.timestamp) -and ($_.message -match '^webview reload requested|^webview rebuild') })
    Check 'S5 no automatic retry afterwards' ($lateRetry.Count -eq 0) (($lateRetry | ForEach-Object { $_.message }) -join ' | ')

    $handle = Show-MainWindow
    $sinceClose = Now-Ms
    Invoke-CloseButton $handle
    $requestedAt = Get-Date
    $timeout = Wait-Log $sinceClose 'main window close was not acknowledged within \d+ms .*hiding it directly' 8
    $elapsedMs = if ($timeout) { [int]((Get-Date) - $requestedAt).TotalMilliseconds } else { -1 }
    Check 'S5 close button hides the window when the page cannot answer' ($null -ne $timeout) $(if ($timeout) { $timeout.message } else { 'no fallback hide within 8s' })
    Check 'S5 fallback waited for the acknowledgement timeout' ($elapsedMs -ge 1500 -and $elapsedMs -le 6000) "elapsedMs=$elapsedMs"
    $acks = @(Read-Log $sinceClose | Where-Object { $_.message -match 'acknowledged by renderer' })
    Check 'S5 the page never acknowledged' ($acks.Count -eq 0) "acknowledgements=$($acks.Count)"
    $settled = Wait-Log $sinceClose 'main window hidden by backend visibleAfter=false' 5
    Check 'S5 main window hidden' ($null -ne $settled) $(if ($settled) { $settled.message } else { 'the backend hide did not settle within 5s' })
  }
  finally { Stop-DevInstance }

  # ---------------------------------------------------------------- group B
  # three browser crashes, then the budget running out over a browser crash
  Start-DevInstance 'S0b'
  try {
    Write-Host "`n[S3] resize and move the main window, then crash the browser process"
    $handle = Show-MainWindow
    # SWP_NOZORDER | SWP_NOACTIVATE
    [Win32]::SetWindowPos($handle, [IntPtr]::Zero, 160, 120, 960, 720, 0x0014) | Out-Null
    Start-Sleep -Milliseconds 700
    $before = Get-MainRect $handle
    Test-BrowserCrashRecovery 'S3' $true
    $after = Get-MainRect (Get-MainWindow $script:appProcessId).Handle
    $kept = ([Math]::Abs($after.Width - $before.Width) -le 2) -and ([Math]::Abs($after.Height - $before.Height) -le 2) -and ([Math]::Abs($after.X - $before.X) -le 2) -and ([Math]::Abs($after.Y - $before.Y) -le 2)
    Check 'S3 window size and position survive the rebuild' $kept "before=$($before.X),$($before.Y) $($before.Width)x$($before.Height) after=$($after.X),$($after.Y) $($after.Width)x$($after.Height)"

    Write-Host "`n[S3b] hide the main window with its close button, then crash the browser process again"
    $handle = Show-MainWindow
    Invoke-CloseButton $handle
    $hide = Wait-Log (Now-Ms) 'main window hide requested by renderer ok=true' 8
    Check 'S3b main window hidden by the renderer before the crash' ($null -ne $hide) $(if ($hide) { $hide.message } else { 'no renderer hide within 8s' })
    Test-BrowserCrashRecovery 'S3b' $false
    Test-BrowserCrashRecovery 'S6a' $true

    Write-Host "`n[S6] browser process dies a fourth time (expect no rebuild, close hides at once)"
    $handle = Show-MainWindow
    $since = Now-Ms
    $oldBrowserId = Stop-Browser
    $gaveUp = Wait-Log $since 'kind=browserProcessExited .*reason=recoveryBudgetExhausted' 15
    Check 'S6 gives up instead of looping' ($null -ne $gaveUp) $(if ($gaveUp) { $gaveUp.message } else { 'no budget line within 15s' })
    Start-Sleep -Milliseconds 3000
    $browser = Wait-Browser $script:appProcessId 1 -Exclude @($oldBrowserId)
    Check 'S6 webviews stay gone (no rebuild)' ($null -eq $browser) $(if ($browser) { "unexpected browser pid=$($browser.ProcessId)" } else { 'no WebView2 browser process' })
    $restarts = @(Read-Log $since | Where-Object { $_.message -match 'restarting the app' })
    Check 'S6 app was not restarted' ($restarts.Count -eq 0) (($restarts | ForEach-Object { $_.message }) -join ' | ')

    Invoke-CloseButton $handle
    $requestedAt = Get-Date
    $direct = Wait-Log $since 'main window close requested while its webview is gone; hiding it directly' 6
    $elapsedMs = if ($direct) { [int]((Get-Date) - $requestedAt).TotalMilliseconds } else { -1 }
    Check 'S6 close button works while both windows are blank' ($null -ne $direct) $(if ($direct) { $direct.message } else { 'no fallback hide within 6s' })
    Check 'S6 fallback did not wait for the timeout' ($elapsedMs -ge 0 -and $elapsedMs -lt 1500) "elapsedMs=$elapsedMs"
    $settled = Wait-Log $since 'main window hidden by backend visibleAfter=false' 5
    $main = Wait-MainHidden
    Check 'S6 main window hidden' ($null -ne $settled -and $null -ne $main -and -not $main.Visible) $(if ($settled) { $settled.message } else { 'the backend hide did not settle within 5s' })
    $appAlive = Get-AppProcesses | Where-Object { $_.ProcessId -eq $script:appProcessId }
    Check 'S6 app keeps running in the tray' ($null -ne $appAlive) "appProcessId=$script:appProcessId"
  }
  finally { Stop-DevInstance }
}
finally {
  Write-Host "`nStopping the Dev instance"
  Get-AppProcesses | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}

Write-Host "`n==== summary ===="
$script:results | Format-Table -AutoSize -Wrap | Out-String -Width 220 | Write-Host
$failed = @($script:results | Where-Object Result -eq 'FAIL').Count
Write-Host ("{0} checks, {1} failed" -f $script:results.Count, $failed)
if ($failed -gt 0) { exit 1 }
