# Live test on Windows: the same as live.sh on Linux, with WebView2, the native Windows dialog
# and discovery in %LOCALAPPDATA%\ui-sdk.
# Put in one folder, with this script and answer-dialog.ps1: ui-sdk-tauri-vue-example.exe and
# ui-sdk-mcp.exe (release builds for Windows), the test binary of
# `cargo test -p tauri-plugin-ui-sdk-core --no-run` renamed tauri-plugin-ui-sdk-core-tests.exe,
# ../mcp-contract.mjs, the example's node_modules/@ui-sdk/core as node_modules/@ui-sdk/core, and a
# package.json with {"type":"module"}. Then, from that folder:
#   powershell -NoProfile -ExecutionPolicy Bypass -File live.ps1
# Opens the example app twice (about 2 min) and answers the dialogs by itself: don't touch them.
$ErrorActionPreference = 'Stop'
# The children write their logs in UTF-8: they are read as UTF-8 (Windows PowerShell would read
# them as ANSI). The console is left as is: with `| Tee-Object` the outer PowerShell decodes what
# comes out of here with its code page, and setting UTF-8 here would garble non-ASCII text.
$PSDefaultParameterValues['Get-Content:Encoding'] = 'UTF8'
Set-Location $PSScriptRoot
$app = "$PSScriptRoot\ui-sdk-tauri-vue-example.exe"
$mcp = "$PSScriptRoot\ui-sdk-mcp.exe"
$answer = "$PSScriptRoot\answer-dialog.ps1"
$ps = (Get-Process -Id $PID).Path
$logs = New-Item -ItemType Directory -Force "$PSScriptRoot\logs"
$fail = 0

function Start-Logged($file, $arguments, $name) {
  $opts = @{ FilePath = $file; PassThru = $true; NoNewWindow = $true
    RedirectStandardOutput = "$logs\$name.txt"; RedirectStandardError = "$logs\$name.err" }
  if ($arguments) { $opts.ArgumentList = $arguments }
  $p = Start-Process @opts
  $null = $p.Handle # without this, ExitCode comes back empty
  $p
}
function Wait-Ok($p, $seconds) {
  if (-not $p.WaitForExit($seconds * 1000)) { $p.Kill(); return $false }
  $p.ExitCode -eq 0
}

Write-Output "== versions: Windows $([Environment]::OSVersion.Version), WebView2 $((Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' -ErrorAction SilentlyContinue).pv), node $(node -v)"

Write-Output '== tauri-plugin-ui-sdk-core discovery tests on this Windows (DACL, reader and cleanup)'
$unit = Start-Logged "$PSScriptRoot\tauri-plugin-ui-sdk-core-tests.exe" @('discovery::') 'discovery'
if (-not (Wait-Ok $unit 120)) { $fail = 1 }
Get-Content "$logs\discovery.txt"
Get-Content "$logs\discovery.err" | Select-Object -Last 20

Write-Output '== b) nobody answers in 5 s: the dialog closes on its own; on the next one, the user says No'
$chain = "& '$answer' gone; if (`$LASTEXITCODE) { exit 1 }; & '$answer' no 1; exit `$LASTEXITCODE"
$person = Start-Logged $ps @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', "`"$chain`"") 'selftest-user'
$env:UI_SDK_SELFTEST = '1'
$selftest = Start-Logged $app @() 'selftest-app'
Remove-Item Env:UI_SDK_SELFTEST
if (-not (Wait-Ok $selftest 120)) { $fail = 1 }
if (-not (Wait-Ok $person 30)) { $fail = 1 }
Get-Content "$logs\selftest-app.txt"
Write-Output "user: $((Get-Content "$logs\selftest-user.txt") -join ' ')"

Write-Output '== 1-7, v, a, c, d, h) real MCP'
# A .json from a process that no longer exists: the app must delete it on startup. Its handle
# is kept open so that Windows does not reuse the pid while the test runs.
$exit = New-Object Diagnostics.ProcessStartInfo 'cmd', '/c exit'
$exit.UseShellExecute = $false
$gone = [Diagnostics.Process]::Start($exit)
$gone.WaitForExit()
$stale = "$env:LOCALAPPDATA\ui-sdk\$($gone.Id).json"
$null = New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\ui-sdk"
Set-Content $stale '{}'
$env:UI_SDK_AGENT = '1'
$env:UI_SDK_LOG_STDERR = '1'
$main = Start-Logged $app @() 'agent-app'
Remove-Item Env:UI_SDK_AGENT, Env:UI_SDK_LOG_STDERR
# The third one is the app's stderr, where the rejected hello from "intruder" shows up (step v).
$contract = Start-Logged 'node' @('mcp-contract.mjs', "`"$mcp`"", "`"$answer`"", "`"$logs\agent-app.err`"") 'contract'
if (-not (Wait-Ok $contract 240)) { $fail = 1 }
Get-Content "$logs\contract.txt"
Get-Content "$logs\contract.err" | Select-Object -Last 20

Write-Output '== discovery: with the app open, folder and .json only for the user and SYSTEM, no inheritance'
$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$expected = (@($me, 'S-1-5-18') | Sort-Object) -join ', '
$found = @(Get-Item "$env:LOCALAPPDATA\ui-sdk") + @(Get-ChildItem "$env:LOCALAPPDATA\ui-sdk" -Filter *.json)
foreach ($f in $found) {
  icacls $f.FullName
  $acl = Get-Acl $f.FullName
  $sid = [Security.Principal.SecurityIdentifier]
  $owner = $acl.GetOwner($sid).Value
  $who = (@($acl.GetAccessRules($true, $true, $sid) | ForEach-Object { $_.IdentityReference.Value }) | Sort-Object -Unique) -join ', '
  $ok = $acl.AreAccessRulesProtected -and $owner -eq $me -and $who -eq $expected
  Write-Output "$(if ($ok) { 'OK' } else { 'BAD' }) $($f.Name): owner $owner, access $who, protected $($acl.AreAccessRulesProtected)"
  if (-not $ok) { $fail = 1 }
}
if ($found.Count -lt 2) { Write-Output 'BAD: no .json with the app open'; $fail = 1 }
if (Test-Path $stale) { Write-Output "BAD: the .json of dead process $($gone.Id) is still there"; $fail = 1 } else {
  Write-Output "OK: the .json of dead process $($gone.Id) was deleted on startup"
}

if (-not $main.HasExited) { $main.Kill() }
Start-Sleep -Seconds 1
$alive = Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$PSScriptRoot\*" }
Write-Output "alive: $(($alive | ForEach-Object { $_.Name }) -join ', ')"
if ($alive) { $alive | Stop-Process -Force; $fail = 1 }
Write-Output "result: $(if ($fail) { 'FAIL' } else { 'PASS' })"
exit $fail
