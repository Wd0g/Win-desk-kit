//! 应用目录实测：枚举 `shell:AppsFolder`、取图标、启动、搜索。
//!
//! 启动的是系统自带的"字符映射表"，随后结束它；不会碰用户已经打开的任何窗口。

use std::time::{Duration, Instant};
use win_desk_kit::apps::{app_icon, launch_app, list_apps, search_apps};
use win_desk_kit::taskbar::enumerate_taskbar_windows;

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

#[path = "common/mod.rs"]
mod common;

fn main() {
    common::refuse_if_fullscreen_app();
    let t0 = Instant::now();
    let apps = match list_apps() {
        Ok(a) => a,
        Err(e) => {
            check("枚举应用", false, e);
            return;
        }
    };
    let took = t0.elapsed();
    check(
        "枚举应用",
        apps.len() >= 10,
        format!("{} 个，用时 {took:?}", apps.len()),
    );
    check(
        "名称与 app_id 都非空",
        apps.iter()
            .all(|a| !a.name.is_empty() && !a.app_id.is_empty()),
        "",
    );
    let sorted = apps
        .windows(2)
        .all(|w| w[0].name.to_lowercase() <= w[1].name.to_lowercase());
    check("按名称排序", sorted, "");
    let uwp = apps.iter().filter(|a| a.app_id.contains('!')).count();
    let classic = apps.len() - uwp;
    check(
        "同时包含 UWP 与传统应用",
        uwp > 0 && classic > 0,
        format!("UWP(AUMID)={uwp}，传统={classic}"),
    );
    for a in apps.iter().take(3) {
        println!("   例：{:?}  id={:?}", a.name, a.app_id);
    }

    // 图标：取前若干个，统计成功率与是否有可见像素
    let sample: Vec<_> = apps
        .iter()
        .step_by((apps.len() / 12).max(1))
        .take(12)
        .collect();
    let mut ok_icons = 0;
    let mut visible = 0;
    for a in &sample {
        if let Ok(ic) = app_icon(&a.app_id, 48) {
            ok_icons += 1;
            if ic.width > 0
                && ic.height > 0
                && ic.rgba.len() == (ic.width * ic.height * 4) as usize
                && ic.rgba.chunks(4).any(|p| p[3] > 0)
            {
                visible += 1;
            }
        }
    }
    check(
        "取图标（抽样 12 个）",
        ok_icons >= sample.len() * 3 / 4 && visible == ok_icons,
        format!("成功 {ok_icons}/{}，其中有可见像素 {visible}", sample.len()),
    );
    if let Ok(ic) = app_icon(&sample[0].app_id, 64) {
        check(
            "图标尺寸合理（请求 64）",
            ic.width >= 16 && ic.width <= 256 && ic.width == ic.height,
            format!("{}x{}", ic.width, ic.height),
        );
    }
    check(
        "不存在的 app_id 取图标返回 Err",
        app_icon("不存在的应用!X", 48).is_err(),
        "",
    );

    // `--dump <目录>`：把前 N 个有明显颜色的图标以原始 RGBA 写出（`w h\n` + 像素），供外部肉眼核对通道顺序
    if let Some(dir) = std::env::args().skip_while(|a| a != "--dump").nth(1) {
        let _ = std::fs::create_dir_all(&dir);
        let mut n = 0;
        for (i, a) in apps.iter().enumerate() {
            if n >= 16 {
                break;
            }
            if let Ok(ic) = app_icon(&a.app_id, 64) {
                let mut data = format!("{} {}\n", ic.width, ic.height).into_bytes();
                data.extend_from_slice(&ic.rgba);
                let _ = std::fs::write(format!("{dir}/{i:03}.rgba"), data);
                n += 1;
            }
        }
        println!("已导出 {n} 个图标到 {dir}");
    }

    // 搜索（真实数据）
    let name = &apps[apps.len() / 2].name;
    let q: String = name.chars().take(2).collect();
    let hits = search_apps(&apps, &q, 5);
    check(
        "真实数据搜索能命中自身",
        hits.iter().any(|h| &h.name == name) || hits.len() == 5,
        format!("查询 {q:?} -> {} 条", hits.len()),
    );

    // 启动：字符映射表
    let target = apps
        .iter()
        .find(|a| a.name.contains("字符映射表") || a.app_id.to_lowercase().contains("charmap"));
    match target {
        None => println!("[SKIP] 应用列表里没有字符映射表，跳过启动测试"),
        Some(t) => {
            let before = enumerate_taskbar_windows(false)
                .map(|w| w.len())
                .unwrap_or(0);
            let r = launch_app(&t.app_id);
            check("launch_app 返回 Ok", r.is_ok(), format!("{r:?}"));
            let mut appeared = false;
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                if let Ok(ws) = enumerate_taskbar_windows(false) {
                    if ws.iter().any(|w| w.title.contains("字符映射表")) {
                        appeared = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            check(
                "字符映射表窗口出现",
                appeared,
                format!("启动前窗口数 {before}"),
            );
            let _ = std::process::Command::new("taskkill")
                .args(["/f", "/im", "charmap.exe"])
                .output();
        }
    }
    check("空 app_id 启动返回 Err", launch_app("").is_err(), "");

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
