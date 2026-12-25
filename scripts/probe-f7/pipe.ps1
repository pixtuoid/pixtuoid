# Temporary: an elevated office, and the same user's restricted token asking for its pipe.
$bin = "$PWD\target\debug"
foreach ($fixed in $false, $true) {
  $dir = "$env:RUNNER_TEMP\pipe-$fixed"
  New-Item -ItemType Directory -Force "$dir\home", "$dir\bin" | Out-Null
  Copy-Item "$bin\pixtuoid.exe", "$bin\pixtuoid-hook.exe" "$dir\bin"
  icacls $dir /grant '*S-1-1-0:(OI)(CI)F' /T | Out-Null
  $vars = @{ HOME = "$dir\home"; USERPROFILE = "$dir\home"; XDG_CONFIG_HOME = "$dir\home"
             XDG_STATE_HOME = "$dir\home"; PIXTUOID_HOOK = "$dir\bin\pixtuoid-hook.exe" }
  $env:PROBE_FIXED = if ($fixed) { '1' } else { $null }
  $vars.GetEnumerator() | ForEach-Object { Set-Item "env:$($_.Key)" $_.Value }
  $office = Start-Process "$dir\bin\pixtuoid.exe" 'run --headless' -PassThru -NoNewWindow `
    -RedirectStandardOutput "$dir\office.txt" -RedirectStandardError "$dir\office.err"
  Start-Sleep 5
  $lines = @('@echo off', "set USERNAME=$env:USERNAME") +
    ($vars.GetEnumerator() | ForEach-Object { "set $($_.Key)=$($_.Value)" }) +
    @("whoami /groups | findstr /c:`"S-1-5-32-544`" /c:`"Mandatory`" > `"$dir\asked.txt`" 2>&1",
      "`"$dir\bin\pixtuoid.exe`" doctor >> `"$dir\asked.txt`" 2>&1",
      "echo exit=%errorlevel% > `"$dir\done.txt`"")
  Set-Content "$dir\ask.cmd" $lines -Encoding ascii
  runas /trustlevel:0x20000 "cmd /c `"$dir\ask.cmd`""
  "runas exit $LASTEXITCODE"
  for ($i = 0; $i -lt 60 -and -not (Test-Path "$dir\done.txt"); $i++) { Start-Sleep 1 }
  "== fixed=$fixed, elevated doctor"
  & "$dir\bin\pixtuoid.exe" doctor | Select-String -Pattern '\] hooks|shim|instance|connect,' | ForEach-Object Line
  "== fixed=$fixed, restricted doctor"
  Get-Content "$dir\asked.txt" -ErrorAction Continue |
    Select-String -Pattern '544|Mandatory Label|\] hooks|shim|instance|connect,' | ForEach-Object Line
  Stop-Process -Id $office.Id
  Start-Sleep 1
}
exit 0
