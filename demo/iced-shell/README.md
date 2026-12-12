# iced-shell：win-desk-kit 的 iced 演示

用 `win-desk-kit` 的事件流驱动一个自绘任务栏：运行中窗口、第三方托盘图标、音量/网络/电源/输入法、时钟；
拦截到原生菜单时条形窗口向上展开成菜单面板；有全屏应用时自动移出屏幕。

```powershell
# 先在仓库根目录构建看门狗（库不依赖 bin 目标，需要单独构建一次）
cargo build --bin win-desk-watchdog
cd demo\iced-shell
cargo run                              # Enhance：保留原生任务栏，自绘条停靠在它上方（没有托盘图标，因为没接管 Shell_TrayWnd）
cargo run -- --replace                 # Replace：隐藏原生任务栏并接管托盘；退出/崩溃由 Guard + 看门狗恢复
cargo run -- --replace --intercept-menu                     # 额外把原生 #32768 菜单渲染成面板
cargo run -- --replace --intercept-menu --auto-right-click 蓝牙   # 测试：第 6 秒自动对该托盘图标转发右键
```

需要管理员权限才能注册 AppBar（否则条上会显示警告，仍可运行）。
注意：Replace 模式下宿主窗口自己就是 `Shell_TrayWnd`，所以库不调用 `SHAppBarMessage`，
而是把“被隐藏的原生任务栏腾出的条带”作为 `WorkAreaChanged` 报告，演示窗口占用这个位置。
