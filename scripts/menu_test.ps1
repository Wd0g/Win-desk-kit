param([string]$Mode = "normal")
# Start the inspector (menu interception on) and a separate-process menu popper, then print results.
$root = "C:\Users\Admin\Documents\code\Win-desk-kit\target\debug\examples"
function Start-P($file, $argList) {
  $psi = [Diagnostics.ProcessStartInfo]::new($file, $argList)
  $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
  $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
  $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
  [Diagnostics.Process]::Start($psi)
}
$host_p = Start-P "$root\headless_inspector.exe" "--intercept-menu --secs 9"
$host_out = $host_p.StandardOutput.ReadToEndAsync()
$host_err = $host_p.StandardError.ReadToEndAsync()
Start-Sleep 2
$pop = Start-P "$root\menu_popper.exe" $Mode
$pop_out = $pop.StandardOutput.ReadToEndAsync()
if (-not $pop.WaitForExit(15000)) { $pop.Kill(); "popper KILLED (hung)" }
if (-not $host_p.WaitForExit(20000)) { $host_p.Kill(); "host KILLED" }
"=== popper ==="; $pop_out.Result
"=== host stderr ==="; $host_err.Result
"=== host menu events ==="
($host_out.Result -split "`n") | Where-Object { $_ -match 'Menu' } | ForEach-Object { if ($_.Length -gt 3000) { $_.Substring(0,3000) } else { $_ } }

