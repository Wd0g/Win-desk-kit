//! Replace 模式下作为外壳处理其他程序的 AppBar 注册（`SHAppBarMessage`）。
//!
//! Replace 模式下宿主窗口的类名是 `Shell_TrayWnd`，所有程序调用 `SHAppBarMessage` 时消息都会发给它。
//! 如果不处理，其他 AppBar 程序（侧栏、Rainmeter、别的自绘任务栏）在 Replace 下就**无法注册**。
//! 这里按真实 explorer 的行为处理这些消息，并把它们占用的位置并入工作区。
//!
//! # 线协议（在 Windows 11 build 28000 上抓包确认，`examples/appbar_client.rs`）
//!
//! `SHAppBarMessage` 发 `WM_COPYDATA`，`dwData == 0`，`lpData` 是 64 字节（64 位调用方）：
//!
//! | 偏移 | 大小 | 含义 |
//! | :-- | :-- | :-- |
//! | 0 | u32 | `cbSize`（0x28，`APPBARDATA` 的 32 位式布局：`hWnd` 只占 4 字节） |
//! | 4 | u32 | `hWnd` |
//! | 8 | u32 | `uCallbackMessage` |
//! | 12 | u32 | `uEdge` |
//! | 16 | 4×i32 | `rc`（left top right bottom） |
//! | 32 | i64 | `lParam` |
//! | 40 | u32 | `dwMessage`（`ABM_*`） |
//! | 48 | u64 | `hSharedMemory`：需要回传结果的消息才有；内容与偏移 0..40 的头部相同 |
//! | 56 | u32 | `dwSourceProcessId` |
//!
//! 需要回传结果（`ABM_QUERYPOS` / `ABM_SETPOS` / `ABM_GETTASKBARPOS`）时，用 `SHLockShared(handle, pid)`
//! 取到共享内存，把调整后的 `uEdge`（+12）与 `rc`（+16）写回；`WM_COPYDATA` 的返回值是 `SHAppBarMessage` 的返回值。
//!
//! 32 位调用方（WOW64）的报文更短，布局不同，**目前不支持**（返回 0）。

use crate::config::{AppBarEdge, ScreenRect};

/// 报文总长（64 位调用方）
pub(crate) const WIRE_LEN: usize = 64;

/// 解析后的 AppBar 报文
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WireMsg {
    pub hwnd: u32,
    pub callback: u32,
    pub edge: u32,
    pub rc: ScreenRect,
    pub message: u32,
    pub shared: u64,
    pub pid: u32,
}

/// 解析 `SHAppBarMessage` 发来的报文；长度或 `cbSize` 不符返回 `None`
pub(crate) fn parse_wire(b: &[u8]) -> Option<WireMsg> {
    if b.len() < WIRE_LEN {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let i32_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    if u32_at(0) != 0x28 {
        return None;
    }
    Some(WireMsg {
        hwnd: u32_at(4),
        callback: u32_at(8),
        edge: u32_at(12),
        rc: ScreenRect::new(i32_at(16), i32_at(20), i32_at(24), i32_at(28)),
        message: u32_at(40),
        shared: u64::from_le_bytes(b[48..56].try_into().unwrap()),
        pid: u32_at(56),
    })
}

/// `ABE_*` -> [`AppBarEdge`]
pub(crate) fn edge_from_abe(e: u32) -> Option<AppBarEdge> {
    match e {
        0 => Some(AppBarEdge::Left),
        1 => Some(AppBarEdge::Top),
        2 => Some(AppBarEdge::Right),
        3 => Some(AppBarEdge::Bottom),
        _ => None,
    }
}

/// [`AppBarEdge`] -> `ABE_*`
pub(crate) fn abe_from_edge(e: AppBarEdge) -> u32 {
    match e {
        AppBarEdge::Left => 0,
        AppBarEdge::Top => 1,
        AppBarEdge::Right => 2,
        AppBarEdge::Bottom => 3,
    }
}

/// 一个已注册的第三方 AppBar
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Client {
    pub hwnd: usize,
    pub callback: u32,
    pub edge: AppBarEdge,
    /// `ABM_SETPOS` 提交过的位置；注册后还没提交时为 `None`（不占用工作区）
    pub rect: Option<ScreenRect>,
}

/// 各条边被占用的像素（从显示器边缘算起）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Extents {
    pub top: i32,
    pub bottom: i32,
    pub left: i32,
    pub right: i32,
}

impl Extents {
    pub fn get(&self, e: AppBarEdge) -> i32 {
        match e {
            AppBarEdge::Top => self.top,
            AppBarEdge::Bottom => self.bottom,
            AppBarEdge::Left => self.left,
            AppBarEdge::Right => self.right,
        }
    }

    pub fn set_max(&mut self, e: AppBarEdge, px: i32) {
        let slot = match e {
            AppBarEdge::Top => &mut self.top,
            AppBarEdge::Bottom => &mut self.bottom,
            AppBarEdge::Left => &mut self.left,
            AppBarEdge::Right => &mut self.right,
        };
        *slot = (*slot).max(px.max(0));
    }
}

/// 一个 AppBar 矩形从显示器边缘算起的占用像素（纯函数）
pub(crate) fn extent_of(monitor: ScreenRect, edge: AppBarEdge, rc: ScreenRect) -> i32 {
    match edge {
        AppBarEdge::Top => rc.bottom - monitor.top,
        AppBarEdge::Bottom => monitor.bottom - rc.top,
        AppBarEdge::Left => rc.right - monitor.left,
        AppBarEdge::Right => monitor.right - rc.left,
    }
    .max(0)
}

/// 把请求的位置调整成真实 explorer 会给出的位置（纯函数）：
///
/// - 沿 `edge` 方向保持请求的**厚度**，贴着显示器边缘再退让掉 `others` 里同一条边已被占用的像素
///   （包括我们自己的任务栏条与其他 AppBar），所以后注册的会叠在外侧已有的里面；
/// - 垂直于 `edge` 的方向：上/下边的 AppBar 铺满显示器宽度；左/右边的 AppBar 夹在上下占用之间，不与它们重叠。
pub(crate) fn place_appbar(
    monitor: ScreenRect,
    edge: AppBarEdge,
    requested: ScreenRect,
    others: Extents,
) -> ScreenRect {
    let thickness = match edge {
        AppBarEdge::Top | AppBarEdge::Bottom => requested.height(),
        AppBarEdge::Left | AppBarEdge::Right => requested.width(),
    }
    .max(0);
    match edge {
        AppBarEdge::Top => {
            let top = monitor.top + others.top;
            ScreenRect::new(monitor.left, top, monitor.right, top + thickness)
        }
        AppBarEdge::Bottom => {
            let bottom = monitor.bottom - others.bottom;
            ScreenRect::new(monitor.left, bottom - thickness, monitor.right, bottom)
        }
        AppBarEdge::Left => {
            let left = monitor.left + others.left;
            ScreenRect::new(
                left,
                monitor.top + others.top,
                left + thickness,
                monitor.bottom - others.bottom,
            )
        }
        AppBarEdge::Right => {
            let right = monitor.right - others.right;
            ScreenRect::new(
                right - thickness,
                monitor.top + others.top,
                right,
                monitor.bottom - others.bottom,
            )
        }
    }
}

/// 把所有第三方 AppBar 的占用并入工作区（纯函数）：每条边至少预留到它们占用的最大值，其余不变。
pub(crate) fn apply_clients(monitor: ScreenRect, work: ScreenRect, ext: Extents) -> ScreenRect {
    let mut w = work;
    for e in [
        AppBarEdge::Top,
        AppBarEdge::Bottom,
        AppBarEdge::Left,
        AppBarEdge::Right,
    ] {
        if ext.get(e) > crate::monitor::reserved_on_edge(monitor, w, e) {
            w = crate::monitor::work_area_with_reservation(monitor, w, e, ext.get(e));
        }
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sr(l: i32, t: i32, r: i32, b: i32) -> ScreenRect {
        ScreenRect::new(l, t, r, b)
    }

    /// 在真实机器上抓到的报文：`appbar_client --edge right --size 100` 的 ABM_SETPOS
    const REAL_SETPOS: [u8; 64] = [
        0x28, 0, 0, 0, 0x06, 0x01, 0x0a, 0, 0xa5, 0x06, 0, 0, 0x02, 0, 0, 0, 0x9c, 0x0e, 0, 0, 0,
        0, 0, 0, 0x00, 0x0f, 0, 0, 0x70, 0x08, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x03, 0, 0, 0, 0, 0,
        0, 0, 0xc9, 0xc0, 0, 0, 0, 0, 0, 0, 0x98, 0x58, 0, 0, 0, 0, 0, 0,
    ];

    #[test]
    fn parses_a_real_captured_setpos() {
        let m = parse_wire(&REAL_SETPOS).expect("parse");
        assert_eq!(m.hwnd, 0x000a_0106);
        assert_eq!(m.callback, 0x6a5);
        assert_eq!(edge_from_abe(m.edge), Some(AppBarEdge::Right));
        assert_eq!(m.rc, sr(3740, 0, 3840, 2160));
        assert_eq!(m.message, 3); // ABM_SETPOS
        assert_eq!(m.shared, 0xc0c9);
        assert_eq!(m.pid, 0x5898);
    }

    #[test]
    fn rejects_malformed_messages() {
        assert!(parse_wire(&REAL_SETPOS[..63]).is_none(), "太短");
        let mut bad = REAL_SETPOS;
        bad[0] = 0x30; // 32 位式布局以外的 cbSize（例如 64 位 APPBARDATA 的 0x30）：不认识，不要乱解析
        assert!(parse_wire(&bad).is_none());
        assert!(parse_wire(&[]).is_none());
    }

    #[test]
    fn abe_mapping_roundtrips() {
        for e in [
            AppBarEdge::Left,
            AppBarEdge::Top,
            AppBarEdge::Right,
            AppBarEdge::Bottom,
        ] {
            assert_eq!(edge_from_abe(abe_from_edge(e)), Some(e));
        }
        assert_eq!(edge_from_abe(4), None);
        assert_eq!(abe_from_edge(AppBarEdge::Bottom), 3); // ABE_BOTTOM
    }

    #[test]
    fn placement_stacks_inside_existing_bars_and_keeps_thickness() {
        let mon = sr(0, 0, 3840, 2160);
        // 没有别的 AppBar：贴着显示器边缘
        assert_eq!(
            place_appbar(
                mon,
                AppBarEdge::Right,
                sr(3000, 0, 3100, 2160),
                Extents::default()
            ),
            sr(3740, 0, 3840, 2160)
        );
        // 我们自己的任务栏条占了底部 72：后来的底部 AppBar 叠在它上面
        let ours = Extents {
            bottom: 72,
            ..Default::default()
        };
        assert_eq!(
            place_appbar(mon, AppBarEdge::Bottom, sr(0, 2100, 3840, 2160), ours),
            sr(0, 2028, 3840, 2088)
        );
        // 左右的 AppBar 夹在上下占用之间，不与它们重叠
        let tb = Extents {
            top: 50,
            bottom: 72,
            ..Default::default()
        };
        assert_eq!(
            place_appbar(mon, AppBarEdge::Left, sr(0, 0, 80, 2160), tb),
            sr(0, 50, 80, 2088)
        );
        // 同一边已有别的 AppBar（占 100）：往里退让
        let right100 = Extents {
            right: 100,
            ..Default::default()
        };
        assert_eq!(
            place_appbar(mon, AppBarEdge::Right, sr(3740, 0, 3840, 2160), right100),
            sr(3640, 0, 3740, 2160)
        );
        // 负坐标显示器
        let m2 = sr(-2560, -200, 0, 1240);
        assert_eq!(
            place_appbar(
                m2,
                AppBarEdge::Left,
                sr(-2560, -200, -2500, 1240),
                Extents::default()
            ),
            sr(-2560, -200, -2500, 1240)
        );
        // 厚度 0 / 负数不会产生反向矩形
        assert_eq!(
            place_appbar(mon, AppBarEdge::Top, sr(0, 0, 3840, 0), Extents::default()).height(),
            0
        );
        assert_eq!(
            place_appbar(mon, AppBarEdge::Top, sr(0, 10, 3840, 0), Extents::default()).height(),
            0
        );
    }

    #[test]
    fn extents_and_work_area_merge() {
        let mon = sr(0, 0, 3840, 2160);
        assert_eq!(
            extent_of(mon, AppBarEdge::Right, sr(3740, 0, 3840, 2160)),
            100
        );
        assert_eq!(
            extent_of(mon, AppBarEdge::Bottom, sr(0, 2028, 3840, 2088)),
            132
        ); // 从显示器边缘算起，含下面的 72
           // 并入：已有 72 的底部预留（原生/我们的），第三方底部 AppBar 的占用是 132 -> 底部预留到 132；右侧新增 100
        let work = sr(0, 0, 3840, 2088);
        let mut ext = Extents::default();
        ext.set_max(AppBarEdge::Bottom, 132);
        ext.set_max(AppBarEdge::Right, 100);
        assert_eq!(apply_clients(mon, work, ext), sr(0, 0, 3740, 2028));
        // 占用不超过现有预留：不改
        let mut small = Extents::default();
        small.set_max(AppBarEdge::Bottom, 50);
        assert_eq!(apply_clients(mon, work, small), work);
        // 没有任何第三方：不改
        assert_eq!(apply_clients(mon, work, Extents::default()), work);
    }
}
