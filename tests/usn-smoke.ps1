$ErrorActionPreference = "Stop"
$g = (Resolve-Path "target\release\gpp.exe").Path
$d = Join-Path $env:RUNNER_TEMP "usn-tree"
New-Item -ItemType Directory -Force "$d\sub" | Out-Null
1..2000 | ForEach-Object { Set-Content "$d\f$_.txt" "file_$_ marker" }
Set-Content "$d\sub\inner.txt" "inner_word"
$env:GPP_NO_DAEMON = "1"
$env:GPP_DEBUG = "1"
$env:GPP_INDEX_DIR = Join-Path $env:RUNNER_TEMP "gpp-idx"
$fail = 0
function Run($a) { $o = & $g @a 2>&1 | Out-String; Write-Host "> gpp $($a -join ' ')"; Write-Host $o; return $o }
function Check($name, $ok) { if ($ok) { Write-Host "ok    $name" } else { Write-Host "FAIL  $name"; $script:fail = 1 } }

$o = Run @("index", $d)
$o = Run @("index", $d)
Check "second refresh uses the journal" ($o -match "\+0 ~0 -0" -and $o -match "via usn journal")

Set-Content "$d\new.txt" "usn_new_word"
Add-Content "$d\f1.txt" "usn_edit_word"
Remove-Item "$d\f2.txt"
Rename-Item "$d\sub" "sub2"
$o = Run @("index", $d)
Check "edits picked up from the journal" ($o -match "via usn journal")
Check "counts" ($o -match "\+2 ~1 -2")

$o = Run @("--color", "never", "usn_new_word", $d)
Check "new file found" ($o -match "new.txt")
$o = Run @("--color", "never", "usn_edit_word", $d)
Check "edited file found" ($o -match "f1.txt")
$o = Run @("--color", "never", "-l", "inner_word", $d)
Check "renamed folder found" ($o -match "sub2")
$o = Run @("--color", "never", "-c", "marker", $d)
Check "deleted file gone" (-not ($o -match "f2.txt:"))

Remove-Item (Join-Path $env:GPP_INDEX_DIR "*\usn")
$o = Run @("index", $d)
Check "no saved position falls back to full scan" ($o -match "via full scan")
$o = Run @("index", $d)
Check "journal used again after that" ($o -match "via usn journal")

$o = Run @("find", "--in", $d, "-c", "f1")
Check "gpp find works on windows" ($o -match '(?m)^1111')
exit $fail
