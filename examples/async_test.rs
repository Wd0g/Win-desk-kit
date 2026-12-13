//! 异步事件流实测：在**真实的 tokio 运行时**里消费真实宿主的事件（`ShellHost::start_async`）。
//!
//! 验证：
//! 1. `next().await` 能收到真实事件（改音量触发 `VolumeChanged` 推送），并且不阻塞运行时：
//!    同一个单线程运行时里并行跑的定时器任务在等待期间照常触发；
//! 2. 取消安全：`tokio::time::timeout` 包住 `next()` 超时落选后，之后到达的事件不丢；
//! 3. 启用 `futures` feature 时可以当作 `futures_core::Stream` 轮询；
//! 4. 宿主 `shutdown` 后流在取空队列后结束（返回 `None`），不会挂住。

use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;
use win_desk_kit::sys_status::{query_volume_status, set_master_volume};

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

fn percent_of(e: &ShellEvent) -> Option<u8> {
    match e {
        ShellEvent::SysStatus(SysStatusEvent::VolumeChanged { percent, .. }) => Some(*percent),
        _ => None,
    }
}

/// 等待下一个音量事件（最多 `ms` 毫秒）；超时返回 `None`
async fn next_volume(events: &mut EventStream, ms: u64) -> Option<u8> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, events.next()).await {
            Ok(Some(e)) => {
                if let Some(p) = percent_of(&e) {
                    return Some(p);
                }
            }
            Ok(None) | Err(_) => return None,
        }
    }
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    // 单线程运行时：任何阻塞都会让下面的"心跳"任务停摆，所以它能暴露"next() 阻塞了执行器"的问题
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();

    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .push_sys_status(Duration::from_millis(200))
        .build();
    let (host, mut events) = ShellHost::start_async(config)?;

    rt.block_on(async {
        // 心跳：每 50ms 计数一次，等待事件期间它必须照常运行
        let beats = Arc::new(AtomicU32::new(0));
        let b = Arc::clone(&beats);
        let hb = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                b.fetch_add(1, Ordering::SeqCst);
            }
        });

        // 1. 初始快照（启动时各发一次当前状态）
        let first = next_volume(&mut events, 3000).await;
        check("收到初始音量事件", first.is_some(), format!("{first:?}"));
        let v0 = match query_volume_status() {
            Ok(SysStatusEvent::VolumeChanged {
                level_scalar,
                is_muted,
                ..
            }) => (level_scalar, is_muted),
            _ => {
                check("读取当前音量", false, "失败");
                return;
            }
        };

        // 2. 改音量 -> 异步收到推送；同时统计心跳
        let beats_before = beats.load(Ordering::SeqCst);
        let target = if v0.0 > 0.5 { v0.0 - 0.05 } else { v0.0 + 0.05 };
        let want = (target * 100.0).round() as u8;
        let _ = set_master_volume(target, None);
        let t0 = Instant::now();
        let got = next_volume(&mut events, 3000).await;
        let waited = t0.elapsed();
        let beats_during = beats.load(Ordering::SeqCst) - beats_before;
        check(
            "改音量后 await 到 VolumeChanged",
            got == Some(want),
            format!("期望 {want}，收到 {got:?}，等了 {waited:?}"),
        );
        check(
            "等待期间同一运行时里的心跳任务照常运行（next() 没有阻塞执行器）",
            waited < Duration::from_millis(50) || beats_during as u128 >= waited.as_millis() / 120,
            format!("等待 {waited:?} 内心跳 {beats_during} 次"),
        );

        // 3. 取消安全：timeout 落选后，之后到达的事件不丢
        let lost = tokio::time::timeout(Duration::from_millis(300), events.next()).await;
        check("空闲时 timeout 落选（返回 Err）", lost.is_err(), "");
        let target2 = if target > 0.5 {
            target - 0.04
        } else {
            target + 0.04
        };
        let want2 = (target2 * 100.0).round() as u8;
        let _ = set_master_volume(target2, None);
        let got2 = next_volume(&mut events, 3000).await;
        check(
            "落选之后到达的事件没有丢",
            got2 == Some(want2),
            format!("期望 {want2}，收到 {got2:?}"),
        );

        // 4. 还原音量
        let _ = set_master_volume(v0.0, Some(v0.1));
        let _ = next_volume(&mut events, 1500).await;

        // 5. 作为 futures_core::Stream 轮询
        let polled = poll_as_stream(&mut events).await;
        check("可以作为 futures_core::Stream 轮询", polled, "");

        hb.abort();
    });

    // 6. 宿主停止后流结束
    host.shutdown();
    let ended = rt.block_on(async {
        let t0 = Instant::now();
        loop {
            match tokio::time::timeout(Duration::from_secs(3), events.next()).await {
                Ok(Some(_)) => {
                    if t0.elapsed() > Duration::from_secs(4) {
                        return false;
                    }
                }
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    });
    check("shutdown 后取空队列，流以 None 结束（没有挂住）", ended, "");

    let fails = unsafe { FAILS };
    println!(
        "\n{}",
        if fails == 0 {
            "ALL PASS".to_string()
        } else {
            format!("{fails} FAILED")
        }
    );
    Ok(())
}

/// 用 `futures_core::Stream::poll_next` 取一次事件（需要至少再来一个事件，所以先改一下音量触发）
async fn poll_as_stream(events: &mut EventStream) -> bool {
    use futures_core::Stream;
    let Ok(SysStatusEvent::VolumeChanged {
        level_scalar,
        is_muted,
        ..
    }) = query_volume_status()
    else {
        return false;
    };
    let t = if level_scalar > 0.5 {
        level_scalar - 0.03
    } else {
        level_scalar + 0.03
    };
    let _ = set_master_volume(t, None);
    let r = std::future::poll_fn(|cx| Pin::new(&mut *events).poll_next(cx)).await;
    let _ = set_master_volume(level_scalar, Some(is_muted));
    r.is_some()
}
