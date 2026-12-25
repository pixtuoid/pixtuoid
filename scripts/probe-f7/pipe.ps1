# Temporary: an elevated office, and the same user's normal shell asking for its pipe:
# Administrators for deny checks only, at Medium integrity.
$bin = "$PWD\target\debug"
$dir = "$env:RUNNER_TEMP\pipe"
New-Item -ItemType Directory -Force "$dir\home", "$dir\bin" | Out-Null
Copy-Item "$bin\pixtuoid.exe", "$bin\pixtuoid-hook.exe", "$env:SystemRoot\System32\cmd.exe" "$dir\bin"
icacls $dir /grant '*S-1-1-0:(OI)(CI)F' /T | Out-Null
# A process starts at the lesser of its parent's integrity and its file's.
Get-ChildItem "$dir\bin" | ForEach-Object { icacls $_.FullName /setintegritylevel M }
$vars = @{ HOME = "$dir\home"; USERPROFILE = "$dir\home"; XDG_CONFIG_HOME = "$dir\home"
           XDG_STATE_HOME = "$dir\home"; PIXTUOID_HOOK = "$dir\bin\pixtuoid-hook.exe" }
$vars.GetEnumerator() | ForEach-Object { Set-Item "env:$($_.Key)" $_.Value }
$office = Start-Process "$bin\pixtuoid.exe" 'run --headless' -PassThru -NoNewWindow `
  -RedirectStandardOutput "$dir\office.txt" -RedirectStandardError "$dir\office.err"
Start-Sleep 5
$lines = @('@echo off', "set USERNAME=$env:USERNAME") +
  ($vars.GetEnumerator() | ForEach-Object { "set $($_.Key)=$($_.Value)" }) +
  @("whoami /groups | findstr /c:`"S-1-5-32-544`" /c:`"Mandatory`" > `"$dir\asked.txt`" 2>&1",
    "`"$dir\bin\pixtuoid.exe`" doctor >> `"$dir\asked.txt`" 2>&1",
    "echo exit=%errorlevel% > `"$dir\done.txt`"")
Set-Content "$dir\ask.cmd" $lines -Encoding ascii
runas /trustlevel:0x20000 "$dir\bin\cmd.exe /c `"$dir\ask.cmd`""
"runas exit $LASTEXITCODE"
for ($i = 0; $i -lt 60 -and -not (Test-Path "$dir\done.txt"); $i++) { Start-Sleep 1 }
"== the office's own token"
whoami /groups | Select-String 'S-1-5-32-544|Mandatory' | ForEach-Object Line
"== the normal shell's doctor"
Get-Content "$dir\asked.txt" -ErrorAction Continue |
  Select-String -Pattern '544|Mandatory Label|\] hooks|shim|instance|connect,|denied' | ForEach-Object Line
Get-Content "$dir\done.txt" -ErrorAction Continue
Stop-Process -Id $office.Id
exit 0
