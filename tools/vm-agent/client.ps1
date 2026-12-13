# vm-agent 的宿主侧客户端（PowerShell）。
#
# 用法（注意：本机默认的执行策略禁止 dot-source 脚本文件，用 Invoke-Expression 加载）：
#   Invoke-Expression ([IO.File]::ReadAllText("tools\vm-agent\client.ps1"))
#   Agent-Init -Ip 192.168.123.130 -Token <令牌>
#   $r = Agent-Run 'ipconfig /all'                    # .Exit .TimedOut .Ms .Out .Err
#   Agent-Put  "C:\本机\a.exe" "C:\wdk\a.exe"
#   Agent-Get  "C:\wdk\out.txt" "$env:TEMP\out.txt"
#   Agent-Shot "$env:TEMP\shot.png"                   # 整个虚拟屏幕（所有显示器），转成 PNG
#
# 令牌是共享密钥，不要提交到仓库里。

$script:AgentBase = $null
$script:AgentToken = $null

function Agent-Init([string]$Ip, [string]$Token, [int]$Port = 7777) {
  $script:AgentBase = "http://${Ip}:$Port"
  $script:AgentToken = $Token
}

function Agent-Call([string]$Method, [string]$Path, $Body = $null, [int]$TimeoutSec = 120) {
  $args2 = @{ Uri = ($script:AgentBase + $Path); Method = $Method; Headers = @{ "X-Token" = $script:AgentToken }; UseBasicParsing = $true; TimeoutSec = $TimeoutSec }
  if ($null -ne $Body) { $args2.Body = $Body; $args2.ContentType = "application/octet-stream" }
  try { Invoke-WebRequest @args2 } catch { throw "代理调用失败 $Method ${Path}: $($_.Exception.Message)" }
}

function Agent-Ping { (Agent-Call GET "/ping" $null 5).Content }

# 在来宾的提权交互会话里执行命令行（经 cmd /s /c）。超时由代理强制（杀整棵进程树）。
function Agent-Run([string]$Cmd, [int]$Timeout = 60, [string]$Cwd = "", [bool]$Visible = $false, [bool]$Utf8 = $true) {
  # 默认把控制台代码页切到 UTF-8，cmd 内置命令和系统工具的中文输出才不会是乱码
  if ($Utf8) { $Cmd = "chcp 65001 >nul & " + $Cmd }
  $q = "/run?timeout=$Timeout&visible=" + $(if ($Visible) { 1 } else { 0 })
  if ($Cwd) { $q += "&cwd=" + [Uri]::EscapeDataString($Cwd) }
  $r = Agent-Call POST $q ([Text.Encoding]::UTF8.GetBytes($Cmd)) ($Timeout + 30)
  $bytes = $r.Content
  $n = [int]$r.Headers["X-Stdout-Len"]
  $enc = [Text.Encoding]::UTF8
  [pscustomobject]@{
    Exit = [int]$r.Headers["X-Exit-Code"]; TimedOut = ($r.Headers["X-Timed-Out"] -eq "true"); Ms = [int]$r.Headers["X-Elapsed-Ms"]
    Out = $enc.GetString($bytes, 0, $n); Err = $enc.GetString($bytes, $n, $bytes.Length - $n)
  }
}

function Agent-Put([string]$LocalPath, [string]$RemotePath) {
  $bytes = [IO.File]::ReadAllBytes($LocalPath)
  (Agent-Call PUT ("/file?path=" + [Uri]::EscapeDataString($RemotePath)) $bytes 600).Content
}

function Agent-Get([string]$RemotePath, [string]$LocalPath) {
  $r = Agent-Call GET ("/file?path=" + [Uri]::EscapeDataString($RemotePath)) $null 600
  [IO.File]::WriteAllBytes($LocalPath, $r.Content)
}

# 截取整个虚拟屏幕并保存为 PNG
function Agent-Shot([string]$LocalPng) {
  $r = Agent-Call GET "/screenshot" $null 60
  $tmp = [IO.Path]::GetTempFileName()
  [IO.File]::WriteAllBytes($tmp, $r.Content)
  Add-Type -AssemblyName System.Drawing
  $img = [Drawing.Image]::FromFile($tmp)
  try { $img.Save($LocalPng, [Drawing.Imaging.ImageFormat]::Png); "$($img.Width)x$($img.Height)" } finally { $img.Dispose(); Remove-Item $tmp -ErrorAction SilentlyContinue }
}

function Agent-Exit { try { (Agent-Call POST "/exit" ([byte[]]@()) 5).Content } catch { "(已退出)" } }
