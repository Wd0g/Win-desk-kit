//! 异步事件流（`std` 实现，**不依赖任何异步运行时**）
//!
//! `ShellHost::start` 返回的是 `std::sync::mpsc::Receiver<ShellEvent>`，在 `async` 代码里直接 `recv()` 会阻塞
//! 执行器线程。[`EventStream`] 把它桥接成一个 `async` 接口：
//!
//! ```no_run
//! # async fn demo() -> win_desk_kit::error::ShellResult<()> {
//! use win_desk_kit::prelude::*;
//! let (host, mut events) = ShellHost::start_async(ShellConfig::default())?;
//! while let Some(ev) = events.next().await {
//!     println!("{ev:?}");
//! }
//! drop(host);
//! # Ok(()) }
//! ```
//!
//! 实现：一个后台线程阻塞在 `Receiver` 上，把事件放进共享队列并唤醒等待者的 `Waker`；`next()` 返回的 `Future`
//! 从队列里取。因此它**与运行时无关**（tokio、async-std、smol、`futures::executor`、手写执行器都可以），
//! 代价是多一个线程和一次队列转手。队列是**无界**的，与 `mpsc::channel` 一致——长期不消费会一直占内存。
//!
//! 启用 `futures` feature 后 [`EventStream`] 还实现了 `futures_core::Stream`，可以配合 `StreamExt`、`select!` 使用。

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::events::ShellEvent;

#[derive(Default)]
struct State {
    queue: VecDeque<ShellEvent>,
    waker: Option<Waker>,
    /// 发送端已全部关闭（宿主已停止），队列取空后 `next()` 返回 `None`
    closed: bool,
    /// `EventStream` 已被丢弃，桥接线程应当退出
    dropped: bool,
}

/// [`ShellEvent`] 的异步事件流。见[模块文档](self)。
pub struct EventStream {
    shared: Arc<Mutex<State>>,
    join: Option<JoinHandle<()>>,
}

/// 桥接线程检查"流是否已丢弃"的间隔。流被丢弃后线程最多再存活这么久。
const BRIDGE_POLL: Duration = Duration::from_millis(100);

impl EventStream {
    /// 把 `ShellHost::start` 返回的接收端包装成异步事件流（会启动一个桥接线程）
    pub fn new(rx: Receiver<ShellEvent>) -> Self {
        let shared = Arc::new(Mutex::new(State::default()));
        let bridge = Arc::clone(&shared);
        let join = std::thread::Builder::new()
            .name("win-desk-kit-eventstream".into())
            .spawn(move || loop {
                match rx.recv_timeout(BRIDGE_POLL) {
                    Ok(ev) => {
                        let waker = {
                            let mut s = match bridge.lock() {
                                Ok(s) => s,
                                Err(p) => p.into_inner(),
                            };
                            if s.dropped {
                                return;
                            }
                            s.queue.push_back(ev);
                            s.waker.take()
                        };
                        if let Some(w) = waker {
                            w.wake();
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        let s = match bridge.lock() {
                            Ok(s) => s,
                            Err(p) => p.into_inner(),
                        };
                        if s.dropped {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        let waker = {
                            let mut s = match bridge.lock() {
                                Ok(s) => s,
                                Err(p) => p.into_inner(),
                            };
                            s.closed = true;
                            s.waker.take()
                        };
                        if let Some(w) = waker {
                            w.wake();
                        }
                        return;
                    }
                }
            })
            .expect("启动事件流桥接线程失败");
        Self {
            shared,
            join: Some(join),
        }
    }

    /// 等待下一个事件；宿主停止且队列取空后返回 `None`。
    ///
    /// 取消安全：`Future` 被丢弃（例如在 `select!` 里落选）不会丢事件，事件仍留在队列里。
    // 方法名沿用异步流的惯例（与 `StreamExt::next` 一致）；返回的是 Future 而不是 Option，不会与 `Iterator::next` 混淆
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Next<'_> {
        Next { stream: self }
    }

    /// 不等待：队列里有事件就取一个。
    pub fn try_next(&mut self) -> Option<ShellEvent> {
        let mut s = match self.shared.lock() {
            Ok(s) => s,
            Err(p) => p.into_inner(),
        };
        s.queue.pop_front()
    }

    /// 队列里目前积压的事件数（用于观察消费是否跟得上）
    pub fn pending(&self) -> usize {
        match self.shared.lock() {
            Ok(s) => s.queue.len(),
            Err(p) => p.into_inner().queue.len(),
        }
    }

    fn poll_next_event(&self, cx: &mut Context<'_>) -> Poll<Option<ShellEvent>> {
        let mut s = match self.shared.lock() {
            Ok(s) => s,
            Err(p) => p.into_inner(),
        };
        if let Some(ev) = s.queue.pop_front() {
            Poll::Ready(Some(ev))
        } else if s.closed {
            Poll::Ready(None)
        } else {
            // 只保留最近一次 poll 的 waker（同一个流同一时刻只应有一个等待者）
            match &s.waker {
                Some(w) if w.will_wake(cx.waker()) => {}
                _ => s.waker = Some(cx.waker().clone()),
            }
            Poll::Pending
        }
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        if let Ok(mut s) = self.shared.lock() {
            s.dropped = true;
        }
        // 桥接线程最迟在一个 BRIDGE_POLL 内发现并退出；这里不 join，避免 Drop 被阻塞
        drop(self.join.take());
    }
}

/// [`EventStream::next`] 返回的 `Future`
pub struct Next<'a> {
    stream: &'a mut EventStream,
}

impl Future for Next<'_> {
    type Output = Option<ShellEvent>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.stream.poll_next_event(cx)
    }
}

#[cfg(feature = "futures")]
impl futures_core::Stream for EventStream {
    type Item = ShellEvent;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_next_event(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{EnvGuardEvent, ShellEvent};
    use std::sync::mpsc;
    use std::task::Wake;

    /// 最小的 `block_on`：用线程 park/unpark 作 Waker，证明 `EventStream` 不依赖任何运行时
    struct ThreadWaker(std::thread::Thread, std::sync::atomic::AtomicUsize);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.0.unpark();
        }
    }
    fn block_on<F: Future>(fut: F, wakes: &Arc<ThreadWaker>) -> F::Output {
        let mut fut = Box::pin(fut);
        let waker = Waker::from(Arc::clone(wakes));
        let mut cx = Context::from_waker(&waker);
        loop {
            if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park_timeout(Duration::from_secs(5));
        }
    }
    fn waker() -> Arc<ThreadWaker> {
        Arc::new(ThreadWaker(std::thread::current(), Default::default()))
    }
    fn ev(n: u32) -> ShellEvent {
        ShellEvent::Warning {
            code: crate::events::WarningCode::NotElevated,
            message: n.to_string(),
        }
    }
    fn num(e: &ShellEvent) -> u32 {
        match e {
            ShellEvent::Warning { message, .. } => message.parse().unwrap(),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn delivers_in_order_then_ends_when_senders_close() {
        let (tx, rx) = mpsc::channel();
        let mut s = EventStream::new(rx);
        for i in 0..5 {
            tx.send(ev(i)).unwrap();
        }
        drop(tx);
        let w = waker();
        let got: Vec<u32> = (0..5)
            .map(|_| num(&block_on(s.next(), &w).expect("event")))
            .collect();
        assert_eq!(got, vec![0, 1, 2, 3, 4]);
        // 发送端关闭且队列取空：结束
        assert!(block_on(s.next(), &w).is_none());
        // 结束之后再 poll 仍然是 None，不会挂起
        assert!(block_on(s.next(), &w).is_none());
    }

    #[test]
    fn pending_future_is_woken_by_a_late_event() {
        let (tx, rx) = mpsc::channel();
        let mut s = EventStream::new(rx);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            tx.send(ev(42)).unwrap();
            tx // 保持发送端存活直到测试结束
        });
        let w = waker();
        let t0 = std::time::Instant::now();
        let e = block_on(s.next(), &w).expect("event");
        assert_eq!(num(&e), 42);
        assert!(
            t0.elapsed() >= Duration::from_millis(200),
            "应当是真的等到了事件，而不是立刻返回"
        );
        assert!(
            w.1.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "必须是被 Waker 唤醒的，而不是靠超时轮询"
        );
        let _tx = t.join().unwrap();
    }

    #[test]
    fn dropped_future_does_not_lose_events() {
        // 取消安全：next() 的 Future 被丢弃后，事件仍留在队列里
        let (tx, rx) = mpsc::channel();
        let mut s = EventStream::new(rx);
        let w = waker();
        let waker_h = Waker::from(Arc::clone(&w));
        let mut cx = Context::from_waker(&waker_h);
        {
            let mut f = Box::pin(s.next());
            assert!(f.as_mut().poll(&mut cx).is_pending());
        } // Future 在这里被丢弃
        tx.send(ev(7)).unwrap();
        let e = block_on(s.next(), &w).expect("event");
        assert_eq!(num(&e), 7);
    }

    #[test]
    fn try_next_and_pending_do_not_block() {
        let (tx, rx) = mpsc::channel();
        let mut s = EventStream::new(rx);
        assert!(s.try_next().is_none());
        tx.send(ev(1)).unwrap();
        tx.send(ev(2)).unwrap();
        let t0 = std::time::Instant::now();
        while s.pending() < 2 && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(s.pending(), 2);
        assert_eq!(num(&s.try_next().unwrap()), 1);
        assert_eq!(num(&s.try_next().unwrap()), 2);
        assert!(s.try_next().is_none());
    }

    #[test]
    fn bridge_thread_exits_after_stream_is_dropped() {
        let (tx, rx) = mpsc::channel::<ShellEvent>();
        let s = EventStream::new(rx);
        let weak = Arc::downgrade(&s.shared);
        drop(s);
        // 发送端还活着（宿主没停），桥接线程必须靠"流已丢弃"标记自己退出，否则会一直泄漏
        let t0 = std::time::Instant::now();
        while weak.upgrade().is_some() && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            weak.upgrade().is_none(),
            "桥接线程应在流丢弃后的一个轮询周期内退出"
        );
        drop(tx);
    }

    #[test]
    fn variants_other_than_warning_pass_through_unchanged() {
        let (tx, rx) = mpsc::channel();
        let mut s = EventStream::new(rx);
        tx.send(ShellEvent::EnvGuard(EnvGuardEvent::SystemResumed))
            .unwrap();
        let e = block_on(s.next(), &waker()).unwrap();
        assert!(matches!(
            e,
            ShellEvent::EnvGuard(EnvGuardEvent::SystemResumed)
        ));
    }
}
