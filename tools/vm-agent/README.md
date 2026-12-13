# vm-agent：来宾内的测试代理

**不属于 win-desk-kit 库本身**，只是我们在虚拟机里做真机测试时用的工具；只应安装在一次性的测试虚拟机里。

## 为什么要有它

用 `vmrun`（VMware Tools 的来宾操作）驱动虚拟机很不方便：

- 直接启动的程序拿到的是 UAC 过滤后的令牌，需要管理员权限的 GUI 程序（如 `regedit`）会报 740，
  只能每次建一个"最高权限 + 交互"的一次性计划任务绕过去；
- 拿不到标准输出，要重定向到来宾里的文件再轮询拷回；
- 引号、编码（OEM 代码页）处处出问题，每个操作都要先写 `.bat` 再拷进去；
- 每个操作 1~3 秒，出错只有 `exit=-1`。

这个代理在 `dev` 已登录的桌面里以**最高权限常驻**（登录时由计划任务拉起一次），宿主通过网络直接调用：
平均 **约 100 ms 一次调用**，同步返回 stdout/stderr/退出码，超时杀整棵进程树，能传文件、能截整个虚拟屏幕（所有显示器）。
`vmrun` 只留给开关机、拍快照、还原快照。

## 安全

它是一个**远程命令执行服务**。必须配置令牌（环境变量 `WDK_AGENT_TOKEN` 或 exe 旁的 `agent.token`），没有令牌拒绝启动；
每个请求要带 `X-Token`。令牌不要提交到仓库。绑定 `0.0.0.0`，所以只能放在虚拟机的 NAT/仅主机网络里。

## 接口

| 请求 | 说明 |
| :-- | :-- |
| `GET /ping` | `pong` |
| `POST /run?timeout=60&cwd=..&visible=0\|1`，请求体是命令行 | 经 `cmd /s /c` 执行；响应体 = stdout ++ stderr，响应头 `X-Exit-Code` / `X-Timed-Out` / `X-Elapsed-Ms` / `X-Stdout-Len` |
| `PUT /file?path=..` / `GET /file?path=..` | 传文件 |
| `GET /screenshot` | 整个虚拟屏幕的 BMP |
| `POST /exit` | 结束代理 |

宿主侧客户端是 `client.ps1`（`Agent-Init` / `Agent-Run` / `Agent-Put` / `Agent-Get` / `Agent-Shot`）。
本机默认的执行策略禁止 dot-source，用 `Invoke-Expression ([IO.File]::ReadAllText("client.ps1"))` 加载。

## 部署（一次）

1. `cargo build --release`（本目录是独立工程，不进库的依赖树）。
2. 拷 `vm-agent.exe` 和写了令牌的 `agent.token` 到来宾，比如 `C:\wdk-agent\`。
3. 来宾里放行入站端口并注册登录时提权运行的任务（管理员命令行）：

   ```
   netsh advfirewall firewall add rule name=wdk_agent dir=in action=allow protocol=TCP localport=7777 profile=any
   schtasks /create /tn wdk_agent /tr "C:\wdk-agent\vm-agent.exe" /sc onlogon /it /rl highest /ru <用户> /rp <密码> /f
   schtasks /run /tn wdk_agent
   ```

   需要该用户**自动登录**到桌面（否则登录界面上没有交互会话），即
   `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon` 里的 `AutoAdminLogon`、`DefaultUserName`、`DefaultPassword`。

## 做不到的

- **不能解锁登录界面**（Windows 不允许程序模拟密码输入），所以锁屏后自愈这类测试仍然没法在虚拟机里做。
- 没有认证之外的任何隔离：它能执行任何命令，别装在有价值的机器上。

## 用 VMware 做多显示器测试（我们踩过的坑）

- vmx 里要同时有 `svga.numDisplays = "2"`、`svga.autodetect = "TRUE"` 和
  `guestInfo.svga.wddm.bootTopology = "1920x1200+0+0 1920x1200+1920+0"`，**开机时**才会有两块显示器。
- **Workstation 的图形界面窗口会用它自己的窗口大小覆盖拓扑**（日志里是 `Resolution_Set`）。用 `vmrun start ... nogui`，并且确保没有那台虚拟机的界面窗口。
- 不要加 `guestInfo.svga.wddm.modeset="FALSE"` / `restrictModesToBootTopology="TRUE"`，在这里反而让第二块显示器消失。
- 链接克隆请带 `-snapshot=<名>`；不带的话会在**原虚拟机上自动新建一个快照**。
- 链接克隆要求源虚拟机**已关机**。
