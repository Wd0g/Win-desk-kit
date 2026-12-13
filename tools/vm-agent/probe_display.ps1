# 在来宾里运行：读取每块显示器的工作区，以及 explorer 的任务栏窗口（主 Shell_TrayWnd / 副 Shell_SecondaryTrayWnd）
# 的矩形与可见性；可按固定间隔连续采样，只在状态变化时输出一行（带相对时间戳）。
#
# 用法（来宾里）：powershell -NoProfile -ExecutionPolicy Bypass -File probe_display.ps1 [-Seconds 0] [-IntervalMs 100]
#   -Seconds 0   只输出一次当前状态；> 0 则连续采样这么多秒，状态变化才输出
Param([int]$Seconds = 0, [int]$IntervalMs = 100)
Add-Type -TypeDefinition @"
using System; using System.Runtime.InteropServices; using System.Text; using System.Collections.Generic;
public static class Probe {
  public delegate bool EP(IntPtr h, IntPtr l);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int l,t,r,b; }
  [DllImport("user32.dll")] static extern bool EnumWindows(EP p, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
  // 直接调系统接口枚举显示器。不要用 System.Windows.Forms.Screen.AllScreens：它在没有消息泵的长驻进程里会缓存结果，
  // 连续采样时显示器数量和工作区都是陈旧的（拿掉显示器之后还会说有两块）。
  public delegate bool MP(IntPtr hMon, IntPtr hdc, ref RECT r, IntPtr data);
  [StructLayout(LayoutKind.Sequential)] public struct MI { public int cb; public RECT mon; public RECT work; public uint flags; }
  [DllImport("user32.dll")] static extern bool EnumDisplayMonitors(IntPtr hdc, IntPtr clip, MP p, IntPtr data);
  [DllImport("user32.dll")] static extern bool GetMonitorInfo(IntPtr h, ref MI mi);
  public static List<int[]> Monitors() {
    var l = new List<int[]>();
    EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, (IntPtr h, IntPtr dc, ref RECT r, IntPtr d) => {
      var mi = new MI(); mi.cb = Marshal.SizeOf(typeof(MI)); if (GetMonitorInfo(h, ref mi)) l.Add(new int[] { mi.mon.l, mi.mon.t, mi.mon.r, mi.mon.b, mi.work.l, mi.work.t, mi.work.r, mi.work.b }); return true; }, IntPtr.Zero);
    l.Sort((a, b) => a[0].CompareTo(b[0]));
    return l;
  }
  public static string Taskbars() {
    var l = new List<string>();
    EnumWindows((h, p) => {
      var c = new StringBuilder(64); GetClassName(h, c, 64); var n = c.ToString();
      if (n == "Shell_TrayWnd" || n == "Shell_SecondaryTrayWnd") {
        uint pid; GetWindowThreadProcessId(h, out pid); string pn = "?";
        try { pn = System.Diagnostics.Process.GetProcessById((int)pid).ProcessName; } catch {}
        RECT r; GetWindowRect(h, out r);
        l.Add(n.Replace("Shell_", "").Replace("Wnd", "") + "(" + pn + ")=" + (IsWindowVisible(h) ? "vis" : "hid") + " [" + r.l + "," + r.t + "," + r.r + "," + r.b + "]");
      }
      return true; }, IntPtr.Zero);
    l.Sort();
    return string.Join(" | ", l);
  }
}
"@
[void][Probe]::SetProcessDpiAwarenessContext([IntPtr]-4)
function State {
  $s = [Probe]::Monitors()
  $m = ($s | ForEach-Object { "{0}x{1}@({2},{3}) work=({4},{5},{6},{7}) reserved_bottom={8}" -f ($_[2]-$_[0]), ($_[3]-$_[1]), $_[0], $_[1], $_[4], $_[5], $_[6], $_[7], ($_[3]-$_[7]) }) -join " ;; "
  "monitors=" + $s.Count + " :: " + $m + " :: taskbars: " + [Probe]::Taskbars()
}
if ($Seconds -le 0) { State; return }
$sw = [Diagnostics.Stopwatch]::StartNew(); $last = ""
while ($sw.Elapsed.TotalSeconds -lt $Seconds) {
  $cur = State
  # 同时输出和库的调试日志（WDK_DEBUG_WORKAREA）同源的时间戳：Unix 毫秒数 % 1_000_000，两份日志才能对上
  if ($cur -ne $last) { "[{0:000000}] {1,6} ms  {2}" -f ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() % 1000000), $sw.ElapsedMilliseconds, $cur; $last = $cur }
  Start-Sleep -Milliseconds $IntervalMs
}
