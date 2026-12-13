//! iced 演示：用 `win-desk-kit` 的事件流驱动一个自绘任务栏。
//!
//! - 左：运行中窗口（点击激活）
//! - 右：第三方托盘图标（左键/右键转发）、音量 / 网络 / 电源 / 输入法、时钟
//! - 拦截到 `#32768` 原生菜单时（`--intercept-menu`），条形窗口向上展开成菜单面板，可点击执行命令
//! - 有全屏应用时自动隐藏
//!
//! 运行（需要管理员权限才能注册 AppBar，否则会在条上看到警告）：
//! `cargo run` （默认 Enhance 模式：保留原生任务栏，自绘条停靠在它上方）
//! `cargo run -- --replace` （隐藏原生任务栏；退出或崩溃由 Guard / 看门狗恢复）

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::futures::channel::mpsc as fmpsc;
use iced::futures::{SinkExt, StreamExt};
use iced::widget::{button, column, container, image, mouse_area, row, text, Space};
use iced::{window, Element, Length, Point, Size, Subscription, Task, Theme};
use win_desk_kit::monitor::{compute_appbar_rect, dip_to_px, enumerate_monitors};
use win_desk_kit::prelude::*;

const BAR_DIP: u32 = 48;
const MENU_ROW_DIP: f32 = 30.0;
const MENU_SEP_DIP: f32 = 9.0;
const MENU_WIDTH_DIP: f32 = 300.0;

type ShellRx = std::sync::mpsc::Receiver<ShellEvent>;
static EVENT_RX: Mutex<Option<ShellRx>> = Mutex::new(None);

fn main() -> iced::Result {
    // 必须在创建任何窗口前设置，保证库与 iced 看到的都是物理像素
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().collect();
    let replace = args.iter().any(|a| a == "--replace");
    let intercept_menu = args.iter().any(|a| a == "--intercept-menu");

    let mons = enumerate_monitors().expect("枚举显示器失败");
    let m = mons[0].clone();
    let bar_px = dip_to_px(BAR_DIP, m.dpi);
    let initial = compute_appbar_rect(m.rect, AppBarEdge::Bottom, bar_px);
    let scale = m.dpi as f32 / 96.0;

    let config = ShellConfig::builder()
        .mode(if replace {
            ShellMode::Replace
        } else {
            ShellMode::Enhance
        })
        .enable_appbar(true)
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(BAR_DIP)
        .appbar_all_monitors(false)
        .intercept_native_menu(intercept_menu)
        .watchdog(true)
        .watchdog_path(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/debug/win-desk-watchdog.exe"
        ))
        .build();
    let (host, rx) = ShellHost::start(config)
        .expect("启动 ShellHost 失败（找不到看门狗？先在仓库根目录 cargo build）");
    *EVENT_RX.lock().unwrap() = Some(rx);
    let host = Arc::new(host);

    let host_for_boot = Arc::clone(&host);
    let result = iced::application(
        move || Shell::new(Arc::clone(&host_for_boot), m.clone(), initial),
        Shell::update,
        Shell::view,
    )
    .title("win-desk-kit · iced shell")
    .subscription(Shell::subscription)
    .theme(|_: &Shell| Theme::Dark)
    .window(window::Settings {
        size: Size::new(initial.width() as f32 / scale, BAR_DIP as f32),
        position: window::Position::Specific(Point::new(
            initial.left as f32 / scale,
            initial.top as f32 / scale,
        )),
        decorations: false,
        resizable: false,
        level: window::Level::AlwaysOnTop,
        platform_specific: window::settings::PlatformSpecific {
            skip_taskbar: true,
            ..Default::default()
        },
        ..Default::default()
    })
    .run();
    // 显式关闭：不依赖 Arc 的析构顺序（iced 内部可能还持有闭包里的克隆）
    host.shutdown();
    result
}

struct WinEntry {
    snap: WindowSnapshot,
    icon: Option<image::Handle>,
}

struct Shell {
    host: Arc<ShellHost>,
    monitor: MonitorInfo,
    /// 当前 AppBar 在屏幕上的物理像素矩形（由 WorkAreaChanged 校正）
    bar_rect: ScreenRect,
    windows: Vec<WinEntry>,
    focused: Option<usize>,
    tray: Vec<TrayIconSnapshot>,
    /// 图标缓存：值里带像素哈希，图标被 NIM_MODIFY 换掉时才重新生成句柄
    tray_icons: HashMap<TrayItemKey, (u64, image::Handle)>,
    volume: String,
    network: String,
    power: String,
    ime: String,
    clock: String,
    warning: Option<String>,
    fullscreen: bool,
    menu: Option<PopupMenuSnapshot>,
    win_id: Option<window::Id>,
    tick: u64,
    /// 测试用：第 6 秒自动对提示文字含该关键字的托盘图标转发一次右键（`--auto-right-click 关键字`）
    auto_right_click: Option<String>,
}

#[derive(Debug, Clone)]
enum Msg {
    Shell(Box<ShellEvent>),
    Tick,
    WinId(Option<window::Id>),
    Activate(usize),
    TrayClick(TrayItemKey, TrayClickAction),
    MenuCommand(u32),
    CloseMenu,
}

fn rgba_handle(i: &RgbaIcon) -> image::Handle {
    image::Handle::from_rgba(i.width, i.height, i.rgba.clone())
}

fn clean_label(s: &str) -> String {
    // 去掉助记符 & 与快捷键提示（\t 之后）
    let s = s.split('\t').next().unwrap_or(s);
    s.replace("&&", "\u{0}")
        .replace('&', "")
        .replace('\u{0}', "&")
}

impl Shell {
    fn new(host: Arc<ShellHost>, monitor: MonitorInfo, bar_rect: ScreenRect) -> (Self, Task<Msg>) {
        let mut s = Shell {
            host,
            monitor,
            bar_rect,
            windows: Vec::new(),
            focused: None,
            tray: Vec::new(),
            tray_icons: HashMap::new(),
            volume: "—".into(),
            network: "—".into(),
            power: "—".into(),
            ime: "—".into(),
            clock: String::new(),
            warning: None,
            fullscreen: false,
            menu: None,
            win_id: None,
            tick: 0,
            auto_right_click: std::env::args()
                .skip_while(|a| a != "--auto-right-click")
                .nth(1),
        };
        if let Ok(list) = s.host.list_windows() {
            for w in list {
                s.add_window(w);
            }
        }
        s.refresh_status();
        s.tick_clock();
        (s, window::oldest().map(Msg::WinId))
    }

    fn add_window(&mut self, snap: WindowSnapshot) {
        if snap.process_id == std::process::id() {
            return;
        }
        let icon = snap.icon.as_ref().map(rgba_handle);
        if let Some(e) = self.windows.iter_mut().find(|e| e.snap.hwnd == snap.hwnd) {
            e.snap = snap;
            if icon.is_some() {
                e.icon = icon;
            }
        } else {
            self.windows.push(WinEntry { snap, icon });
        }
    }

    /// 重新读取托盘列表；图标像素变化时更新缓存，已移除的图标从缓存删除
    fn refresh_tray(&mut self) {
        use std::hash::{Hash, Hasher};
        self.tray = self.host.list_tray_icons();
        self.tray_icons
            .retain(|k, _| self.tray.iter().any(|t| &t.key == k));
        for t in &self.tray {
            let Some(i) = &t.icon else { continue };
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (i.width, i.height, &i.rgba).hash(&mut h);
            let digest = h.finish();
            let stale = self
                .tray_icons
                .get(&t.key)
                .map(|(d, _)| *d != digest)
                .unwrap_or(true);
            if stale {
                self.tray_icons
                    .insert(t.key.clone(), (digest, rgba_handle(i)));
            }
        }
    }

    fn tick_clock(&mut self) {
        self.clock = chrono::Local::now()
            .format("%H:%M:%S\n%Y/%m/%d")
            .to_string();
    }

    fn refresh_status(&mut self) {
        for ev in win_desk_kit::sys_status::collect_all_sys_status() {
            self.apply_status(ev);
        }
    }

    fn apply_status(&mut self, ev: SysStatusEvent) {
        match ev {
            SysStatusEvent::VolumeChanged {
                percent, is_muted, ..
            } => {
                self.volume = if is_muted {
                    "🔇 静音".into()
                } else {
                    format!("🔊 {percent}%")
                }
            }
            SysStatusEvent::PowerChanged {
                ac_online,
                battery_percent,
                ..
            } => {
                self.power = match battery_percent {
                    Some(p) => format!("🔋 {p}%{}", if ac_online { " ⚡" } else { "" }),
                    None => {
                        if ac_online {
                            "⚡ 交流电".into()
                        } else {
                            "🔋 ?".into()
                        }
                    }
                }
            }
            SysStatusEvent::NetworkChanged {
                is_connected,
                profile_name,
                ..
            } => {
                self.network = if is_connected {
                    format!("🌐 {}", profile_name.unwrap_or_else(|| "已连接".into()))
                } else {
                    "🌐 未连接".into()
                }
            }
            SysStatusEvent::ImeStatusChanged {
                is_open,
                is_native_mode,
                ..
            } => {
                self.ime = if is_open && is_native_mode {
                    "中".into()
                } else {
                    "英".into()
                }
            }
            _ => {}
        }
    }

    /// 按当前 bar_rect / 菜单展开高度，把 iced 窗口摆到正确的位置
    fn reposition(&self) -> Task<Msg> {
        let Some(id) = self.win_id else {
            return Task::none();
        };
        if self.fullscreen {
            // 全屏应用占用屏幕：把条移到屏幕外而不是销毁
            return window::move_to(id, Point::new(-30000.0, -30000.0));
        }
        let scale = self.monitor.dpi as f32 / 96.0;
        let extra = self.menu_height_dip();
        let w = self.bar_rect.width() as f32 / scale;
        let h = BAR_DIP as f32 + extra;
        let x = self.bar_rect.left as f32 / scale;
        let y = self.bar_rect.top as f32 / scale - extra;
        Task::batch([
            window::resize(id, Size::new(w, h)),
            window::move_to(id, Point::new(x, y)),
        ])
    }

    fn menu_height_dip(&self) -> f32 {
        match &self.menu {
            // 面板内边距 16 + 顶部关闭按钮行 34 + 每行高度（分隔线更矮）
            Some(m) => {
                flatten_menu(&m.items)
                    .iter()
                    .map(|(_, it)| {
                        if it.is_separator {
                            MENU_SEP_DIP
                        } else {
                            MENU_ROW_DIP
                        }
                    })
                    .sum::<f32>()
                    + 16.0
                    + 34.0
            }
            None => 0.0,
        }
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::WinId(id) => {
                self.win_id = id;
                self.reposition()
            }
            Msg::Tick => {
                self.tick += 1;
                self.tick_clock();
                if self.tick.is_multiple_of(5) {
                    self.refresh_status();
                }
                if self.tick == 6 {
                    if let Some(kw) = self.auto_right_click.take() {
                        let list = self.host.list_tray_icons();
                        if let Some(t) = list.iter().find(|t| t.tooltip.contains(kw.as_str())) {
                            let (x, y) = cursor_pos();
                            let _ = self.host.click_tray_icon(
                                &t.key,
                                TrayClickAction::RightClick,
                                x,
                                y,
                            );
                        }
                    }
                }
                self.refresh_tray();
                Task::none()
            }
            Msg::Activate(h) => {
                let _ = self.host.activate_window(h);
                Task::none()
            }
            Msg::TrayClick(key, action) => {
                let (x, y) = cursor_pos();
                let _ = self.host.click_tray_icon(&key, action, x, y);
                Task::none()
            }
            Msg::MenuCommand(id) => {
                if let Some(m) = self.menu.take() {
                    let _ = self.host.execute_menu_command(m.owner_hwnd, id);
                }
                self.reposition()
            }
            Msg::CloseMenu => {
                self.menu = None;
                self.reposition()
            }
            Msg::Shell(ev) => self.on_shell_event(*ev),
        }
    }

    fn on_shell_event(&mut self, ev: ShellEvent) -> Task<Msg> {
        match ev {
            ShellEvent::Taskbar(t) => match t {
                TaskbarEvent::WindowCreated(s) | TaskbarEvent::WindowStateChanged(s) => {
                    self.add_window(s);
                }
                TaskbarEvent::WindowDestroyed { hwnd } => {
                    self.windows.retain(|e| e.snap.hwnd != hwnd)
                }
                TaskbarEvent::WindowActivated { hwnd } => self.focused = Some(hwnd),
                TaskbarEvent::WindowTitleChanged { hwnd, title } => {
                    if let Some(e) = self.windows.iter_mut().find(|e| e.snap.hwnd == hwnd) {
                        e.snap.title = title;
                    }
                }
                TaskbarEvent::WorkAreaChanged { allocated_rect, .. } => {
                    self.bar_rect = allocated_rect;
                    return self.reposition();
                }
                TaskbarEvent::MonitorsChanged(ms) => {
                    if let Some(p) = ms.into_iter().find(|m| m.is_primary) {
                        self.monitor = p;
                    }
                    return self.reposition();
                }
                TaskbarEvent::AppBarRegistrationFailed { reason, .. } => {
                    self.warning = Some(format!("AppBar 注册失败：{reason}"));
                }
                // 事件枚举是 #[non_exhaustive]，必须保留通配分支
                _ => {}
            },
            ShellEvent::Tray(_) => self.refresh_tray(),
            ShellEvent::Menu(MenuEvent::PopupIntercepted(m)) => {
                self.menu = Some(m);
                return self.reposition();
            }
            ShellEvent::Menu(MenuEvent::PopupFallbackNative { .. }) => {}
            ShellEvent::Menu(MenuEvent::PopupClosed { .. }) => {}
            ShellEvent::SysStatus(s) => self.apply_status(s),
            ShellEvent::EnvGuard(EnvGuardEvent::FullscreenAppChanged { is_fullscreen, .. }) => {
                self.fullscreen = is_fullscreen;
                return self.reposition();
            }
            ShellEvent::Warning { message, .. } => self.warning = Some(message),
            _ => {}
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Msg> {
        Subscription::batch([
            Subscription::run(shell_event_stream),
            iced::time::every(Duration::from_secs(1)).map(|_| Msg::Tick),
        ])
    }

    fn view(&self) -> Element<'_, Msg> {
        let bar = self.view_bar();
        match &self.menu {
            Some(m) => column![self.view_menu(m), bar].into(),
            None => bar,
        }
    }

    fn view_menu<'a>(&'a self, m: &'a PopupMenuSnapshot) -> Element<'a, Msg> {
        let mut col = column![].spacing(0);
        for (depth, it) in flatten_menu(&m.items) {
            let indent = Space::new().width(Length::Fixed(14.0 * depth as f32));
            let row_el: Element<Msg> = if it.is_separator {
                container(
                    container(Space::new().height(Length::Fixed(1.0)))
                        .style(container::bordered_box)
                        .width(Length::Fill),
                )
                .height(Length::Fixed(MENU_SEP_DIP))
                .padding([4, 0])
                .into()
            } else {
                let mark = if it.is_checked { "✓ " } else { "   " };
                let arrow = if it.children.is_empty() { "" } else { "  ▸" };
                let label = text(format!("{mark}{}{arrow}", clean_label(&it.text)));
                let mut b = button(row![indent, label])
                    .width(Length::Fill)
                    .height(Length::Fixed(MENU_ROW_DIP))
                    .style(button::text);
                if it.is_enabled && it.children.is_empty() && it.command_id != 0 {
                    b = b.on_press(Msg::MenuCommand(it.command_id));
                }
                b.into()
            };
            col = col.push(row_el);
        }
        let panel = container(col.padding(8))
            .style(container::rounded_box)
            .width(Length::Fixed(MENU_WIDTH_DIP));
        let close = button(text("✕"))
            .on_press(Msg::CloseMenu)
            .style(button::text);
        row![
            Space::new().width(Length::Fill),
            column![close, panel],
            Space::new().width(Length::Fixed(8.0))
        ]
        .into()
    }

    fn view_bar(&self) -> Element<'_, Msg> {
        let mut apps = row![].spacing(4).align_y(iced::Alignment::Center);
        for e in &self.windows {
            let focused = self.focused == Some(e.snap.hwnd);
            let mut content = row![].spacing(6).align_y(iced::Alignment::Center);
            if let Some(h) = &e.icon {
                content = content.push(image(h.clone()).width(20).height(20));
            }
            let title = if e.snap.state == WindowShowState::Minimized {
                format!("({})", e.snap.title)
            } else {
                e.snap.title.clone()
            };
            content = content.push(
                container(text(title).wrapping(text::Wrapping::None).size(13))
                    .width(Length::Fill)
                    .clip(true),
            );
            let b = button(content)
                .width(Length::Fixed(170.0))
                .height(Length::Fill)
                .style(if focused {
                    button::primary
                } else {
                    button::secondary
                })
                .on_press(Msg::Activate(e.snap.hwnd));
            apps = apps.push(b);
        }

        let mut tray = row![].spacing(8).align_y(iced::Alignment::Center);
        for t in &self.tray {
            if t.is_hidden {
                continue;
            }
            if let Some((_, h)) = self.tray_icons.get(&t.key) {
                let icon = mouse_area(image(h.clone()).width(22).height(22))
                    .on_press(Msg::TrayClick(t.key.clone(), TrayClickAction::LeftClick))
                    .on_right_press(Msg::TrayClick(t.key.clone(), TrayClickAction::RightClick));
                let tip = t.tooltip.lines().next().unwrap_or("").to_string();
                tray = tray.push(iced::widget::tooltip(
                    icon,
                    text(tip).size(12),
                    iced::widget::tooltip::Position::Top,
                ));
            }
        }

        let status = row![
            text(&self.ime).size(13),
            text(&self.network).size(13),
            text(&self.volume).size(13),
            text(&self.power).size(13),
        ]
        .spacing(12)
        .align_y(iced::Alignment::Center);

        let mut bar = row![]
            .spacing(14)
            .align_y(iced::Alignment::Center)
            .padding([4, 10]);
        bar = bar.push(container(apps).width(Length::Fill));
        if let Some(w) = &self.warning {
            bar = bar.push(text(format!("⚠ {}", w.chars().take(40).collect::<String>())).size(12));
        }
        bar = bar.push(tray).push(status).push(text(&self.clock).size(12));
        container(bar)
            .height(Length::Fixed(BAR_DIP as f32))
            .width(Length::Fill)
            .into()
    }
}

/// 把菜单树压平成 (缩进层级, 项) 列表，用于简单的纵向渲染
fn flatten_menu(items: &[MenuItemSnapshot]) -> Vec<(usize, &MenuItemSnapshot)> {
    fn go<'a>(
        items: &'a [MenuItemSnapshot],
        depth: usize,
        out: &mut Vec<(usize, &'a MenuItemSnapshot)>,
    ) {
        for it in items {
            out.push((depth, it));
            go(&it.children, depth + 1, out);
        }
    }
    let mut v = Vec::new();
    go(items, 0, &mut v);
    v
}

fn cursor_pos() -> (i32, i32) {
    use windows::Win32::Foundation::POINT;
    let mut p = POINT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

/// 把库的 `std::sync::mpsc` 事件通道桥接成 iced 的订阅流
fn shell_event_stream() -> impl iced::futures::Stream<Item = Msg> {
    iced::stream::channel(256, |mut out: fmpsc::Sender<Msg>| async move {
        let rx = EVENT_RX.lock().unwrap().take();
        let Some(rx) = rx else {
            std::future::pending::<()>().await;
            return;
        };
        let (tx, mut arx) = fmpsc::unbounded::<ShellEvent>();
        std::thread::spawn(move || {
            while let Ok(ev) = rx.recv() {
                if tx.unbounded_send(ev).is_err() {
                    break;
                }
            }
        });
        while let Some(ev) = arx.next().await {
            let _ = out.send(Msg::Shell(Box::new(ev))).await;
        }
    })
}
