//! 桌面图标读写实测（`desktop_icon_layout` / `move_desktop_icon`）。
//!
//! 会**临时移动**桌面上的一个图标再还原。为防测试中途崩溃，原始位置先写入临时文件，
//! 并用 Drop 守卫保证还原；若这个文件还在，说明上次没有还原成功，下次运行会先还原。
//!
//! 用法：`desktop_icons_test`（只读检查 + 移动/还原）；`desktop_icons_test --readonly` 只读。

use win_desk_kit::desktop::{desktop_icon_layout, move_desktop_icon, DesktopIcon};
use win_desk_kit::error::ShellError;

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

fn backup_path() -> std::path::PathBuf {
    std::env::temp_dir().join("wdk_desktop_icons_backup.txt")
}

fn save_backup(icons: &[DesktopIcon]) {
    let text: String = icons
        .iter()
        .map(|i| format!("{}\t{}\t{}\n", i.name, i.x, i.y))
        .collect();
    let _ = std::fs::write(backup_path(), text);
}

fn restore_from(icons: &[DesktopIcon]) -> usize {
    let mut failed = 0;
    for i in icons {
        if move_desktop_icon(&i.name, i.x, i.y).is_err() {
            failed += 1;
        }
    }
    failed
}

/// 离开作用域（含 panic 展开）时把图标还原到原位置
struct RestoreOnDrop(Vec<DesktopIcon>);
impl Drop for RestoreOnDrop {
    fn drop(&mut self) {
        let failed = restore_from(&self.0);
        if failed == 0 {
            let _ = std::fs::remove_file(backup_path());
        } else {
            eprintln!(
                "警告：{failed} 个图标未能还原，原始位置保存在 {}",
                backup_path().display()
            );
        }
    }
}

fn main() {
    let readonly = std::env::args().any(|a| a == "--readonly");

    // 上次异常退出留下的备份：先还原
    if let Ok(text) = std::fs::read_to_string(backup_path()) {
        let old: Vec<DesktopIcon> = text
            .lines()
            .filter_map(|l| {
                let mut p = l.split('\t');
                Some(DesktopIcon {
                    name: p.next()?.to_string(),
                    x: p.next()?.parse().ok()?,
                    y: p.next()?.parse().ok()?,
                })
            })
            .collect();
        println!("发现上次未还原的备份，先还原 {} 个图标", old.len());
        let failed = restore_from(&old);
        if failed == 0 {
            let _ = std::fs::remove_file(backup_path());
        }
    }

    let layout = match desktop_icon_layout() {
        Ok(l) => l,
        Err(e) => {
            check("读取桌面布局", false, e);
            return;
        }
    };
    check(
        "读取桌面布局",
        !layout.icons.is_empty(),
        format!(
            "{} 个图标；自动排列={}；网格对齐={}",
            layout.icons.len(),
            layout.auto_arrange,
            layout.snap_to_grid
        ),
    );
    // 只打印前几个图标，避免把用户桌面完整内容铺在输出里
    for i in layout.icons.iter().take(3) {
        println!("   例：{:?} @ ({}, {})", i.name, i.x, i.y);
    }
    let positions_distinct = {
        let mut s = std::collections::HashSet::new();
        layout.icons.iter().all(|i| s.insert((i.x, i.y)))
    };
    check("各图标位置互不重叠", positions_distinct, "");
    {
        let again = desktop_icon_layout().map(|l| l.icons).unwrap_or_default();
        let key = |v: &[DesktopIcon]| {
            let mut m: Vec<_> = v.iter().map(|i| (i.name.clone(), i.x, i.y)).collect();
            m.sort();
            m
        };
        let same_set = key(&again) == key(&layout.icons);
        let same_order = again == layout.icons;
        if !same_set {
            let a = key(&layout.icons);
            let b = key(&again);
            for x in a.iter().filter(|x| !b.contains(x)).take(5) {
                println!("   第一次有、第二次没有: {x:?}");
            }
            for x in b.iter().filter(|x| !a.contains(x)).take(5) {
                println!("   第二次有、第一次没有: {x:?}");
            }
        }
        check(
            "再读一次内容一致（读取不改变状态）",
            same_set,
            format!(
                "{} vs {} 个；顺序相同={same_order}",
                layout.icons.len(),
                again.len()
            ),
        );
    }

    if readonly {
        println!("\n（--readonly：跳过移动）");
        return;
    }

    // 不存在的图标
    let r = move_desktop_icon("这个图标不存在-wdk", 0, 0);
    check(
        "移动不存在的图标 -> InvalidConfig",
        matches!(r, Err(ShellError::InvalidConfig(_))),
        format!("{r:?}"),
    );

    if layout.auto_arrange {
        let r = move_desktop_icon(&layout.icons[0].name, 200, 200);
        check(
            "开启\"自动排列\"时移动返回 NotApplied",
            matches!(r, Err(ShellError::NotApplied(_))),
            format!("{r:?}"),
        );
        println!("\n桌面开启了自动排列图标，无法测试移动；其余检查已完成。");
        return;
    }

    // 移动：选第一个图标，挪到一个明显不同的位置，读回，再还原
    save_backup(&layout.icons);
    let _restore = RestoreOnDrop(layout.icons.clone());
    let target = &layout.icons[0];
    // 目标：原位置右下方 3 倍格距；吸附到网格时会略有偏差，所以只要求"明显移动了"
    let (tx, ty) = (target.x + 300, target.y + 300);
    match move_desktop_icon(&target.name, tx, ty) {
        Ok(moved) => {
            let dx = (moved.x - target.x).abs();
            let dy = (moved.y - target.y).abs();
            check(
                "移动后位置明显改变",
                dx >= 150 || dy >= 150,
                format!(
                    "{:?}: ({}, {}) -> ({}, {})，请求 ({tx}, {ty})",
                    target.name, target.x, target.y, moved.x, moved.y
                ),
            );
            let tol = if layout.snap_to_grid { 80 } else { 2 };
            check(
                if layout.snap_to_grid {
                    "实际位置接近请求位置（网格吸附，容差 80）"
                } else {
                    "实际位置等于请求位置（容差 2）"
                },
                (moved.x - tx).abs() <= tol && (moved.y - ty).abs() <= tol,
                format!("偏差 ({}, {})", moved.x - tx, moved.y - ty),
            );
            // 其他图标没被动
            let after = desktop_icon_layout().unwrap();
            let others_same = layout.icons.iter().skip(1).all(|o| {
                after
                    .icons
                    .iter()
                    .find(|a| a.name == o.name)
                    .map(|a| (a.x, a.y))
                    == Some((o.x, o.y))
            });
            check(
                "其他图标位置没有变化",
                others_same && after.icons.len() == layout.icons.len(),
                format!("{} 个", after.icons.len()),
            );
        }
        Err(e) => check("移动图标", false, e),
    }

    // 显式还原并核对（Drop 守卫是兜底）
    let failed = restore_from(&layout.icons);
    let end = desktop_icon_layout().unwrap();
    check(
        "还原后全部图标回到原位置",
        failed == 0 && end.icons == layout.icons,
        format!("还原失败 {failed} 个"),
    );

    let fails = unsafe { FAILS };
    println!(
        "\n{}",
        if fails == 0 {
            "ALL PASS".to_string()
        } else {
            format!("{fails} FAILED")
        }
    );
}
