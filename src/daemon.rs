use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const TURN_TIMEOUT_SECS: u64 = 45;
const INIT_TIMEOUT_SECS: u64 = 20;

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn idle_timeout_secs() -> u64 {
    env::var("WHTS_IDLE_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(900)
}

fn max_turns_per_session() -> u32 {
    env::var("WHTS_MAX_TURNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(25)
}

fn runtime_dir() -> PathBuf {
    if let Ok(base) = env::var("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(base);
        if p.is_dir() {
            return p;
        }
    }
    let uid = unsafe { libc::getuid() };
    let p = PathBuf::from(format!("/tmp/whts-{uid}"));
    let _ = fs::create_dir_all(&p);
    p
}

pub fn sock_path() -> PathBuf {
    runtime_dir().join("whts.sock")
}

pub fn pid_path() -> PathBuf {
    runtime_dir().join("whts.pid")
}

#[derive(Deserialize)]
struct DaemonReq {
    cmd: String,
    #[serde(default)]
    prompt: String,
}

#[derive(Serialize, Deserialize)]
pub struct PingResp {
    pub ok: bool,
    pub model: String,
    pub pid: u32,
    pub turns: u32,
}

struct AgyWorker {
    model: String,
    child: Option<Child>,
    turns: u32,
    buf: Vec<u8>,
}

impl AgyWorker {
    fn new(model: String) -> Self {
        Self {
            model,
            child: None,
            turns: 0,
            buf: Vec::with_capacity(8192),
        }
    }

    fn read_line_raw(&mut self, deadline: Instant) -> Result<Option<String>, String> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = self.buf.drain(..=pos).collect();
                return Ok(Some(String::from_utf8_lossy(&line_bytes).into_owned()));
            }

            let now = Instant::now();
            if now >= deadline {
                return Err("agy response timed out".to_string());
            }
            let rem_ms = (deadline - now).as_millis().min(500) as libc::c_int;

            let fd = match self.child.as_ref().and_then(|c| c.stdout.as_ref()) {
                Some(out) => out.as_raw_fd(),
                None => return Ok(None),
            };

            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("poll failed: {err}"));
            }
            if rc == 0 {
                if let Some(child) = self.child.as_mut() {
                    if let Ok(Some(_)) = child.try_wait() {
                        return Ok(None);
                    }
                }
                continue;
            }

            let mut tmp = [0u8; 16384];
            let n = unsafe { libc::read(fd, tmp.as_mut_ptr() as *mut libc::c_void, tmp.len()) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("read failed: {err}"));
            }
            if n == 0 {
                return Ok(None);
            }
            self.buf.extend_from_slice(&tmp[..n as usize]);
        }
    }

    fn ensure_started(&mut self) -> Result<(), String> {
        if let Some(child) = self.child.as_mut() {
            if let Ok(None) = child.try_wait() {
                if self.turns < max_turns_per_session() {
                    return Ok(());
                }
            }
            self.close();
        }

        self.buf.clear();
        let child = Command::new("agy")
            .args([
                "--model",
                &self.model,
                "--disable-slash-commands",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .current_dir("/tmp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn agy: {e}"))?;

        self.child = Some(child);
        self.turns = 0;

        let deadline = Instant::now() + Duration::from_secs(INIT_TIMEOUT_SECS);
        loop {
            match self.read_line_raw(deadline)? {
                None => {
                    self.close();
                    return Err("agy exited during init".to_string());
                }
                Some(line) => {
                    if let Ok(ev) = serde_json::from_str::<Value>(&line) {
                        if ev.get("event").and_then(|v| v.as_str()) == Some("init") {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    fn ask_stream<F>(&mut self, prompt: &str, mut on_chunk: F) -> Result<(), String>
    where
        F: FnMut(&str),
    {
        self.ensure_started()?;

        let payload = serde_json::json!({
            "event": "user",
            "message": { "content": prompt }
        });
        {
            let stdin = self
                .child
                .as_mut()
                .and_then(|c| c.stdin.as_mut())
                .ok_or_else(|| "agy stdin closed".to_string())?;
            let line = format!("{payload}\n");
            stdin
                .write_all(line.as_bytes())
                .and_then(|_| stdin.flush())
                .map_err(|e| format!("write to agy failed: {e}"))?;
        }
        self.turns += 1;

        let mut got_delta = false;
        let deadline = Instant::now() + Duration::from_secs(TURN_TIMEOUT_SECS);
        loop {
            match self.read_line_raw(deadline) {
                Ok(None) => {
                    self.close();
                    return Err("agy closed stream mid-turn".to_string());
                }
                Err(e) => {
                    self.close();
                    return Err(e);
                }
                Ok(Some(line)) => {
                    let Ok(ev) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    match ev.get("event").and_then(|v| v.as_str()) {
                        Some("step_update") => {
                            if let Some(su) = ev.get("step_update") {
                                if su.get("step_type").and_then(|v| v.as_str())
                                    == Some("agent_response")
                                {
                                    if let Some(td) = su.get("text_delta").and_then(|v| v.as_str())
                                    {
                                        if !td.is_empty() {
                                            got_delta = true;
                                            on_chunk(td);
                                        }
                                    }
                                }
                            }
                        }
                        Some("result") => {
                            if let Some(res) = ev.get("result") {
                                let status = res.get("status").and_then(|v| v.as_str());
                                if status.is_some() && status != Some("SUCCESS") {
                                    let err = res
                                        .get("error")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or(status.unwrap_or("ERROR"));
                                    return Err(err.to_string());
                                }
                                if !got_delta {
                                    if let Some(resp) = res.get("response").and_then(|v| v.as_str())
                                    {
                                        if !resp.is_empty() {
                                            on_chunk(resp);
                                        }
                                    }
                                }
                            }
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn close(&mut self) {
        if let Some(mut child) = self.child.take() {
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
        self.turns = 0;
        self.buf.clear();
    }
}

impl Drop for AgyWorker {
    fn drop(&mut self) {
        self.close();
    }
}

pub fn run_daemon(model: String) -> i32 {
    unsafe {
        libc::signal(libc::SIGTERM, handle_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handle_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    let sp = sock_path();
    let pp = pid_path();
    let _ = fs::remove_file(&sp);

    let listener = match UnixListener::bind(&sp) {
        Ok(l) => l,
        Err(_) => return 1,
    };
    let _ = fs::set_permissions(&sp, fs::Permissions::from_mode(0o600));
    let _ = listener.set_nonblocking(true);

    let pid = std::process::id();
    let _ = fs::write(&pp, format!("{pid}\n{model}\n"));

    let mut worker = AgyWorker::new(model.clone());
    let idle_limit = Duration::from_secs(idle_timeout_secs());
    let mut last_active = Instant::now();

    while !STOP_REQUESTED.load(Ordering::SeqCst) {
        if last_active.elapsed() > idle_limit {
            break;
        }

        let mut pfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 500) };
        if rc <= 0 {
            continue;
        }

        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(_) => continue,
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        last_active = Instant::now();

        let mut req_line = String::new();
        {
            let mut reader = BufReader::new(&stream);
            if reader.read_line(&mut req_line).is_err() || req_line.is_empty() {
                continue;
            }
        }
        let Ok(req) = serde_json::from_str::<DaemonReq>(&req_line) else {
            continue;
        };

        match req.cmd.as_str() {
            "ping" => {
                let resp = PingResp {
                    ok: true,
                    model: model.clone(),
                    pid,
                    turns: worker.turns,
                };
                if let Ok(s) = serde_json::to_string(&resp) {
                    let _ = writeln!(stream, "{s}");
                }
            }
            "stop" => {
                let _ = writeln!(stream, r#"{{"ok":true}}"#);
                break;
            }
            "ask" => {
                let mut alive = true;
                let res = worker.ask_stream(&req.prompt, |delta| {
                    if !alive {
                        return;
                    }
                    let frame = serde_json::json!({ "t": delta });
                    if writeln!(stream, "{frame}").is_err() || stream.flush().is_err() {
                        alive = false;
                    }
                });
                if alive {
                    match res {
                        Ok(()) => {
                            let _ = writeln!(stream, r#"{{"done":true}}"#);
                        }
                        Err(e) => {
                            let frame = serde_json::json!({ "err": e });
                            let _ = writeln!(stream, "{frame}");
                        }
                    }
                    let _ = stream.flush();
                }
            }
            _ => {}
        }
    }

    worker.close();
    drop(listener);
    let _ = fs::remove_file(&sp);
    let _ = fs::remove_file(&pp);
    0
}

pub fn ping_daemon() -> Option<PingResp> {
    let sp = sock_path();
    if !sp.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(&sp).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    writeln!(stream, r#"{{"cmd":"ping"}}"#).ok()?;
    let _ = stream.flush();

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line).ok()?;
    serde_json::from_str::<PingResp>(&line).ok()
}

pub fn stop_daemon() -> bool {
    let sp = sock_path();
    if !sp.exists() {
        return false;
    }
    if let Ok(mut stream) = UnixStream::connect(&sp) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        if writeln!(stream, r#"{{"cmd":"stop"}}"#).is_ok() {
            let _ = stream.flush();
            let mut line = String::new();
            let mut reader = BufReader::new(stream);
            let _ = reader.read_line(&mut line);
            return true;
        }
    }
    let _ = fs::remove_file(&sp);
    let _ = fs::remove_file(pid_path());
    false
}

pub fn ensure_daemon(model: &str) -> bool {
    if let Some(info) = ping_daemon() {
        if info.ok {
            return info.model == model;
        }
    }

    let Ok(exe) = env::current_exe() else {
        return false;
    };

    let mut cmd = Command::new(exe);
    cmd.args(["--_daemon", "--model", model])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    if cmd.spawn().is_err() {
        return false;
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(info) = ping_daemon() {
            if info.ok {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    false
}

pub fn query_daemon<F>(prompt: &str, mut on_chunk: F) -> Result<(), String>
where
    F: FnMut(&str),
{
    let sp = sock_path();
    let mut stream = UnixStream::connect(&sp).map_err(|e| format!("connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(TURN_TIMEOUT_SECS + 5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req = serde_json::json!({ "cmd": "ask", "prompt": prompt });
    writeln!(stream, "{req}").map_err(|e| format!("send failed: {e}"))?;
    stream.flush().map_err(|e| format!("flush failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut got_any = false;
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            break;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(t) = msg.get("t").and_then(|v| v.as_str()) {
            got_any = true;
            on_chunk(t);
        } else if let Some(err) = msg.get("err").and_then(|v| v.as_str()) {
            return Err(err.to_string());
        } else if msg.get("done").and_then(|v| v.as_bool()) == Some(true) {
            return Ok(());
        }
    }

    if got_any {
        Ok(())
    } else {
        Err("daemon closed connection".to_string())
    }
}

pub fn query_direct<F>(prompt: &str, model: &str, mut on_chunk: F) -> Result<(), String>
where
    F: FnMut(&str),
{
    let mut child = Command::new("agy")
        .args([
            "--model",
            model,
            "--disable-slash-commands",
            "--output-format",
            "stream-json",
            "-p",
            prompt,
        ])
        .current_dir("/tmp")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn agy: {e}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "missing agy stdout".to_string())?;
    let reader = BufReader::new(stdout);
    let mut got_delta = false;

    for line_res in reader.lines() {
        let Ok(line) = line_res else { break };
        let Ok(ev) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match ev.get("event").and_then(|v| v.as_str()) {
            Some("step_update") => {
                if let Some(su) = ev.get("step_update") {
                    if su.get("step_type").and_then(|v| v.as_str()) == Some("agent_response") {
                        if let Some(td) = su.get("text_delta").and_then(|v| v.as_str()) {
                            if !td.is_empty() {
                                got_delta = true;
                                on_chunk(td);
                            }
                        }
                    }
                }
            }
            Some("result") => {
                if let Some(res) = ev.get("result") {
                    if !got_delta {
                        if let Some(resp) = res.get("response").and_then(|v| v.as_str()) {
                            if !resp.is_empty() {
                                got_delta = true;
                                on_chunk(resp);
                            }
                        }
                    }
                    let status = res.get("status").and_then(|v| v.as_str());
                    if status.is_some() && status != Some("SUCCESS") {
                        let err = res
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or(status.unwrap_or("ERROR"));
                        let _ = child.wait();
                        return Err(err.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    let status = child.wait().map_err(|e| format!("wait failed: {e}"))?;
    if !got_delta && !status.success() {
        return Err(format!("agy exited with status {status}"));
    }
    Ok(())
}
