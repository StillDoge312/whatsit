use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

// Tokyo Night inspired 24-bit ANSI palette
const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";

const FG_FRAME: &str = "\x1b[38;2;86;95;137m"; // #565f89 slate
const FG_TEXT: &str = "\x1b[38;2;192;202;245m"; // #c0caf5 crisp foreground
const FG_TITLE: &str = "\x1b[1;38;2;224;232;255m"; // bold bright white-blue
const FG_MUTED: &str = "\x1b[38;2;120;124;153m"; // #787c99 muted metadata
const FG_CODE: &str = "\x1b[38;2;125;207;255m"; // #7dcfff inline code cyan

const FG_BLUE: &str = "\x1b[38;2;122;162;247m"; // #7aa2f7 directory
const FG_AMBER: &str = "\x1b[38;2;224;175;104m"; // #e0af68 system / config
const FG_CYAN: &str = "\x1b[38;2;125;207;255m"; // #7dcfff regular file
const FG_GREEN: &str = "\x1b[38;2;158;206;106m"; // #9ece6a command / exec
const FG_PURPLE: &str = "\x1b[38;2;187;154;247m"; // #bb9af7 symlink / concept
const FG_RED: &str = "\x1b[38;2;247;118;142m"; // #f7768e error / broken

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Dir,
    SystemDir,
    File,
    SystemFile,
    Executable,
    Symlink,
    BrokenSymlink,
    Command,
    Concept,
}

impl TargetKind {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Dir => "◈",
            Self::SystemDir => "◇",
            Self::File => "◆",
            Self::SystemFile => "◇",
            Self::Executable => "▸",
            Self::Symlink => "⇢",
            Self::BrokenSymlink => "✕",
            Self::Command => "▸",
            Self::Concept => "✦",
        }
    }

    pub fn accent(self) -> &'static str {
        match self {
            Self::Dir => FG_BLUE,
            Self::SystemDir | Self::SystemFile => FG_AMBER,
            Self::File => FG_CYAN,
            Self::Executable | Self::Command => FG_GREEN,
            Self::Symlink | Self::Concept => FG_PURPLE,
            Self::BrokenSymlink => FG_RED,
        }
    }
}

pub fn stdout_is_tty() -> bool {
    unsafe { libc::isatty(libc::STDOUT_FILENO) != 0 }
}

pub fn terminal_width() -> usize {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col >= 40 {
            return ws.ws_col as usize;
        }
    }
    80
}

pub fn short_model_name(model: &str) -> &str {
    model
        .strip_prefix("gemini-4-")
        .or_else(|| model.strip_prefix("gemini-"))
        .unwrap_or(model)
}

pub struct Spinner {
    state: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
    active: bool,
}

impl Spinner {
    pub fn start(enabled: bool, accent: &'static str) -> Self {
        if !enabled {
            return Self {
                state: Arc::new((Mutex::new(true), Condvar::new())),
                handle: None,
                active: false,
            };
        }

        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let state_bg = Arc::clone(&state);

        let handle = thread::spawn(move || {
            let (lock, cvar) = &*state_bg;
            let mut idx = 0usize;
            let mut guard = lock.lock().unwrap();
            while !*guard {
                let frame = SPINNER_FRAMES[idx % SPINNER_FRAMES.len()];
                idx += 1;
                {
                    let mut out = io::stdout().lock();
                    let _ = write!(
                        out,
                        "\r  {FG_FRAME}│{RESET} {accent}{frame}{RESET} {FG_MUTED}анализ…{RESET}"
                    );
                    let _ = out.flush();
                }
                let (g, _) = cvar.wait_timeout(guard, Duration::from_millis(80)).unwrap();
                guard = g;
            }
        });

        Self {
            state,
            handle: Some(handle),
            active: true,
        }
    }

    pub fn stop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let (lock, cvar) = &*self.state;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let mut out = io::stdout().lock();
        let _ = write!(out, "\r\x1b[2K");
        let _ = out.flush();
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Streams chunks with live word wrapping, left accent rail (`│`), and inline `` `code` `` tinting.
pub struct StreamRenderer {
    pretty: bool,
    max_width: usize,
    col: usize,
    in_code: bool,
    line_open: bool,
    wrote_any: bool,
    ended_newline: bool,
    pending_segments: Vec<(String, bool)>,
    pending_len: usize,
    pending_newline: bool,
}

impl StreamRenderer {
    pub fn new(pretty: bool) -> Self {
        let tw = terminal_width();
        let max_width = tw.saturating_sub(6).clamp(44, 76);
        Self {
            pretty,
            max_width,
            col: 0,
            in_code: false,
            line_open: false,
            wrote_any: false,
            ended_newline: false,
            pending_segments: Vec::new(),
            pending_len: 0,
            pending_newline: false,
        }
    }

    pub fn print_header(&self, title: &str, meta: &str, kind: TargetKind) {
        if !self.pretty {
            return;
        }
        let accent = kind.accent();
        let icon = kind.icon();
        let mut out = io::stdout().lock();
        let _ = write!(
            out,
            "\n  {FG_FRAME}╭─{RESET} {accent}{icon}{RESET} {FG_TITLE}{title}{RESET}"
        );
        if !meta.is_empty() {
            let _ = write!(out, "  {FG_MUTED}·  {meta}{RESET}");
        }
        let _ = writeln!(out);
        let _ = out.flush();
    }

    pub fn push(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        if !self.pretty {
            let mut out = io::stdout().lock();
            let _ = out.write_all(chunk.as_bytes());
            let _ = out.flush();
            self.wrote_any = true;
            self.ended_newline = chunk.ends_with('\n');
            return;
        }

        for ch in chunk.chars() {
            match ch {
                '`' => {
                    self.in_code = !self.in_code;
                }
                '\r' => {}
                '\n' => {
                    self.flush_word();
                    if self.col > 0 {
                        self.pending_newline = true;
                    }
                }
                c if c.is_whitespace() => {
                    self.flush_word();
                }
                c => {
                    if let Some((last_text, last_code)) = self.pending_segments.last_mut() {
                        if *last_code == self.in_code {
                            last_text.push(c);
                        } else {
                            let mut s = String::new();
                            s.push(c);
                            self.pending_segments.push((s, self.in_code));
                        }
                    } else {
                        let mut s = String::new();
                        s.push(c);
                        self.pending_segments.push((s, self.in_code));
                    }
                    self.pending_len += 1;
                }
            }
        }
    }

    fn flush_word(&mut self) {
        if self.pending_len == 0 {
            return;
        }

        let mut out = io::stdout().lock();
        if !self.line_open {
            let _ = write!(out, "  {FG_FRAME}│{RESET} ");
            self.line_open = true;
            self.col = 0;
        } else if self.pending_newline {
            let _ = write!(out, "\n  {FG_FRAME}│{RESET} ");
            self.col = 0;
            self.pending_newline = false;
        } else if self.col > 0 && self.col + 1 + self.pending_len > self.max_width {
            let _ = write!(out, "\n  {FG_FRAME}│{RESET} ");
            self.col = 0;
        } else if self.col > 0 {
            let _ = out.write_all(b" ");
            self.col += 1;
        }

        for (seg, is_code) in self.pending_segments.drain(..) {
            if is_code {
                let _ = write!(out, "{FG_CODE}{seg}{RESET}");
            } else {
                let _ = write!(out, "{FG_TEXT}{seg}{RESET}");
            }
        }
        let _ = out.flush();

        self.col += self.pending_len;
        self.pending_len = 0;
        self.wrote_any = true;
    }

    pub fn finish(&mut self, elapsed_secs: f64, model: &str) {
        if !self.pretty {
            if self.wrote_any && !self.ended_newline {
                let mut out = io::stdout().lock();
                let _ = out.write_all(b"\n");
                let _ = out.flush();
            }
            return;
        }

        self.flush_word();
        let mut out = io::stdout().lock();
        if self.line_open {
            let _ = writeln!(out);
        }
        let mshort = short_model_name(model);
        let _ = writeln!(
            out,
            "  {FG_FRAME}╰─{RESET} {FG_MUTED}{elapsed_secs:.1}s · {mshort}{RESET}\n"
        );
        let _ = out.flush();
    }

    pub fn print_error(&mut self, msg: &str) {
        if !self.pretty {
            eprintln!("whts: {msg}");
            return;
        }
        self.flush_word();
        let mut out = io::stdout().lock();
        if self.line_open {
            let _ = writeln!(out);
        }
        let _ = writeln!(out, "  {FG_FRAME}│{RESET} {FG_RED}ошибка: {msg}{RESET}");
        let _ = writeln!(out, "  {FG_FRAME}╰─{RESET}\n");
        let _ = out.flush();
    }
}

pub fn print_status(pretty: bool, info: Option<(u32, String, u32)>) {
    match (pretty, info) {
        (true, Some((pid, model, turns))) => {
            println!(
                "  {FG_GREEN}●{RESET} {BOLD}running{RESET}  {FG_MUTED}·  pid {pid} · {model} · {turns} turns{RESET}"
            );
        }
        (true, None) => {
            println!("  {FG_MUTED}○ stopped{RESET}");
        }
        (false, Some((pid, model, turns))) => {
            println!("running (pid={pid}, model={model}, turns={turns})");
        }
        (false, None) => {
            println!("stopped");
        }
    }
}

pub fn print_stopped(pretty: bool, was_running: bool) {
    if pretty {
        if was_running {
            println!("  {FG_AMBER}○{RESET} {FG_TEXT}whts daemon stopped{RESET}");
        } else {
            println!("  {FG_MUTED}○ whts daemon not running{RESET}");
        }
    } else if was_running {
        println!("whts daemon stopped");
    } else {
        println!("whts daemon not running");
    }
}

pub fn print_help(pretty: bool, default_model: &str) {
    if !pretty {
        println!(
            "whts — быстрая консольная справка по файлу, папке, команде или термину через agy.\n\
             \n\
             Использование: whts [опции] [цель...]\n\
             \n\
             Опции:\n\
               -m, --model <MODEL>  Модель agy (по умолчанию: {default_model})\n\
               -p, --plain          Простой вывод без рамки и цветов\n\
                   --color          Принудительно включить цветное оформление\n\
                   --cold           Разовый запуск без фонового демона\n\
                   --status         Статус фонового демона\n\
                   --stop           Остановить фоновый демон\n\
               -v, --verbose        Показать собранный снимок и время\n\
               -h, --help           Показать справку"
        );
        return;
    }

    println!();
    println!(
        "  {FG_CYAN}{BOLD}whts{RESET} {FG_MUTED}v0.2.0{RESET}  {FG_TEXT}— быстрый консольный путеводитель через agy{RESET}"
    );
    println!();
    println!("  {FG_MUTED}ИСПОЛЬЗОВАНИЕ{RESET}");
    println!("    {FG_GREEN}whts{RESET} {FG_TEXT}Рабочая папка{RESET}      {FG_MUTED}папка с пробелами без кавычек{RESET}");
    println!("    {FG_GREEN}whts{RESET} {FG_AMBER}/etc/fstab{RESET}         {FG_MUTED}системный файл (роль и важность){RESET}");
    println!("    {FG_GREEN}whts{RESET} {FG_BLUE}.{RESET}                  {FG_MUTED}текущий каталог (можно без аргументов){RESET}");
    println!("    {FG_GREEN}whts{RESET} {FG_PURPLE}systemd{RESET}            {FG_MUTED}команда или термин{RESET}");
    println!();
    println!("  {FG_MUTED}ОПЦИИ{RESET}");
    println!("    {FG_CYAN}-m, --model{RESET} {DIM}<id>{RESET}   {FG_TEXT}Модель agy{RESET} {FG_MUTED}({default_model}){RESET}");
    println!("    {FG_CYAN}-p, --plain{RESET}        {FG_TEXT}Простой текст без рамки и цветов{RESET}");
    println!("    {FG_CYAN}    --color{RESET}        {FG_TEXT}Принудительно включить цвета{RESET}");
    println!("    {FG_CYAN}    --cold{RESET}         {FG_TEXT}Разовый запрос без фонового демона{RESET}");
    println!("    {FG_CYAN}    --status{RESET}       {FG_TEXT}Статус фонового демона{RESET}");
    println!("    {FG_CYAN}    --stop{RESET}         {FG_TEXT}Остановить фоновый демон{RESET}");
    println!("    {FG_CYAN}-v, --verbose{RESET}      {FG_TEXT}Показать снимок объекта{RESET}");
    println!("    {FG_CYAN}-h, --help{RESET}         {FG_TEXT}Эта справка{RESET}");
    println!();
}
