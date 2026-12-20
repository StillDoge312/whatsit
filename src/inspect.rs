use std::collections::HashMap;
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::ui::TargetKind;

const MAX_SCAN_ENTRIES: usize = 500;
const MAX_LIST_ITEMS: usize = 25;
const MAX_PREVIEW_CHARS: usize = 1200;

const MARKER_FILES: &[&str] = &[
    "README.md",
    "README.txt",
    "README",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "platformio.ini",
    "CMakeLists.txt",
    "Makefile",
    "Dockerfile",
    "docker-compose.yml",
    "docker-compose.yaml",
    "manifest.json",
    "mod.json",
    "info.json",
];

pub struct Inspection {
    pub title: String,
    pub meta: String,
    pub kind: TargetKind,
    pub snapshot: String,
    pub prompt: String,
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(h) = home_dir() {
            return h;
        }
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(h) = home_dir() {
            return h.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn fmt_size(n: u64) -> String {
    let mut val = n as f64;
    for unit in ["B", "K", "M", "G", "T"] {
        if val < 1024.0 || unit == "T" {
            return if unit == "B" {
                format!("{n} B")
            } else {
                format!("{val:.1} {unit}")
            };
        }
        val /= 1024.0;
    }
    format!("{n} B")
}

fn is_system_path(abs: &Path) -> bool {
    let s = abs.to_string_lossy();
    for prefix in [
        "/etc", "/var", "/usr", "/proc", "/sys", "/boot", "/dev", "/run", "/opt", "/lib", "/sbin",
        "/bin",
    ] {
        if s == prefix || s.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }
    if let Some(home) = home_dir() {
        if let Ok(rel) = abs.strip_prefix(&home) {
            if let Some(first) = rel.components().next() {
                if first.as_os_str().to_string_lossy().starts_with('.') {
                    return true;
                }
            }
        }
    }
    if let Some(name) = abs.file_name().and_then(|n| n.to_str()) {
        if name.starts_with('.') && name != "." && name != ".." {
            return true;
        }
    }
    false
}

fn display_path(abs: &Path) -> String {
    if let Some(home) = home_dir() {
        if abs == home {
            return "~".to_string();
        }
        if let Ok(rel) = abs.strip_prefix(&home) {
            return format!("~/{}", rel.display());
        }
    }
    abs.display().to_string()
}

fn run_quick(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn which_in_path(cmd: &str) -> Option<PathBuf> {
    if cmd.is_empty() || cmd.contains('/') || cmd.contains(' ') {
        return None;
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(cmd);
        if let Ok(meta) = fs::metadata(&cand) {
            if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
                return Some(cand);
            }
        }
    }
    None
}

fn read_text_head(path: &Path, max_lines: usize, max_chars: usize) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let mut buf = [0u8; 4096];
    let Ok(n) = f.read(&mut buf) else {
        return String::new();
    };
    if n == 0 || buf[..n].contains(&0) {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf[..n]);
    let joined: String = text
        .lines()
        .take(max_lines)
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = joined.trim();
    if trimmed.chars().count() > max_chars {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    }
}

fn peek_archive(path: &Path, size: u64) -> Vec<String> {
    if size > 50 * 1024 * 1024 {
        return Vec::new();
    }
    let name_l = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let pstr = path.to_string_lossy();
    let raw = if name_l.ends_with(".zip") {
        run_quick("unzip", &["-Z1", &pstr])
    } else if [".tar", ".tar.gz", ".tgz", ".tar.xz", ".tar.bz2", ".tar.zst"]
        .iter()
        .any(|ext| name_l.ends_with(ext))
    {
        run_quick("tar", &["-tf", &pstr])
    } else {
        String::new()
    };

    raw.lines()
        .filter(|l| !l.is_empty())
        .take(15)
        .map(|s| s.to_string())
        .collect()
}

fn resolve_target(raw_args: &[String]) -> (String, Option<PathBuf>) {
    if raw_args.is_empty() {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        return (".".to_string(), Some(cwd));
    }

    let joined = raw_args.join(" ").trim().to_string();
    if joined.is_empty() {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        return (".".to_string(), Some(cwd));
    }

    let cand = expand_tilde(&joined);
    if cand.exists() || cand.symlink_metadata().is_ok() {
        return (joined, Some(cand));
    }

    let stripped = joined.trim_end_matches('/');
    if !stripped.is_empty() && stripped != joined {
        let cand2 = expand_tilde(stripped);
        if cand2.exists() || cand2.symlink_metadata().is_ok() {
            return (joined, Some(cand2));
        }
    }

    if !joined.contains('/') {
        let low = joined.to_lowercase();
        if let Ok(rd) = fs::read_dir(".") {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.to_lowercase() == low {
                    return (name, Some(entry.path()));
                }
            }
        }
    }

    (joined, None)
}

fn plural_ru(n: usize, one: &str, few: &str, many: &str) -> String {
    let m100 = n % 100;
    let m10 = n % 10;
    let word = if (11..=14).contains(&m100) {
        many
    } else if m10 == 1 {
        one
    } else if (2..=4).contains(&m10) {
        few
    } else {
        many
    };
    format!("{n} {word}")
}

fn inspect_dir(path: &Path) -> (String, String, TargetKind, String) {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let home = home_dir().and_then(|h| fs::canonicalize(h).ok());
    let is_home = home.as_deref() == Some(abs.as_path());
    let is_sys = !is_home && is_system_path(&abs);

    let title = if is_home {
        "~".to_string()
    } else if is_sys {
        display_path(&abs)
    } else {
        abs.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs.display().to_string())
    };
    let kind = if is_sys {
        TargetKind::SystemDir
    } else {
        TargetKind::Dir
    };

    let mut parts = vec![format!("Тип: каталог\nПуть: {}", abs.display())];
    if is_home {
        parts.push("Примечание: корневой домашний каталог текущего пользователя (~)".to_string());
    }

    let mut vis_dirs: Vec<String> = Vec::new();
    let mut vis_files: Vec<(String, u64)> = Vec::new();
    let mut hid_dirs: Vec<String> = Vec::new();
    let mut hid_files: Vec<(String, u64)> = Vec::new();
    let mut exts: HashMap<String, usize> = HashMap::new();
    let mut truncated = false;

    match fs::read_dir(&abs) {
        Ok(rd) => {
            for (idx, entry_res) in rd.enumerate() {
                if idx >= MAX_SCAN_ENTRIES {
                    truncated = true;
                    break;
                }
                let Ok(entry) = entry_res else { continue };
                let name = entry.file_name().to_string_lossy().to_string();
                let is_hidden = name.starts_with('.');
                let Ok(ft) = entry.file_type() else {
                    if is_hidden {
                        hid_files.push((name, 0));
                    } else {
                        vis_files.push((name, 0));
                    }
                    continue;
                };
                if ft.is_dir() {
                    if is_hidden {
                        hid_dirs.push(name);
                    } else {
                        vis_dirs.push(name);
                    }
                } else {
                    let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    if is_hidden {
                        hid_files.push((name, sz));
                    } else {
                        if let Some(ext) = Path::new(&name).extension().and_then(|e| e.to_str()) {
                            if !ext.is_empty() && ext.len() <= 12 {
                                *exts.entry(format!(".{}", ext.to_lowercase())).or_insert(0) += 1;
                            }
                        }
                        vis_files.push((name, sz));
                    }
                }
            }
        }
        Err(e) => {
            parts.push(format!("Доступ: ошибка чтения ({e})"));
            let meta = if is_sys { "системный каталог" } else { "каталог" }.to_string();
            return (title, meta, kind, parts.join("\n"));
        }
    }

    vis_dirs.sort_by_key(|s| s.to_lowercase());
    vis_files.sort_by_key(|(s, _)| s.to_lowercase());
    hid_dirs.sort_by_key(|s| s.to_lowercase());
    hid_files.sort_by_key(|(s, _)| s.to_lowercase());

    let total_dirs = vis_dirs.len() + hid_dirs.len();
    let total_files = vis_files.len() + hid_files.len();
    let hid_total = hid_dirs.len() + hid_files.len();
    let plus = if truncated { "+" } else { "" };

    let mut summary = format!("Элементов: {total_dirs}{plus} папок, {total_files}{plus} файлов");
    if hid_total > 0 {
        summary.push_str(&format!(" (из них скрытых: {hid_total})"));
    }
    parts.push(summary);

    if !exts.is_empty() {
        let mut ext_vec: Vec<(String, usize)> = exts.into_iter().collect();
        ext_vec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let top: Vec<String> = ext_vec
            .into_iter()
            .take(6)
            .map(|(e, c)| format!("{c}×{e}"))
            .collect();
        parts.push(format!("Основные расширения: {}", top.join(", ")));
    }

    let mut listing: Vec<String> = Vec::new();
    if !vis_dirs.is_empty() || !vis_files.is_empty() {
        for d in vis_dirs.iter().take(15) {
            listing.push(format!("{d}/"));
        }
        let rem = MAX_LIST_ITEMS.saturating_sub(listing.len());
        for (f, sz) in vis_files.iter().take(rem) {
            listing.push(format!("{f} ({})", fmt_size(*sz)));
        }
    } else {
        for d in hid_dirs.iter().take(15) {
            listing.push(format!("{d}/"));
        }
        let rem = MAX_LIST_ITEMS.saturating_sub(listing.len());
        for (f, sz) in hid_files.iter().take(rem) {
            listing.push(format!("{f} ({})", fmt_size(*sz)));
        }
    }

    if listing.is_empty() {
        parts.push("Содержимое: пусто".to_string());
    } else {
        parts.push(format!("Содержимое:\n  {}", listing.join(", ")));
    }

    if !is_home && vis_files.is_empty() && !vis_dirs.is_empty() && vis_dirs.len() <= 4 {
        let mut sub_bits = Vec::new();
        for d in &vis_dirs {
            if let Ok(rd) = fs::read_dir(abs.join(d)) {
                let mut sub: Vec<String> = rd
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| !n.starts_with('.'))
                    .collect();
                sub.sort_by_key(|s| s.to_lowercase());
                sub.truncate(8);
                if !sub.is_empty() {
                    sub_bits.push(format!("{d}/: {}", sub.join(", ")));
                }
            }
        }
        if !sub_bits.is_empty() {
            parts.push(format!("Внутри подпапок:\n  {}", sub_bits.join("\n  ")));
        }
    }

    if !is_home {
        let mut snippets = 0usize;
        for rel in MARKER_FILES {
            if snippets >= 2 {
                break;
            }
            let fp = abs.join(rel);
            if fp.is_file() {
                let head = read_text_head(&fp, 14, 500);
                if !head.is_empty() {
                    parts.push(format!("Фрагмент {rel}:\n{head}"));
                    snippets += 1;
                }
            }
        }
    }

    let label = if is_sys { "системный каталог" } else { "каталог" };
    let counts = if total_dirs == 0 && total_files == 0 {
        "пусто".to_string()
    } else if total_dirs == 0 {
        format!("{}{plus}", plural_ru(total_files, "файл", "файла", "файлов"))
    } else if total_files == 0 {
        format!("{}{plus}", plural_ru(total_dirs, "папка", "папки", "папок"))
    } else {
        format!(
            "{}{plus}, {}{plus}",
            plural_ru(total_dirs, "папка", "папки", "папок"),
            plural_ru(total_files, "файл", "файла", "файлов")
        )
    };
    let meta = format!("{label} · {counts}");

    (title, meta, kind, parts.join("\n"))
}

fn inspect_file(path: &Path) -> (String, String, TargetKind, String) {
    let mut parts: Vec<String> = Vec::new();
    let is_symlink = path
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);

    if is_symlink {
        let target = fs::read_link(path)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "?".to_string());
        let exists = path.exists();
        parts.push(format!(
            "Тип: симлинк -> {target}{}",
            if exists { "" } else { " (битый)" }
        ));
        if !exists {
            let title = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());
            parts.push(format!("Путь: {}", path.display()));
            return (
                title,
                "битый симлинк".to_string(),
                TargetKind::BrokenSymlink,
                parts.join("\n"),
            );
        }
    }

    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let is_sys = is_system_path(&abs);
    let title = if is_sys {
        display_path(&abs)
    } else {
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| abs.display().to_string())
    };

    let Ok(st) = fs::metadata(&abs) else {
        parts.push(format!("Путь: {}", abs.display()));
        return (
            title,
            "файл".to_string(),
            TargetKind::File,
            parts.join("\n"),
        );
    };

    let sz = st.len();
    let sz_str = fmt_size(sz);
    let is_exec = st.permissions().mode() & 0o111 != 0;

    let file_desc = run_quick("file", &["-b", "--", &abs.to_string_lossy()]);
    parts.push(format!(
        "Тип: файл ({})",
        if file_desc.is_empty() {
            "неизвестно"
        } else {
            &file_desc
        }
    ));
    parts.push(format!("Путь: {}", abs.display()));
    parts.push(format!(
        "Размер: {sz_str}{}",
        if is_exec { " | исполняемый" } else { "" }
    ));

    let arch = peek_archive(&abs, sz);
    if !arch.is_empty() {
        parts.push(format!("Архив (первые файлы): {}", arch.join(", ")));
    } else if sz > 0 && sz <= 5 * 1024 * 1024 {
        let low = file_desc.to_lowercase();
        let looks_text = file_desc.is_empty()
            || ["text", "json", "xml", "script", "empty", "ascii", "utf-8", "toml", "yaml"]
                .iter()
                .any(|k| low.contains(k));
        if looks_text {
            let head = read_text_head(&abs, 25, MAX_PREVIEW_CHARS);
            if !head.is_empty() {
                parts.push(format!("Начало файла:\n{head}"));
            }
        }
    }

    let kind = if is_symlink {
        TargetKind::Symlink
    } else if is_sys {
        TargetKind::SystemFile
    } else if is_exec {
        TargetKind::Executable
    } else {
        TargetKind::File
    };

    let label = if is_symlink {
        "симлинк"
    } else if is_sys {
        "системный файл"
    } else if is_exec {
        "исполняемый файл"
    } else {
        "файл"
    };
    let meta = format!("{label} · {sz_str}");

    (title, meta, kind, parts.join("\n"))
}

fn inspect_concept(query: &str) -> (String, String, TargetKind, String) {
    let cwd = env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| ".".to_string());
    let mut parts = vec![format!("Запрос (не локальный путь в {cwd}): {query}")];

    if let Some(which_p) = which_in_path(query) {
        parts.push(format!("Команда в PATH: {}", which_p.display()));
        if let Ok(link) = fs::read_link(&which_p) {
            parts.push(format!("Симлинк на: {}", link.display()));
        }
        let whatis = run_quick("whatis", &[query]);
        if let Some(first) = whatis.lines().next() {
            if !first.is_empty() {
                parts.push(format!("man/whatis: {first}"));
            }
        }
        return (
            query.to_string(),
            "команда".to_string(),
            TargetKind::Command,
            parts.join("\n"),
        );
    }

    let whatis = run_quick("whatis", &[query]);
    if let Some(first) = whatis.lines().next() {
        if !first.is_empty() {
            parts.push(format!("man/whatis: {first}"));
        }
    }

    (
        query.to_string(),
        "справка".to_string(),
        TargetKind::Concept,
        parts.join("\n"),
    )
}

pub fn build_inspection(raw_args: &[String]) -> Inspection {
    let (query, target) = resolve_target(raw_args);
    let (title, meta, kind, snapshot) = match target {
        Some(p) if p.is_dir() => inspect_dir(&p),
        Some(p) => inspect_file(&p),
        None => inspect_concept(&query),
    };

    let prompt = format!(
        "Ты — сухой справочник-путеводитель по файловой системе, а не обзорщик. \
         Ответь на русском строго в 1-2 коротких нейтральных предложения по сути, без воды, \
         без догадок («судя по...»), без перечисления списков программ/скрытых папок и без markdown-заголовков.\n\
         - Если это системный/служебный файл, системный каталог, конфиг или команда: \
         сухо укажи назначение, роль для системы и важность (критично / не удалять / безопасно чистить).\n\
         - Если это стандартная или пользовательская папка (домашняя, Документы, Загрузки, рабочая, проектная): \
         сдержанно и обобщённо назови её назначение и тип содержимого, не разбирая дефолтные или скрытые элементы.\n\
         НЕ вызывай никакие инструменты, опирайся только на снимок ниже.\n\n\
         {snapshot}"
    );

    Inspection {
        title,
        meta,
        kind,
        snapshot,
        prompt,
    }
}
