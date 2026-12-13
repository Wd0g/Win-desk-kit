//! 测试用的来宾内代理。
//!
//! 为什么需要它：`vmrun` 的来宾操作拿不到**提权的桌面会话**（得到的是 UAC 过滤后的令牌，GUI 测试要靠
//! 每次建一次性计划任务绕过去），拿输出要轮询文件，引号与编码处处出问题。这个代理在 `dev` 已登录的桌面里以
//! 最高权限常驻（登录时由计划任务拉起），宿主通过网络直接调用，不再经过 `vmrun`。
//!
//! 它是一个**远程命令执行服务**，所以：
//! - 必须配置令牌（环境变量 `WDK_AGENT_TOKEN`，或与 exe 同目录的 `agent.token` 文件），没有令牌拒绝启动；
//! - 每个请求要带请求头 `X-Token`，不对不处理；
//! - 只应该装在一次性的测试虚拟机里，别装在任何有价值的机器上。
//!
//! 接口（HTTP/1.1，`Connection: close`）：
//! - `GET  /ping`                        -> `pong`
//! - `POST /run?timeout=60&cwd=..&visible=0|1`，请求体是命令行文本（UTF-8）
//!   -> 响应体 = stdout 字节 ++ stderr 字节；响应头 `X-Exit-Code`、`X-Timed-Out`、`X-Elapsed-Ms`、`X-Stdout-Len`
//! - `PUT  /file?path=..`，请求体是文件内容；`GET /file?path=..` 取回
//! - `GET  /screenshot`                  -> 整个虚拟屏幕（所有显示器）的 BMP
//! - `POST /exit`                        -> 结束代理

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_BODY: usize = 512 * 1024 * 1024;

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn text(status: u16, s: &str) -> Self {
        Resp {
            status,
            headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())],
            body: s.as_bytes().to_vec(),
        }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            // 需要后面还有两个字符才可能是 %XX
            b'%' if i + 2 < b.len() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|x| u8::from_str_radix(x, 16).ok());
                if let Some(v) = h {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_request(stream: &TcpStream) -> std::io::Result<Req> {
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, qs) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let mut query = HashMap::new();
    for kv in qs.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        query.insert(percent_decode(k), percent_decode(v));
    }
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "body too large",
        ));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(Req {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn write_response(mut stream: &TcpStream, resp: Resp) {
    let reason = match resp.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        reason,
        resp.body.len()
    );
    for (k, v) in &resp.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&resp.body);
    let _ = stream.flush();
}

/// 读管道直到结束，结果经通道送回
fn drain<R: Read + Send + 'static>(mut r: R) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut v = Vec::new();
        let _ = r.read_to_end(&mut v);
        let _ = tx.send(v);
    });
    rx
}

fn run_command(cmdline: &str, cwd: Option<&str>, timeout: Duration, visible: bool) -> Resp {
    let start = Instant::now();
    let mut c = Command::new("cmd.exe");
    // `/s /c "<line>"`：/s 让 cmd 只剥掉最外层的一对引号，里面带引号、空格的路径原样保留
    c.raw_arg("/s")
        .raw_arg("/c")
        .raw_arg(format!("\"{cmdline}\""));
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    if !visible {
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => return Resp::text(400, &format!("spawn failed: {e}")),
    };
    let out_rx = drain(child.stdout.take().unwrap());
    let err_rx = drain(child.stderr.take().unwrap());
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            // 整棵进程树一起杀（测试程序可能又起了子进程）
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &child.id().to_string()])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(30));
    };
    let stdout = out_rx
        .recv_timeout(Duration::from_secs(3))
        .unwrap_or_default();
    let stderr = err_rx
        .recv_timeout(Duration::from_secs(3))
        .unwrap_or_default();
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    let mut body = stdout.clone();
    body.extend_from_slice(&stderr);
    Resp {
        status: 200,
        headers: vec![
            ("X-Exit-Code".into(), code.to_string()),
            ("X-Timed-Out".into(), timed_out.to_string()),
            (
                "X-Elapsed-Ms".into(),
                start.elapsed().as_millis().to_string(),
            ),
            ("X-Stdout-Len".into(), stdout.len().to_string()),
            ("Content-Type".into(), "application/octet-stream".into()),
        ],
        body,
    }
}

/// 抓取整个虚拟屏幕（所有显示器）并编码成 BMP（32 位、自上而下）
fn screenshot_bmp() -> Result<Vec<u8>, String> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let (x, y) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        );
        let (w, h) = (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        if w <= 0 || h <= 0 {
            return Err("virtual screen size is 0".into());
        }
        let hdc = GetDC(None);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp.into());
        let blt = BitBlt(
            mem,
            0,
            0,
            w,
            h,
            Some(hdc),
            x,
            y,
            ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
        );
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // 自上而下
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, hdc);
        if blt.is_err() || lines == 0 {
            return Err(format!(
                "BitBlt/GetDIBits failed (blt={:?}, lines={lines})",
                blt.err()
            ));
        }
        let off = 14 + 40;
        let size = off + pixels.len();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&(off as u32).to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&(-h).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&[0; 24]);
        out.extend_from_slice(&pixels);
        Ok(out)
    }
}

fn handle(req: Req, token: &str) -> Resp {
    if req.headers.get("x-token").map(String::as_str) != Some(token) {
        return Resp::text(401, "bad token");
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/ping") => Resp::text(200, "pong"),
        ("POST", "/run") => {
            let cmd = String::from_utf8_lossy(&req.body).into_owned();
            let timeout = req
                .query
                .get("timeout")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(60);
            let visible = req.query.get("visible").map(|v| v == "1").unwrap_or(false);
            run_command(
                &cmd,
                req.query.get("cwd").map(String::as_str),
                Duration::from_secs(timeout),
                visible,
            )
        }
        ("PUT", "/file") => match req.query.get("path") {
            Some(p) => {
                if let Some(dir) = std::path::Path::new(p).parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                match std::fs::write(p, &req.body) {
                    Ok(()) => Resp::text(200, &format!("wrote {} bytes", req.body.len())),
                    Err(e) => Resp::text(400, &format!("write failed: {e}")),
                }
            }
            None => Resp::text(400, "missing path"),
        },
        ("GET", "/file") => match req.query.get("path") {
            Some(p) => match std::fs::read(p) {
                Ok(b) => Resp {
                    status: 200,
                    headers: vec![("Content-Type".into(), "application/octet-stream".into())],
                    body: b,
                },
                Err(e) => Resp::text(404, &format!("read failed: {e}")),
            },
            None => Resp::text(400, "missing path"),
        },
        ("GET", "/screenshot") => match screenshot_bmp() {
            Ok(b) => Resp {
                status: 200,
                headers: vec![("Content-Type".into(), "image/bmp".into())],
                body: b,
            },
            Err(e) => Resp::text(400, &e),
        },
        ("POST", "/exit") => {
            thread::spawn(|| {
                thread::sleep(Duration::from_millis(200));
                std::process::exit(0);
            });
            Resp::text(200, "bye")
        }
        _ => Resp::text(404, "not found"),
    }
}

fn load_token() -> Option<String> {
    if let Ok(t) = std::env::var("WDK_AGENT_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t.trim().to_string());
        }
    }
    let p = std::env::current_exe().ok()?.with_file_name("agent.token");
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let Some(token) = load_token() else {
        eprintln!("没有令牌：设置环境变量 WDK_AGENT_TOKEN，或在 exe 旁边放 agent.token。拒绝启动（它是远程命令执行服务）。");
        std::process::exit(2);
    };
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(7777);
    let listener = match TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("监听 0.0.0.0:{port} 失败：{e}");
            std::process::exit(3);
        }
    };
    eprintln!("vm-agent 监听 0.0.0.0:{port}");
    for conn in listener.incoming().flatten() {
        let token = token.clone();
        thread::spawn(move || {
            let _ = conn.set_read_timeout(Some(Duration::from_secs(120)));
            match read_request(&conn) {
                Ok(req) => {
                    let resp = handle(req, &token);
                    write_response(&conn, resp);
                }
                Err(e) => write_response(&conn, Resp::text(400, &format!("bad request: {e}"))),
            }
        });
    }
}
