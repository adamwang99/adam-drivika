// Adam Drivika - free desktop app by Adam Uses AI.
// Rust, local web interface on 127.0.0.1, transfer engine bundled alongside.
// The app never reads Google passwords or tokens: OAuth stays in the engine
// configuration on the user's own machine.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const VERSION: &str = "0.7.1";
const DEFAULT_PORT: u16 = 18766;

// ---------- JSON toi thieu ----------
#[derive(Clone, Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}
impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        if let Json::Obj(m) = self {
            m.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }
    fn as_str(&self) -> &str {
        if let Json::Str(s) = self { s } else { "" }
    }
    fn as_bool(&self) -> bool {
        matches!(self, Json::Bool(true))
    }
    fn as_arr(&self) -> Vec<Json> {
        if let Json::Arr(a) = self { a.clone() } else { Vec::new() }
    }
    fn as_f64(&self) -> f64 {
        if let Json::Num(n) = self { *n } else { 0.0 }
    }
}
struct Parser {
    chars: Vec<char>,
    pos: usize,
}
impl Parser {
    fn ws(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> char {
        self.ws();
        self.chars.get(self.pos).copied().unwrap_or('\0')
    }
    fn value(&mut self) -> Json {
        match self.peek() {
            '{' => {
                self.pos += 1;
                let mut obj = Vec::new();
                loop {
                    if self.peek() == '}' {
                        self.pos += 1;
                        break;
                    }
                    let key = if let Json::Str(s) = self.value() { s } else { String::new() };
                    if self.peek() == ':' {
                        self.pos += 1;
                    }
                    let val = self.value();
                    obj.push((key, val));
                    if self.peek() == ',' {
                        self.pos += 1;
                    }
                }
                Json::Obj(obj)
            }
            '[' => {
                self.pos += 1;
                let mut arr = Vec::new();
                loop {
                    if self.peek() == ']' {
                        self.pos += 1;
                        break;
                    }
                    arr.push(self.value());
                    if self.peek() == ',' {
                        self.pos += 1;
                    }
                }
                Json::Arr(arr)
            }
            '"' => Json::Str(self.string()),
            't' => {
                self.pos += 4;
                Json::Bool(true)
            }
            'f' => {
                self.pos += 5;
                Json::Bool(false)
            }
            'n' => {
                self.pos += 4;
                Json::Null
            }
            _ => {
                let start = self.pos;
                while self.pos < self.chars.len()
                    && matches!(self.chars[self.pos], '-' | '+' | '.' | 'e' | 'E' | '0'..='9')
                {
                    self.pos += 1;
                }
                let s: String = self.chars[start..self.pos].iter().collect();
                Json::Num(s.parse().unwrap_or(0.0))
            }
        }
    }
    fn string(&mut self) -> String {
        // gia dinh char hien tai la dau nhay kep
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.chars.len() {
            let c = self.chars[self.pos];
            self.pos += 1;
            match c {
                '"' => break,
                '\\' => {
                    let e = self.chars.get(self.pos).copied().unwrap_or('\0');
                    self.pos += 1;
                    match e {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'u' => {
                            let hex: String = self.chars[self.pos..(self.pos + 4).min(self.chars.len())]
                                .iter()
                                .collect();
                            self.pos += 4;
                            let mut code = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
                            // cap surrogate
                            if (0xD800..0xDC00).contains(&code)
                                && self.chars.get(self.pos) == Some(&'\\')
                                && self.chars.get(self.pos + 1) == Some(&'u')
                            {
                                let hex2: String = self.chars
                                    [(self.pos + 2)..(self.pos + 6).min(self.chars.len())]
                                    .iter()
                                    .collect();
                                if let Ok(lo) = u32::from_str_radix(&hex2, 16) {
                                    if (0xDC00..0xE000).contains(&lo) {
                                        code = 0x10000 + ((code - 0xD800) << 10) + (lo - 0xDC00);
                                        self.pos += 6;
                                    }
                                }
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        other => out.push(other),
                    }
                }
                other => out.push(other),
            }
        }
        out
    }
}
fn parse_json(text: &str) -> Json {
    let mut p = Parser {
        chars: text.chars().collect(),
        pos: 0,
    };
    p.value()
}
fn js(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------- Tien ich ----------
fn now_stamp_vn() -> String {
    // Gio Viet Nam UTC+7, khong phu thuoc thu vien timezone.
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + 7 * 3600;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // Thuat toan Howard Hinnant, z = so ngay tu 1970-01-01.
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}
fn is_remote_path(s: &str) -> bool {
    let s = s.trim();
    if s.contains("://") {
        return false;
    }
    if let Some(idx) = s.find(':') {
        if idx <= 1 {
            return false; // o dia Windows C:\...
        }
        let name = &s[..idx];
        return name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    }
    false
}
fn join_path(base: &str, sub: &str) -> String {
    let base = base.trim().trim_end_matches(['/', '\\']);
    if base.contains('\\') && !is_remote_path(base) {
        format!("{}\\{}", base, sub.replace('/', "\\"))
    } else {
        format!("{}/{}", base, sub)
    }
}
fn extract_drive_link(s: &str) -> Option<(&'static str, String)> {
    if !s.contains("drive.google.com") && !s.contains("docs.google.com") {
        return None;
    }
    let clean = |part: &str| -> String {
        part.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect()
    };
    if let Some(i) = s.find("/folders/") {
        let id = clean(&s[i + 9..]);
        if id.len() >= 10 {
            return Some(("folder", id));
        }
    }
    if let Some(i) = s.find("/file/d/") {
        let id = clean(&s[i + 8..]);
        if id.len() >= 10 {
            return Some(("file", id));
        }
    }
    if let Some(i) = s.find("id=") {
        let id = clean(&s[i + 3..]);
        if id.len() >= 10 {
            return Some(("file", id));
        }
    }
    None
}
fn dest_is_root(dest: &str) -> bool {
    let d = dest.trim();
    d == "/"
        || d == "\\"
        || d.ends_with(":/")
        || d.ends_with(":\\")
        || (is_remote_path(d) && d.split(':').nth(1).map(|p| p.trim_matches('/').is_empty()).unwrap_or(false))
        || (d.len() == 3 && d.as_bytes()[1] == b':')
}
fn quote_arg(a: &str) -> String {
    if a.is_empty() || a.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", a.replace('"', "\\\""))
    } else {
        a.to_string()
    }
}

// ---------- Trang thai hang doi ----------
#[derive(Clone)]
struct JobInfo {
    source: String,
    dest: String,
    mode: String,
    status: String, // queued | running | done | error | stopped
    log_path: String,
    command: String,
    exit_code: Option<i32>,
}
struct QueueState {
    running: bool,
    stop_requested: bool,
    jobs: Vec<JobInfo>,
}
struct Shared {
    queue: Mutex<QueueState>,
    child: Mutex<Option<Child>>,
    token: String,
    rclone: PathBuf,
    log_dir: PathBuf,
    policy_path: PathBuf,
    agent_token_path: PathBuf,
    mount_child: Mutex<Option<Child>>,
    mount_info: Mutex<String>,
    backup_path: PathBuf,
    agent_token: String,
}

fn rclone_path() -> PathBuf {
    if let Ok(p) = std::env::var("ADAM_RCLONE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["rclone-telegram.exe", "rclone-telegram", "rclone.exe", "rclone"] {
                let cand = dir.join(name);
                if cand.exists() {
                    return cand;
                }
            }
        }
    }
    PathBuf::from(if cfg!(windows) { "rclone.exe" } else { "rclone" })
}
fn run_capture(rclone: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(rclone)
        .args(args)
        .output()
        .map_err(|e| format!("Could not run the transfer engine ({}): {}", rclone.display(), e))?;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if text.trim().is_empty() {
            text = err.to_string();
        } else if !err.trim().is_empty() {
            text.push_str(&err);
        }
        return Err(text.trim().to_string());
    }
    Ok(text)
}
fn list_remotes(rclone: &Path) -> Vec<String> {
    match run_capture(rclone, &["listremotes"]) {
        Ok(t) => t
            .lines()
            .map(|l| l.trim().trim_end_matches(':').to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        Err(_) => Vec::new(),
    }
}

// ---------- Dung lenh rclone cho mot cap ----------
fn build_job_args(job: &Json) -> Result<Vec<String>, String> {
    let source_raw = job.get("source").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let dest_raw = job.get("dest").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let mode = job.get("mode").map(|v| v.as_str()).unwrap_or("copy").to_string();
    let dry = job.get("dry_run").map(|v| v.as_bool()).unwrap_or(false);
    let checksum = job.get("checksum").map(|v| v.as_bool()).unwrap_or(true);
    let exclude_secrets = job.get("exclude_secrets").map(|v| v.as_bool()).unwrap_or(false);
    let speed = job.get("speed").map(|v| v.as_str()).unwrap_or("balanced").to_string();
    let transfers = job
        .get("transfers")
        .map(|v| v.as_f64() as i64)
        .unwrap_or(match speed.as_str() { "fast" => 8, "gentle" => 2, _ => 4 })
        .clamp(1, 32);
    if source_raw.is_empty() || dest_raw.is_empty() {
        return Err("Source or destination is missing.".to_string());
    }
    if source_raw.trim_end_matches(['/', '\\']).eq_ignore_ascii_case(dest_raw.trim_end_matches(['/', '\\'])) {
        return Err("Source and destination are the same; blocked to avoid overwriting itself.".to_string());
    }
    if (mode == "sync" || mode == "snapshot") && dest_is_root(&dest_raw) {
        return Err("Blocked: mirror sync and backup cannot target a drive root. Choose a dedicated destination folder, for example gdrive:MyBackup.".to_string());
    }

    let mut args: Vec<String> = Vec::new();
    let mut extra_flags: Vec<String> = Vec::new();

    if let Some((kind, id)) = extract_drive_link(&source_raw) {
        if kind == "file" {
            if mode != "copy" {
                return Err("A single-file link only supports safe copy mode.".to_string());
            }
            args.push("copyurl".to_string());
            args.push(format!("https://drive.google.com/uc?export=download&id={}", id));
            args.push(dest_raw.clone());
            args.push("--auto-filename".to_string());
            args.push("--no-clobber".to_string());
            if dry {
                args.push("--dry-run".to_string());
            }
            args.push("-v".to_string());
            return Ok(args);
        }
        // Link thu muc: doc bang mot Drive da ket noi (ke ca chi-doc).
        // Khong nhung API key dung chung vao app.
        let via = job.get("via_remote").map(|v| v.as_str()).unwrap_or("").trim().to_string();
        if via.is_empty() {
            return Err("A Drive folder link needs a connected Drive to read it (read-only works). Connect a Drive first, then choose it in “Drive used to read the link”.".to_string());
        }
        extra_flags.push(format!("--drive-root-folder-id={}", id));
        return finish_transfer_args(format!("{}:", via), dest_raw, &mode, dry, checksum, exclude_secrets, transfers, &speed, extra_flags);
    }
    finish_transfer_args(source_raw, dest_raw, &mode, dry, checksum, exclude_secrets, transfers, &speed, extra_flags)
}

fn finish_transfer_args(
    source: String,
    dest: String,
    mode: &str,
    dry: bool,
    checksum: bool,
    exclude_secrets: bool,
    transfers: i64,
    speed: &str,
    extra_flags: Vec<String>,
) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = Vec::new();
    let mut final_dest = dest.clone();
    match mode {
        "copy" => args.push("copy".to_string()),
        "sync" => args.push("sync".to_string()),
        "snapshot" => {
            // Dich/current la ban moi nhat, ban bi ghi de/xoa chuyen vao dich/versions/<thoi gian>.
            args.push("sync".to_string());
            final_dest = join_path(&dest, "current");
        }
        _ => return Err(format!("Invalid mode: {}", mode)),
    }
    args.push(source.clone());
    args.push(final_dest);
    if mode == "snapshot" {
        let backup = join_path(&dest, &format!("versions/{}", now_stamp_vn()));
        args.push(format!("--backup-dir={}", backup));
    }
    if checksum {
        args.push("--checksum".to_string());
    }
    args.push("--server-side-across-configs".to_string());
    args.push(format!("--transfers={}", transfers));
    // Ho so toc do: nhieu file nho can checkers cao, file lon can chunk lon.
    // Chunk lon nhan so luong la RAM dem, nen nhanh nhat giu 128M x 8 luong.
    match speed {
        "fast" => {
            args.push("--checkers=32".to_string());
            args.push("--drive-chunk-size=128M".to_string());
            args.push("--buffer-size=64M".to_string());
            args.push("--multi-thread-streams=8".to_string());
            args.push("--multi-thread-cutoff=256M".to_string());
        }
        "gentle" => {
            args.push("--checkers=4".to_string());
            args.push("--drive-chunk-size=32M".to_string());
            args.push("--buffer-size=16M".to_string());
        }
        _ => {
            args.push("--checkers=8".to_string());
            args.push("--drive-chunk-size=64M".to_string());
        }
    }
    if is_remote_path(&source) || is_remote_path(&dest) {
        args.push("--fast-list".to_string());
    }
    if exclude_secrets {
        for pat in ["*.key", "*.pem", ".env", "*credential*", "*token*", "*secret*"] {
            args.push("--exclude".to_string());
            args.push(pat.to_string());
        }
    }
    if dry {
        args.push("--dry-run".to_string());
    }
    args.push("--stats=2s".to_string());
    args.push("--stats-one-line".to_string());
    args.push("-v".to_string());
    args.extend(extra_flags);
    Ok(args)
}

fn run_queue(shared: Arc<Shared>, inputs: Vec<Json>) {
    {
        let mut q = shared.queue.lock().unwrap();
        q.running = true;
        q.stop_requested = false;
        q.jobs = inputs
            .iter()
            .map(|j| JobInfo {
                source: j.get("source").map(|v| v.as_str()).unwrap_or("").to_string(),
                dest: j.get("dest").map(|v| v.as_str()).unwrap_or("").to_string(),
                mode: j.get("mode").map(|v| v.as_str()).unwrap_or("copy").to_string(),
                status: "queued".to_string(),
                log_path: String::new(),
                command: String::new(),
                exit_code: None,
            })
            .collect();
    }
    let _ = fs::create_dir_all(&shared.log_dir);
    for idx in 0..inputs.len() {
        if shared.queue.lock().unwrap().stop_requested {
            let mut q = shared.queue.lock().unwrap();
            for j in q.jobs.iter_mut().skip(idx) {
                j.status = "stopped".to_string();
            }
            break;
        }
        let log_path = shared
            .log_dir
            .join(format!("job-{}-{}.log", now_stamp_vn(), idx + 1));
        let args = match build_job_args(&inputs[idx]) {
            Ok(a) => a,
            Err(e) => {
                let _ = fs::write(&log_path, format!("CONFIGURATION ERROR: {}\n", e));
                let mut q = shared.queue.lock().unwrap();
                q.jobs[idx].status = "error".to_string();
                q.jobs[idx].log_path = log_path.to_string_lossy().to_string();
                continue;
            }
        };
        let display = format!(
            "{} {}",
            shared.rclone.display(),
            args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ")
        );
        {
            let mut q = shared.queue.lock().unwrap();
            q.jobs[idx].status = "running".to_string();
            q.jobs[idx].log_path = log_path.to_string_lossy().to_string();
            q.jobs[idx].command = display.clone();
        }
        let log_file = match File::create(&log_path) {
            Ok(f) => f,
            Err(e) => {
                let mut q = shared.queue.lock().unwrap();
                q.jobs[idx].status = "error".to_string();
                q.jobs[idx].command = format!("{} | could not create log: {}", display, e);
                continue;
            }
        };
        let _ = writeln!(&log_file, "$ {}", display);
        let log_err = match log_file.try_clone() {
            Ok(f) => f,
            Err(_) => {
                let mut q = shared.queue.lock().unwrap();
                q.jobs[idx].status = "error".to_string();
                continue;
            }
        };
        let child = Command::new(&shared.rclone)
            .args(&args)
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err))
            .spawn();
        let child = match child {
            Ok(c) => c,
            Err(e) => {
                let _ = fs::write(&log_path, format!("Could not run the transfer engine: {}\n", e));
                let mut q = shared.queue.lock().unwrap();
                q.jobs[idx].status = "error".to_string();
                continue;
            }
        };
        *shared.child.lock().unwrap() = Some(child);
        let exit_code: Option<i32>;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let mut guard = shared.child.lock().unwrap();
            match guard.as_mut().map(|c| c.try_wait()) {
                Some(Ok(Some(status))) => {
                    exit_code = status.code();
                    *guard = None;
                    break;
                }
                Some(Ok(None)) => {}
                Some(Err(_)) => {
                    exit_code = None;
                    *guard = None;
                    break;
                }
                None => {
                    exit_code = None;
                    break;
                }
            }
        }
        let stopped = shared.queue.lock().unwrap().stop_requested;
        let mut q = shared.queue.lock().unwrap();
        q.jobs[idx].exit_code = exit_code;
        q.jobs[idx].status = if stopped && exit_code != Some(0) {
            "stopped".to_string()
        } else if exit_code == Some(0) {
            "done".to_string()
        } else {
            "error".to_string()
        };
    }
    let mut q = shared.queue.lock().unwrap();
    q.running = false;
}

// ---------- Soi dung luong ----------
fn dir_size(path: &Path) -> (u64, u64) {
    let mut bytes: u64 = 0;
    let mut files: u64 = 0;
    let mut stack: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let md = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if md.file_type().is_symlink() {
            continue;
        }
        if md.is_file() {
            bytes += md.len();
            files += 1;
        } else if md.is_dir() {
            if let Ok(rd) = fs::read_dir(&p) {
                for e in rd.flatten() {
                    stack.push(e.path());
                }
            }
        }
    }
    (bytes, files)
}
fn scan_local(path: &str) -> Result<String, String> {
    let root = Path::new(path);
    if !root.exists() {
        return Err(format!("Path not found: {}", path));
    }
    let mut items: Vec<(String, String, u64, u64)> = Vec::new();
    if root.is_file() {
        let (b, f) = dir_size(root);
        items.push((
            root.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            path.to_string(),
            b,
            f,
        ));
    } else {
        let children: Vec<PathBuf> = fs::read_dir(root)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .collect();
        let results: Vec<(String, String, u64, u64)> = std::thread::scope(|scope| {
            let handles: Vec<_> = children
                .iter()
                .map(|child| {
                    scope.spawn(move || {
                        let (b, f) = dir_size(child);
                        (
                            child.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                            child.to_string_lossy().to_string(),
                            b,
                            f,
                        )
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        items = results;
    }
    items.sort_by(|a, b| b.2.cmp(&a.2));
    let total: u64 = items.iter().map(|i| i.2).sum();
    let total_files: u64 = items.iter().map(|i| i.3).sum();
    items.truncate(40);
    Ok(items_json(total, total_files, &items, ""))
}
fn items_json(total: u64, total_files: u64, items: &[(String, String, u64, u64)], about: &str) -> String {
    let arr: Vec<String> = items
        .iter()
        .map(|(name, path, bytes, files)| {
            format!(
                "{{\"name\":{},\"path\":{},\"bytes\":{},\"files\":{}}}",
                js(name),
                js(path),
                bytes,
                files
            )
        })
        .collect();
    format!(
        "{{\"ok\":true,\"total_bytes\":{},\"total_files\":{},\"about\":{},\"items\":[{}]}}",
        total,
        total_files,
        js(about),
        arr.join(",")
    )
}
fn scan_remote(shared: &Shared, path: &str) -> Result<String, String> {
    let size_text = run_capture(&shared.rclone, &["size", "--json", path])?;
    let size_json = parse_json(size_text.trim());
    let total = size_json.get("bytes").map(|v| v.as_f64() as u64).unwrap_or(0);
    let count = size_json.get("count").map(|v| v.as_f64() as u64).unwrap_or(0);
    let about = run_capture(&shared.rclone, &["about", path]).unwrap_or_default();
    let mut items: Vec<(String, String, u64, u64)> = Vec::new();
    if let Ok(dirs) = run_capture(&shared.rclone, &["lsf", path, "--dirs-only"]) {
        for dir in dirs.lines().map(|l| l.trim().trim_end_matches('/')).filter(|l| !l.is_empty()).take(25) {
            let child = join_path(path, dir);
            if let Ok(t) = run_capture(&shared.rclone, &["size", "--json", &child]) {
                let j = parse_json(t.trim());
                items.push((
                    dir.to_string(),
                    child,
                    j.get("bytes").map(|v| v.as_f64() as u64).unwrap_or(0),
                    j.get("count").map(|v| v.as_f64() as u64).unwrap_or(0),
                ));
            }
        }
    }
    items.sort_by(|a, b| b.2.cmp(&a.2));
    Ok(items_json(total, count, &items, about.trim()))
}

// ---------- Phan mem da cai (Windows registry) ----------
#[derive(Clone, Debug, PartialEq)]
struct SoftItem {
    name: String,
    publisher: String,
    bytes: u64,
    date: String,
}
fn parse_reg_uninstall(text: &str) -> Vec<SoftItem> {
    let mut items = Vec::new();
    let mut name = String::new();
    let mut publisher = String::new();
    let mut bytes: u64 = 0;
    let mut date = String::new();
    let flush = |name: &mut String, publisher: &mut String, bytes: &mut u64, date: &mut String, items: &mut Vec<SoftItem>| {
        if !name.trim().is_empty() {
            items.push(SoftItem {
                name: name.trim().to_string(),
                publisher: publisher.trim().to_string(),
                bytes: *bytes,
                date: date.trim().to_string(),
            });
        }
        name.clear();
        publisher.clear();
        *bytes = 0;
        date.clear();
    };
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("HKEY_") {
            flush(&mut name, &mut publisher, &mut bytes, &mut date, &mut items);
            continue;
        }
        // Dong Registry: "DisplayName    REG_SZ    Gia tri co khoang trang".
        let key = t.split_whitespace().next().unwrap_or("");
        let rest = t[key.len()..].trim_start();
        let typ = rest.split_whitespace().next().unwrap_or("");
        let value = rest[typ.len()..].trim();
        match key {
            "DisplayName" => name = value.to_string(),
            "Publisher" => publisher = value.to_string(),
            "InstallDate" => date = value.to_string(),
            "EstimatedSize" => {
                let kb = if let Some(hex) = value.strip_prefix("0x") {
                    u64::from_str_radix(hex.trim(), 16).unwrap_or(0)
                } else {
                    value.parse::<u64>().unwrap_or(0)
                };
                bytes = kb * 1024;
            }
            _ => {}
        }
    }
    flush(&mut name, &mut publisher, &mut bytes, &mut date, &mut items);
    items
}
fn list_software() -> String {
    if !cfg!(windows) {
        return "{\"ok\":true,\"note\":\"The Software tab reads the Registry on Windows only.\",\"items\":[]}".to_string();
    }
    let mut all: Vec<SoftItem> = Vec::new();
    for key in [
        "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        "HKLM\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
        "HKCU\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
    ] {
        if let Ok(out) = Command::new("reg").args(["query", key, "/s"]).output() {
            let text = String::from_utf8_lossy(&out.stdout);
            all.extend(parse_reg_uninstall(&text));
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    all.retain(|i| seen.insert(format!("{}|{}", i.name.to_lowercase(), i.bytes)));
    all.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    let total: u64 = all.iter().map(|i| i.bytes).sum();
    let arr: Vec<String> = all
        .iter()
        .map(|i| {
            format!(
                "{{\"name\":{},\"publisher\":{},\"bytes\":{},\"date\":{}}}",
                js(&i.name),
                js(&i.publisher),
                i.bytes,
                js(&i.date)
            )
        })
        .collect();
    format!(
        "{{\"ok\":true,\"note\":\"Sizes are the EstimatedSize declared by each installer and can differ from reality.\",\"total_bytes\":{},\"items\":[{}]}}",
        total,
        arr.join(",")
    )
}

// ---------- API ----------
fn status_json(shared: &Shared) -> String {
    let version = run_capture(&shared.rclone, &["version"])
        .map(|t| t.lines().next().unwrap_or("").trim().to_string())
        .unwrap_or_else(|e| format!("Transfer engine not found: {}", e));
    let remotes = list_remotes(&shared.rclone);
    let config = run_capture(&shared.rclone, &["config", "file"])
        .map(|t| t.lines().last().unwrap_or("").trim().to_string())
        .unwrap_or_default();
    format!(
        "{{\"ok\":true,\"version\":{},\"rclone\":{},\"rclone_path\":{},\"config_path\":{},\"os\":{},\"remotes\":[{}]}}",
        js(VERSION),
        js(&version),
        js(&shared.rclone.to_string_lossy()),
        js(&config),
        js(std::env::consts::OS),
        remotes.iter().map(|r| js(r)).collect::<Vec<_>>().join(",")
    )
}
fn jobs_json(shared: &Shared) -> String {
    let (running, jobs) = {
        let q = shared.queue.lock().unwrap();
        (q.running, q.jobs.clone())
    };
    let arr: Vec<String> = jobs
        .iter()
        .map(|j| {
            let log = if j.log_path.is_empty() {
                String::new()
            } else {
                fs::read_to_string(&j.log_path).unwrap_or_default()
            };
            let tail: String = {
                let clean = log.replace('\r', "\n");
                let lines: Vec<&str> = clean.lines().filter(|l| !l.trim().is_empty()).collect();
                let start = lines.len().saturating_sub(60);
                lines[start..].join("\n")
            };
            format!(
                "{{\"source\":{},\"dest\":{},\"mode\":{},\"status\":{},\"command\":{},\"exit_code\":{},\"log\":{}}}",
                js(&j.source),
                js(&j.dest),
                js(&j.mode),
                js(&j.status),
                js(&j.command),
                j.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "null".to_string()),
                js(&tail)
            )
        })
        .collect();
    format!("{{\"ok\":true,\"running\":{},\"jobs\":[{}]}}", running, arr.join(","))
}
fn connect_drive(shared: &Shared, body: &Json) -> Result<String, String> {
    let name = body.get("name").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let readonly = body.get("readonly").map(|v| v.as_bool()).unwrap_or(false);
    if name.is_empty()
        || name.len() > 40
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("Drive names may only contain plain letters, digits, hyphens or underscores. Example: drive-main, drive-backup.".to_string());
    }
    if list_remotes(&shared.rclone).iter().any(|r| r.eq_ignore_ascii_case(&name)) {
        return Err(format!("A Drive named “{}” already exists. Choose another name.", name));
    }
    let scope = if readonly { "scope=drive.readonly" } else { "scope=drive" };
    let rclone_disp = shared.rclone.to_string_lossy().to_string();
    if cfg!(windows) {
        let bat = std::env::temp_dir().join(format!("adam-drivika-connect-{}.bat", name));
        let content = format!(
            "@echo off\r\nchcp 65001 >nul\r\necho Dang ket noi Google Drive: {}\r\necho Trinh duyet se mo trang dang nhap Google. Man hinh hien ten rclone la dung, vi day la loi ma nguon mo.\r\necho.\r\n\"{}\" config create {} drive {}\r\necho.\r\necho Xong thi dong cua so nay, quay lai Adam Drivika va bam Tai lai trang.\r\npause\r\n",
            name, rclone_disp, name, scope
        );
        fs::write(&bat, content).map_err(|e| e.to_string())?;
        Command::new("cmd")
            .args(["/c", "start", "", &bat.to_string_lossy()])
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "{{\"ok\":true,\"message\":{}}}",
            js("Connection window opened. Sign in to Google in your browser, then come back and reload this page.")
        ))
    } else {
        // Linux: thu mo terminal, khong duoc thi tra lenh de chay tay.
        let cmdline = format!("{} config create {} drive {}", quote_arg(&rclone_disp), name, scope);
        for term in ["xterm", "gnome-terminal", "konsole"] {
            let spawned = if term == "gnome-terminal" {
                Command::new(term).args(["--", "bash", "-lc", &format!("{}; read -p 'Nhan Enter de dong' _", cmdline)]).spawn()
            } else {
                Command::new(term).args(["-e", "bash", "-lc", &format!("{}; read -p 'Nhan Enter de dong' _", cmdline)]).spawn()
            };
            if spawned.is_ok() {
                return Ok(format!(
                    "{{\"ok\":true,\"message\":{}}}",
                    js("Connection window opened. Sign in to Google in your browser, then come back and reload this page.")
                ));
            }
        }
        Ok(format!(
            "{{\"ok\":true,\"message\":{}}}",
            js(&format!("Run this command in a terminal: {}", cmdline))
        ))
    }
}

fn connect_telegram(shared: &Shared, body: &Json) -> Result<String, String> {
    let name = body.get("name").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let api_id = body.get("api_id").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let api_hash = body.get("api_hash").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("Telegram store names may only contain plain letters, digits, hyphens or underscores. Example: telegram-spare.".to_string());
    }
    if api_id.is_empty() || !api_id.chars().all(|c| c.is_ascii_digit()) || api_hash.len() < 16 || !api_hash.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("An API ID (numeric) and API hash are required, from my.telegram.org/apps using the Telegram account that will be the spare store.".to_string());
    }
    if list_remotes(&shared.rclone).iter().any(|r| r.eq_ignore_ascii_case(&name)) {
        return Err(format!("A store named “{}” already exists. Choose another name.", name));
    }
    let rclone_disp = shared.rclone.to_string_lossy().to_string();
    if cfg!(windows) {
        let bat = std::env::temp_dir().join(format!("adam-connect-telegram-{}.bat", name));
        let content = format!("@echo off\r\nchcp 65001 >nul\r\necho Ket noi Telegram lam kho phu: {}\r\necho Nhap so dien thoai dang +84..., ma Telegram gui ve, va mat khau 2 lop neu co.\r\necho.\r\n\"{}\" config create {} telegram api_id={} api_hash={}\r\necho.\r\necho Xong thi dong cua so nay, quay lai ung dung va bam Tai lai trang.\r\npause\r\n", name, rclone_disp, name, api_id, api_hash);
        fs::write(&bat, content).map_err(|e| e.to_string())?;
        Command::new("cmd").args(["/c", "start", "", &bat.to_string_lossy()]).spawn().map_err(|e| e.to_string())?;
        Ok(format!("{{\"ok\":true,\"message\":{}}}", js("Telegram connection window opened. Enter your phone number in international format, the code Telegram sends you, and your two-step password if you have one. Then come back and reload this page.")))
    } else {
        let cmdline = format!("{} config create {} telegram api_id={} api_hash={}", quote_arg(&rclone_disp), name, api_id, api_hash);
        for term in ["xterm", "gnome-terminal", "konsole"] {
            let spawned = if term == "gnome-terminal" {
                Command::new(term).args(["--", "bash", "-lc", &format!("{}; read -p 'Nhan Enter de dong' _", cmdline)]).spawn()
            } else {
                Command::new(term).args(["-e", "bash", "-lc", &format!("{}; read -p 'Nhan Enter de dong' _", cmdline)]).spawn()
            };
            if spawned.is_ok() {
                return Ok(format!("{{\"ok\":true,\"message\":{}}}", js("Telegram connection window opened. Enter your phone number in international format, the code Telegram sends you, and your two-step password if you have one.")));
            }
        }
        Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&format!("Run this command in a terminal: {}", cmdline))))
    }
}
fn open_local_path(body: &Json) -> Result<String, String> {
    let path = body.get("path").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    if path.is_empty() || is_remote_path(&path) || !Path::new(&path).exists() {
        return Err("Only existing files and folders on this computer can be opened.".to_string());
    }
    let result = if cfg!(windows) {
        Command::new("explorer").arg(&path).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(&path).spawn()
    } else {
        Command::new("xdg-open").arg(&path).spawn()
    };
    result.map_err(|e| e.to_string())?;
    Ok("{\"ok\":true}".to_string())
}
fn power_action(body: &Json) -> Result<String, String> {
    let action = body.get("action").map(|v| v.as_str()).unwrap_or("");
    let result = if cfg!(windows) {
        match action {
            "shutdown" => Command::new("shutdown")
                .args(["/s", "/t", "5", "/c", "Adam Drivika: da chuyen file xong"])
                .spawn(),
            "sleep" => Command::new("rundll32")
                .arg("powrprof.dll,SetSuspendState")
                .args(["0", "1", "0"])
                .spawn(),
            _ => return Err("Invalid power action.".to_string()),
        }
    } else {
        match action {
            "shutdown" => Command::new("systemctl").arg("poweroff").spawn(),
            "sleep" => Command::new("systemctl").arg("suspend").spawn(),
            _ => return Err("Invalid power action.".to_string()),
        }
    };
    result.map_err(|e| e.to_string())?;
    Ok("{\"ok\":true}".to_string())
}


// Local drive capacity for the This PC view. Windows: Win32_LogicalDisk via
// PowerShell (size, free space, volume label). Linux/macOS: df -kP per path.
// Anything that cannot be measured is reported as -1, never invented.
fn local_capacity_rows() -> Vec<String> {
    let mut rows = Vec::new();
    if cfg!(windows) {
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command",
                "Get-CimInstance Win32_LogicalDisk | ForEach-Object { \"$($_.DeviceID)|$($_.VolumeName)|$($_.Size)|$($_.FreeSpace)\" }"])
            .output();
        if let Ok(out) = out {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let parts: Vec<&str> = line.trim().split('|').collect();
                if parts.len() != 4 || parts[0].is_empty() { continue; }
                let total: f64 = parts[2].parse().unwrap_or(-1.0);
                let free: f64 = parts[3].parse().unwrap_or(-1.0);
                let used = if total > 0.0 && free >= 0.0 { total - free } else { -1.0 };
                rows.push(format!(
                    "{{\"name\":{},\"path\":{},\"label\":{},\"total\":{},\"used\":{},\"free\":{}}}",
                    js(parts[0]), js(&format!("{}\\", parts[0])), js(parts[1]), total, used, free
                ));
            }
        }
        if rows.is_empty() {
            for d in local_drives() {
                rows.push(format!(
                    "{{\"name\":{},\"path\":{},\"label\":\"\",\"total\":-1,\"used\":-1,\"free\":-1}}",
                    js(d.trim_end_matches('\\')), js(&d)
                ));
            }
        }
    } else {
        for d in local_drives() {
            let (mut total, mut free) = (-1.0f64, -1.0f64);
            if let Ok(out) = Command::new("df").args(["-kP", &d]).output() {
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                if let Some(line) = text.lines().nth(1) {
                    let cols: Vec<&str> = line.split_whitespace().collect();
                    if cols.len() >= 4 {
                        total = cols[1].parse::<f64>().map(|v| v * 1024.0).unwrap_or(-1.0);
                        free = cols[3].parse::<f64>().map(|v| v * 1024.0).unwrap_or(-1.0);
                    }
                }
            }
            let used = if total > 0.0 && free >= 0.0 { total - free } else { -1.0 };
            let name = if d == "/" { "System (/)".to_string() } else { d.clone() };
            rows.push(format!(
                "{{\"name\":{},\"path\":{},\"label\":\"\",\"total\":{},\"used\":{},\"free\":{}}}",
                js(&name), js(&d), total, used, free
            ));
        }
    }
    rows
}
fn capacity_json(shared: &Arc<Shared>) -> Result<String, String> {
    // Tong quan dung luong tung kho: hoi chinh nha cung cap qua about --json.
    // Kho khong bao tong (vd Telegram) ghi unknown, khong cong vao tong.
    let mut rows = Vec::new();
    let (mut total, mut used, mut free) = (0f64, 0f64, 0f64);
    for r in list_remotes(&shared.rclone) {
        let out = run_capture(&shared.rclone, &["about", &format!("{}:", r), "--json"]).unwrap_or_default();
        let j = parse_json(&out);
        let get = |k: &str| j.get(k).map(|v| v.as_f64()).unwrap_or(-1.0);
        let (t, u, f) = (get("total"), get("used"), get("free"));
        if t > 0.0 { total += t; }
        if u > 0.0 { used += u; }
        if f > 0.0 { free += f; }
        rows.push(format!(
            "{{\"name\":{},\"total\":{},\"used\":{},\"free\":{},\"trashed\":{}}}",
            js(&r), t, u, f, get("trashed")
        ));
    }
    Ok(format!(
        "{{\"ok\":true,\"total\":{},\"used\":{},\"free\":{},\"stores\":[{}],\"local\":[{}]}}",
        total, used, free, rows.join(","), local_capacity_rows().join(",")
    ))
}

fn handle_api(shared: &Arc<Shared>, method: &str, path: &str, body_text: &str) -> (u16, String) {
    let body = if body_text.trim().is_empty() { Json::Null } else { parse_json(body_text) };
    let result: Result<String, String> = match (method, path) {
        ("GET", "/api/status") => Ok(status_json(shared)),
        ("GET", "/api/capacity") => capacity_json(shared),
        ("GET", "/api/jobs") => Ok(jobs_json(shared)),
        ("GET", "/api/software") => Ok(list_software()),
        ("GET", "/api/agent-info") => Ok(agent_info_json(shared)),
        ("GET", "/api/explore/sources") => Ok(explore_sources_json(shared)),
        ("POST", "/api/explore/list") => {
            explore_list(shared, body.get("path").map(|v| v.as_str()).unwrap_or(""))
        }
        ("POST", "/api/explore/virtual") => create_virtual_drive(shared, &body),
        ("POST", "/api/mount") => mount_virtual(shared, &body),
        ("POST", "/api/mount/stop") => unmount_virtual(shared),
        ("POST", "/api/explore/copy") => explore_copy_move(shared, &body, false),
        ("POST", "/api/explore/move") => explore_copy_move(shared, &body, true),
        ("POST", "/api/connect") => connect_drive(shared, &body),
        ("POST", "/api/connect-telegram") => connect_telegram(shared, &body),
        ("POST", "/api/open") => open_local_path(&body),
        ("POST", "/api/power") => power_action(&body),
        ("POST", "/api/scan") => {
            let p = body.get("path").map(|v| v.as_str()).unwrap_or("").trim().to_string();
            if p.is_empty() {
                Err("Enter a local path or remote:path, for example C:\\Users or drive-main:Folder.".to_string())
            } else if is_remote_path(&p) {
                scan_remote(shared, &p)
            } else {
                scan_local(&p)
            }
        }
        ("POST", "/api/jobs") => {
            let jobs = body.get("jobs").map(|v| v.as_arr()).unwrap_or_default();
            if jobs.is_empty() {
                Err("The queue is empty.".to_string())
            } else if shared.queue.lock().unwrap().running {
                Err("A queue is already running. Wait for it to finish or press Stop.".to_string())
            } else {
                let shared2 = shared.clone();
                std::thread::spawn(move || run_queue(shared2, jobs));
                Ok("{\"ok\":true,\"message\":\"Queue started.\"}".to_string())
            }
        }
        ("GET", "/api/backup/profiles") => Ok(backup_profiles_json(shared)),
        ("POST", "/api/backup/profiles") => save_backup_profile(shared, &body),
        ("POST", "/api/backup/delete") => delete_backup_profile(shared, &body),
        ("POST", "/api/backup/run") => run_backup_now(shared, &body),
        ("POST", "/api/backup/verify") => verify_backup(shared, &body),
        ("POST", "/api/jobs/stop") => {
            shared.queue.lock().unwrap().stop_requested = true;
            if let Some(child) = shared.child.lock().unwrap().as_mut() {
                let _ = child.kill();
            }
            Ok("{\"ok\":true,\"message\":\"Stop requested.\"}".to_string())
        }
        _ => Err(format!("No such API: {} {}", method, path)),
    };
    match result {
        Ok(text) => (200, text),
        Err(e) => (400, format!("{{\"ok\":false,\"error\":{}}}", js(&e))),
    }
}

fn handle_conn(shared: Arc<Shared>, stream: TcpStream) {
    let peer_loopback = stream.peer_addr().map(|a| a.ip().is_loopback()).unwrap_or(false);
    let mut reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(_) => return,
    };
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let raw_path = parts.next().unwrap_or("/").to_string();
    let path = raw_path.split('?').next().unwrap_or("/").to_string();
    let mut content_length: usize = 0;
    let mut token_ok = false;
    let mut agent_token_ok = false;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return,
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let lower = line.to_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        }
        if let Some(v) = lower.strip_prefix("x-adam-token:") {
            token_ok = v.trim() == shared.token.to_lowercase();
        }
        if let Some(v) = lower.strip_prefix("x-agent-token:") {
            agent_token_ok = v.trim() == shared.agent_token.to_lowercase();
        }
        if let Some(v) = lower.strip_prefix("authorization:") {
            if let Some(bearer) = v.trim().strip_prefix("bearer ") {
                agent_token_ok = bearer.trim() == shared.agent_token.to_lowercase();
            }
        }
    }
    let mut body = vec![0u8; content_length.min(2_000_000)];
    if !body.is_empty() {
        let _ = reader.read_exact(&mut body);
    }
    let body_text = String::from_utf8_lossy(&body).to_string();
    if path == "/api/explore/preview" || path == "/api/explore/download" || path == "/api/explore/thumb" {
        let query = raw_path.split('?').nth(1).unwrap_or("");
        let mut q_path = String::new();
        let mut q_token = String::new();
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "path" => q_path = url_decode(v),
                    "token" => q_token = url_decode(v),
                    _ => {}
                }
            }
        }
        if !(token_ok || q_token == shared.token) || q_path.trim().is_empty() {
            let mut s = stream;
            let payload = "{\"ok\":false,\"error\":\"Thieu ma phien hoac duong dan.\"}";
            let _ = write!(s, "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload);
            return;
        }
        if path.ends_with("thumb") { stream_thumb(&shared, &stream, q_path.trim()); } else { stream_preview(&shared, &stream, q_path.trim(), path.ends_with("download")); }
        return;
    }
    let (status, content_type, payload) = if !peer_loopback && !path.starts_with("/agent/") {
        (403, "application/json; charset=utf-8", "{\"ok\":false,\"error\":\"The interface only opens from this computer. External agents use the Agent API at /agent/tool with an X-Agent-Token.\"}".to_string())
    } else if path == "/" {
        (200, "text/html; charset=utf-8", INDEX_HTML.replace("__TOKEN__", &shared.token).replace("__VERSION__", VERSION))
    } else if path.starts_with("/agent/") {
        if !agent_token_ok {
            (403, "application/json; charset=utf-8", "{\"ok\":false,\"error\":\"Missing or wrong X-Agent-Token. The token is in agent-token.txt next to the app.\"}".to_string())
        } else if method == "GET" && path == "/agent/status" {
            match agent_tool(&shared, "ats_status", &Json::Obj(Vec::new())) {
                Ok(text) => (200, "application/json; charset=utf-8", text),
                Err(e) => (400, "application/json; charset=utf-8", format!("{{\"ok\":false,\"error\":{}}}", js(&e))),
            }
        } else if method == "GET" && path == "/agent/tools" {
            (200, "application/json; charset=utf-8", format!("{{\"ok\":true,\"tools\":{}}}", agent_tools_list_json()))
        } else if method == "POST" && path == "/agent/tool" {
            let body = parse_json(&body_text);
            let tool = body.get("tool").map(|v| v.as_str()).unwrap_or("").to_string();
            let arguments = body.get("arguments").cloned().unwrap_or(Json::Obj(Vec::new()));
            match agent_tool(&shared, &tool, &arguments) {
                Ok(text) => (200, "application/json; charset=utf-8", text),
                Err(e) => (400, "application/json; charset=utf-8", format!("{{\"ok\":false,\"error\":{}}}", js(&e))),
            }
        } else {
            (404, "application/json; charset=utf-8", "{\"ok\":false,\"error\":\"Agent API: GET /agent/status, GET /agent/tools, POST /agent/tool\"}".to_string())
        }
    } else if path.starts_with("/api/") {
        if !token_ok {
            (403, "application/json; charset=utf-8", "{\"ok\":false,\"error\":\"Missing session token. Reopen the page from the app window.\"}".to_string())
        } else {
            let (s, text) = handle_api(&shared, &method, &path, &body_text);
            (s, "application/json; charset=utf-8", text)
        }
    } else {
        (404, "text/plain; charset=utf-8", "Not found".to_string())
    };
    let status_text = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        _ => "Not Found",
    };
    let mut stream = stream;
    let response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
        status,
        status_text,
        content_type,
        payload.len(),
        payload
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn make_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut x = nanos ^ ((std::process::id() as u128) << 64) ^ 0x9e3779b97f4a7c15u128;
    // xorshift don gian, du cho ma phien local.
    let mut out = String::new();
    for _ in 0..4 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{:016x}", x as u64));
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let no_browser = args.iter().any(|a| a == "--no-browser")
        || std::env::var("ADAM_NO_BROWSER").map(|v| v == "1").unwrap_or(false);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let (policy_path, agent_token_path, agent_token) = ensure_agent_files(&exe_dir);
    let shared = Arc::new(Shared {
        queue: Mutex::new(QueueState {
            running: false,
            stop_requested: false,
            jobs: Vec::new(),
        }),
        child: Mutex::new(None),
        token: make_token(),
        rclone: rclone_path(),
        log_dir: exe_dir.join("logs"),
        policy_path,
        agent_token_path,
        agent_token,
        mount_child: Mutex::new(None),
        mount_info: Mutex::new(String::new()),
        backup_path: exe_dir.join("backup-profiles.json"),
    });
    if args.iter().any(|a| a == "mcp") {
        run_mcp(shared);
        return;
    }
    if args.iter().any(|a| a == "policy") {
        println!("{}", agent_info_json(&shared));
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h" || a == "help") {
        println!("Adam Drivika {}", VERSION);
        println!("  (no arguments)   Open the local web interface");
        println!("  mcp              Run the MCP server over stdio for agents");
        println!("  policy           Print the agent policy and token file path");
        println!("  --no-browser     Open the interface without launching a browser");
        return;
    }
    let base_port: u16 = std::env::var("ADAM_TRANSFER_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    // Mac dinh chi nghe may nay. ADAM_BIND=0.0.0.0 de agent ngoai qua VPN rieng
    // (Tailscale) goi Agent API; giao dien van chi mo cho ket noi tu chinh may nay.
    let bind_addr = std::env::var("ADAM_BIND").unwrap_or_else(|_| "127.0.0.1".to_string());
    let mut listener: Option<TcpListener> = None;
    let mut port = base_port;
    for p in base_port..base_port.saturating_add(20) {
        match TcpListener::bind((bind_addr.as_str(), p)) {
            Ok(l) => {
                listener = Some(l);
                port = p;
                break;
            }
            Err(_) => continue,
        }
    }
    let listener = match listener {
        Some(l) => l,
        None => {
            eprintln!("Could not open a local port in {}-{}.", base_port, base_port + 19);
            std::process::exit(1);
        }
    };
    let url = format!("http://127.0.0.1:{}/", port);
    println!("Adam Drivika {}", VERSION);
    println!("Interface: {}", url);
    println!("rclone: {}", shared.rclone.display());
    println!("Agent API: POST {}/agent/tool (header X-Agent-Token, token in {})", url.trim_end_matches('/'), shared.agent_token_path.display());
    println!("MCP for agents: run this file with the mcp argument. Policy: {}", shared.policy_path.display());
    if bind_addr != "127.0.0.1" {
        println!("WARNING: listening on {} for external agents over your private VPN. Use only inside your Tailscale/VPN network; never expose this port to the Internet. The interface still opens only from this computer, and external agents can only call the Agent API with a token, limited by policy.", bind_addr);
    }
    println!("Keep this window open while transfers run. Closing it stops the app.");
    if !no_browser {
        if cfg!(windows) {
            let _ = Command::new("cmd").args(["/c", "start", "", &url]).spawn();
        } else if cfg!(target_os = "macos") {
            let _ = Command::new("open").arg(&url).spawn();
        } else {
            let _ = Command::new("xdg-open").arg(&url).spawn();
        }
    }
    {
        let shared_sched = shared.clone();
        std::thread::spawn(move || backup_scheduler(shared_sched));
    }
    for stream in listener.incoming() {
        if let Ok(s) = stream {
            let shared2 = shared.clone();
            std::thread::spawn(move || handle_conn(shared2, s));
        }
    }
}



fn explore_copy_move(shared: &Shared, body: &Json, is_move: bool) -> Result<String, String> {
    // Sao chep / cat dan nhu Explorer: nguon la file hoac thu muc,
    // dich la thu muc dang mo. Trung ten thi bao de giao dien hoi ghi de.
    let source = body.get("source").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let dest_dir = body.get("dest_dir").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let is_dir = body.get("is_dir").map(|v| v.as_bool()).unwrap_or(false);
    let overwrite = body.get("overwrite").map(|v| v.as_bool()).unwrap_or(false);
    if source.is_empty() || dest_dir.is_empty() {
        return Err("Source or destination folder is missing.".to_string());
    }
    let name = source.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string();
    if name.is_empty() || name.ends_with(':') {
        return Err("A drive root cannot be copied.".to_string());
    }
    let sep = if is_remote_path(&dest_dir) || dest_dir.contains('/') { "/" } else { "\\" };
    let target = format!("{}{}{}", dest_dir.trim_end_matches(['/', '\\']), sep, name);
    if target.eq_ignore_ascii_case(&source) {
        return Err("Destination equals the source; blocked.".to_string());
    }
    if is_dir && target.to_lowercase().starts_with(&format!("{}{}", source.trim_end_matches(['/', '\\']).to_lowercase(), sep)) {
        return Err("A folder cannot be pasted into itself.".to_string());
    }
    // Kiem tra trung ten bang lsjson cua dich.
    let exists = run_capture(&shared.rclone, &["lsjson", &target]).map(|t| t.trim() != "null" && !t.trim().is_empty()).unwrap_or(false);
    if exists && !overwrite {
        return Err(format!("EXISTS:{}", name));
    }
    let cmd = if is_move {
        if is_dir { "moveto" } else { "moveto" }
    } else if is_dir { "copy" } else { "copyto" };
    let mut args: Vec<&str> = vec![cmd, &source, &target];
    if is_dir && !is_move {
        // copy thu muc: rclone copy nguon dich (dich la thu muc con da ghep ten)
    }
    args.push("--checksum");
    run_capture(&shared.rclone, &args)?;
    Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&format!("{} “{}” into {} successfully.", if is_move { "Moved" } else { "Copied" }, name, dest_dir))))
}

// ---------- Backup tu dong 2 Drive + kiem khoi phuc (v0.5) ----------
// Ho so luu o backup-profiles.json canh exe. Ung dung phai dang chay thi
// lich moi chay; moi ho so chay 1 lan/ngay vao gio da dat (gio Viet Nam),
// snapshot Drive chinh (nen ket noi chi-doc) sang Drive backup khac tai khoan.
// Kiem khoi phuc: doi chieu nguon voi ban current + tai thu 1 file mau ve may.
fn backup_profiles(shared: &Shared) -> Vec<Json> {
    let text = fs::read_to_string(&shared.backup_path).unwrap_or_default();
    if text.trim().is_empty() { return Vec::new(); }
    parse_json(&text).as_arr()
}
fn backup_save_all(shared: &Shared, profiles: &[Json]) -> Result<(), String> {
    let text = json_compact(&Json::Arr(profiles.to_vec()));
    fs::write(&shared.backup_path, text).map_err(|e| format!("Could not write backup profiles: {}", e))
}
fn backup_profiles_json(shared: &Shared) -> String {
    format!("{{\"ok\":true,\"profiles\":{}}}", json_compact(&Json::Arr(backup_profiles(shared))))
}
fn profile_field(p: &Json, key: &str) -> String {
    p.get(key).map(|v| v.as_str().to_string()).unwrap_or_default()
}
fn save_backup_profile(shared: &Shared, body: &Json) -> Result<String, String> {
    let name = profile_field(body, "name").trim().to_string();
    let source = profile_field(body, "source").trim().to_string();
    let dest = profile_field(body, "dest").trim().to_string();
    if name.is_empty() || source.is_empty() || dest.is_empty() {
        return Err("Fill in the profile name, source Drive and backup Drive folder.".to_string());
    }
    if dest_is_root(&dest) {
        return Err("Blocked: the backup folder cannot be a Drive root. Example: drive-backup:MyBackup.".to_string());
    }
    let hour = body.get("hour").map(|v| v.as_f64() as i64).unwrap_or(2).clamp(0, 23);
    let minute = body.get("minute").map(|v| v.as_f64() as i64).unwrap_or(7).clamp(0, 59);
    let mut profiles = backup_profiles(shared);
    let old = profiles.iter().find(|p| profile_field(p, "name") == name).cloned();
    let keep = |key: &str| old.as_ref().map(|p| profile_field(p, key)).unwrap_or_default();
    let profile = Json::Obj(vec![
        ("name".into(), Json::Str(name.clone())),
        ("source".into(), Json::Str(source)),
        ("dest".into(), Json::Str(dest)),
        ("dest2".into(), Json::Str(profile_field(body, "dest2").trim().to_string())),
        ("hour".into(), Json::Num(hour as f64)),
        ("minute".into(), Json::Num(minute as f64)),
        ("enabled".into(), Json::Bool(body.get("enabled").map(|v| v.as_bool()).unwrap_or(true))),
        ("freq".into(), Json::Str({ let f = profile_field(body, "freq"); if ["daily","weekly","monthly"].contains(&f.as_str()) { f } else { "daily".to_string() } })),
        ("weekday".into(), Json::Num(body.get("weekday").map(|v| v.as_f64()).unwrap_or(1.0).clamp(0.0, 6.0))),
        ("day_of_month".into(), Json::Num(body.get("day_of_month").map(|v| v.as_f64()).unwrap_or(1.0).clamp(1.0, 28.0))),
        ("mode".into(), Json::Str({ let f = profile_field(body, "mode"); if ["snapshot","clone","copy"].contains(&f.as_str()) { f } else { "snapshot".to_string() } })),
        ("via_remote".into(), Json::Str(profile_field(body, "via_remote").trim().to_string())),
        ("last_run".into(), Json::Str(keep("last_run"))),
        ("last_result".into(), Json::Str(keep("last_result"))),
        ("last_verify".into(), Json::Str(keep("last_verify"))),
        ("verify_result".into(), Json::Str(keep("verify_result"))),
    ]);
    profiles.retain(|p| profile_field(p, "name") != name);
    profiles.push(profile);
    backup_save_all(shared, &profiles)?;
    Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&format!("Backup profile “{}” saved; it runs at {:02}:{:02} Vietnam time (UTC+7) on the chosen schedule while the app is open.", name, hour, minute))))
}
fn delete_backup_profile(shared: &Shared, body: &Json) -> Result<String, String> {
    let name = profile_field(body, "name");
    let mut profiles = backup_profiles(shared);
    profiles.retain(|p| profile_field(p, "name") != name);
    backup_save_all(shared, &profiles)?;
    Ok("{\"ok\":true,\"message\":\"Backup profile deleted. Backed-up data was not touched.\"}".to_string())
}
fn find_profile(shared: &Shared, body: &Json) -> Result<Json, String> {
    let name = profile_field(body, "name");
    backup_profiles(shared).into_iter().find(|p| profile_field(p, "name") == name)
        .ok_or_else(|| "Backup profile not found.".to_string())
}
fn update_profile_fields(shared: &Shared, name: &str, fields: &[(&str, &str)]) {
    let mut profiles = backup_profiles(shared);
    for p in profiles.iter_mut() {
        if profile_field(p, "name") == name {
            if let Json::Obj(m) = p {
                for (k, v) in fields {
                    m.retain(|(key, _)| key != k);
                    m.push((k.to_string(), Json::Str(v.to_string())));
                }
            }
        }
    }
    let _ = backup_save_all(shared, &profiles);
}
fn start_backup_job(shared: &Arc<Shared>, profile: &Json) -> Result<String, String> {
    if shared.queue.lock().unwrap().running {
        return Err("A transfer queue is running; the backup will wait for the next slot.".to_string());
    }
    let mode = { let f = profile_field(profile, "mode"); if f.is_empty() { "snapshot".to_string() } else { f } };
    let job = Json::Obj(vec![
        ("source".into(), Json::Str(profile_field(profile, "source"))),
        ("dest".into(), Json::Str(profile_field(profile, "dest"))),
        ("mode".into(), Json::Str(if mode == "clone" { "sync".to_string() } else { mode.clone() })),
        ("checksum".into(), Json::Bool(true)),
        ("exclude_secrets".into(), Json::Bool(true)),
        ("transfers".into(), Json::Num(4.0)),
        ("via_remote".into(), Json::Str(profile_field(profile, "via_remote"))),
    ]);
    build_job_args(&job)?;
    // Nhan ban kieu RAID: ghi cung du lieu ra noi thu hai, chay noi tiep trong cung hang doi.
    let dest2 = profile_field(profile, "dest2");
    let mut jobs = vec![job];
    if !dest2.trim().is_empty() {
        let job2 = Json::Obj(vec![
            ("source".into(), Json::Str(profile_field(profile, "source"))),
            ("dest".into(), Json::Str(dest2)),
            ("mode".into(), Json::Str(if mode == "clone" { "sync".to_string() } else { mode.clone() })),
            ("checksum".into(), Json::Bool(true)),
            ("exclude_secrets".into(), Json::Bool(true)),
            ("transfers".into(), Json::Num(4.0)),
            ("via_remote".into(), Json::Str(profile_field(profile, "via_remote"))),
        ]);
        build_job_args(&job2)?;
        jobs.push(job2);
    }
    let name = profile_field(profile, "name");
    let stamp = now_stamp_vn();
    update_profile_fields(shared, &name, &[("last_run", &stamp), ("last_result", "running")]);
    let shared2 = shared.clone();
    std::thread::spawn(move || {
        run_queue(shared2.clone(), jobs);
        let result = {
            let q = shared2.queue.lock().unwrap();
            let done = q.jobs.iter().filter(|j| j.status == "done").count();
            if done == q.jobs.len() && !q.jobs.is_empty() {
                if q.jobs.len() > 1 { "succeeded in both locations".to_string() } else { "succeeded".to_string() }
            } else {
                format!("finished {}/{} locations; check the log", done, q.jobs.len())
            }
        };
        update_profile_fields(&shared2, &name, &[("last_result", &result)]);
    });
    Ok(format!("Backup “{}” started at {}.", profile_field(profile, "name"), stamp))
}
fn run_backup_now(shared: &Arc<Shared>, body: &Json) -> Result<String, String> {
    let profile = find_profile(shared, body)?;
    let msg = start_backup_job(shared, &profile)?;
    Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&msg)))
}
fn verify_backup(shared: &Arc<Shared>, body: &Json) -> Result<String, String> {
    let profile = find_profile(shared, body)?;
    let name = profile_field(&profile, "name");
    let source = profile_field(&profile, "source");
    let dest = profile_field(&profile, "dest");
    let mode = profile_field(&profile, "mode");
    let current = if mode == "clone" || mode == "copy" {
        dest.trim_end_matches(['/', '\\']).to_string()
    } else {
        format!("{}/current", dest.trim_end_matches(['/', '\\']))
    };
    // 1) Doi chieu nguon voi ban current (chi mot chieu, kiem hash neu co).
    let check = if source.contains("drive.google.com") {
        Err("source is a Drive link, so direct comparison was skipped".to_string())
    } else {
        run_capture(&shared.rclone, &["check", &source, &current, "--one-way",
        "--exclude", "*.key", "--exclude", "*.pem", "--exclude", ".env",
        "--exclude", "*credential*", "--exclude", "*token*", "--exclude", "*secret*"])
    };
    let check_msg = match &check {
        Ok(_) => "source compared with backup: match".to_string(),
        Err(e) => format!("comparison found differences: {}", e.lines().last().unwrap_or("").trim()),
    };
    // 2) Tai thu 1 file mau tu ban backup ve may, chung minh khoi phuc duoc.
    let listing = run_capture(&shared.rclone, &["lsf", "-R", "--files-only", &current]).unwrap_or_default();
    let sample = listing.lines().next().unwrap_or("").trim().to_string();
    let restore_msg = if sample.is_empty() {
        "no file in the backup yet to test-restore".to_string()
    } else {
        let dir = shared.log_dir.join("restore-test").join(now_stamp_vn());
        let _ = fs::create_dir_all(&dir);
        let target = dir.join(sample.rsplit('/').next().unwrap_or("file-mau"));
        match run_capture(&shared.rclone, &["copyto", &format!("{}/{}", current, sample), &target.to_string_lossy()]) {
            Ok(_) => {
                let size = fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                format!("test-restored “{}” successfully ({} bytes) to {}", sample, size, target.display())
            }
            Err(e) => format!("test restore failed: {}", e.lines().last().unwrap_or("").trim()),
        }
    };
    let result = format!("{}; {}", check_msg, restore_msg);
    update_profile_fields(shared, &name, &[("last_verify", &now_stamp_vn()), ("verify_result", &result)]);
    Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&result)))
}
fn vn_hhmm() -> (String, i64, i64) {
    let stamp = now_stamp_vn();
    let date = stamp[..8].to_string();
    let hour: i64 = stamp[9..11].parse().unwrap_or(0);
    let minute: i64 = stamp[11..13].parse().unwrap_or(0);
    (date, hour, minute)
}
fn vn_weekday_and_day() -> (i64, i64) {
    // Thu trong tuan: 0=Chu nhat..6=Thu bay, va ngay trong thang, gio Viet Nam.
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) + 7 * 3600;
    let days = secs.div_euclid(86400);
    let weekday = (days + 4).rem_euclid(7); // 1970-01-01 la Thu nam
    let (_, _, day) = civil_from_days(days);
    (weekday, day as i64)
}
fn backup_scheduler(shared: Arc<Shared>) {
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let (today, hour, minute) = vn_hhmm();
        for profile in backup_profiles(&shared) {
            if !profile.get("enabled").map(|v| v.as_bool()).unwrap_or(false) { continue; }
            let ph = profile.get("hour").map(|v| v.as_f64() as i64).unwrap_or(2);
            let pm = profile.get("minute").map(|v| v.as_f64() as i64).unwrap_or(7);
            let last = profile_field(&profile, "last_run");
            let (weekday, day) = vn_weekday_and_day();
            let freq = profile_field(&profile, "freq");
            let due_day = match freq.as_str() {
                "weekly" => weekday == profile.get("weekday").map(|v| v.as_f64() as i64).unwrap_or(1),
                "monthly" => day == profile.get("day_of_month").map(|v| v.as_f64() as i64).unwrap_or(1),
                _ => true,
            };
            if due_day && hour == ph && minute >= pm && !last.starts_with(&today) {
                let _ = start_backup_job(&shared, &profile);
            }
        }
    }
}

// ---------- Explorer + o ao (v0.3) ----------
fn mime_for(path: &str) -> &'static str {
    let lower = path.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "txt" | "md" | "log" | "csv" | "json" | "xml" | "html" | "css" | "js" | "rs" | "py" | "toml" | "yaml" | "yml" | "ini" | "srt" => "text/plain; charset=utf-8",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}
fn local_drives() -> Vec<String> {
    let mut drives = Vec::new();
    if cfg!(windows) {
        for letter in b'C'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            if Path::new(&root).exists() {
                drives.push(root);
            }
        }
    } else {
        drives.push("/".to_string());
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                drives.push(home);
            }
        }
    }
    drives
}
fn explore_sources_json(shared: &Shared) -> String {
    let remotes = list_remotes(&shared.rclone);
    let mount = shared.mount_info.lock().unwrap().clone();
    format!(
        "{{\"ok\":true,\"drives\":[{}],\"remotes\":[{}],\"virtual_ready\":{},\"mount\":{}}}",
        local_drives().iter().map(|d| js(d)).collect::<Vec<_>>().join(","),
        remotes.iter().map(|r| js(r)).collect::<Vec<_>>().join(","),
        remotes.iter().any(|r| r == "adam-virtual"),
        js(&mount)
    )
}
fn explore_list(shared: &Shared, path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() {
        // Goc ao: moi o dia va moi remote la mot thu muc.
        let mut items: Vec<String> = Vec::new();
        for d in local_drives() {
            items.push(format!(
                "{{\"Path\":{},\"Name\":{},\"Size\":-1,\"IsDir\":true,\"MimeType\":\"inode/directory\",\"ModTime\":\"\",\"kind\":\"drive\"}}",
                js(&d),
                js(&d)
            ));
        }
        for r in list_remotes(&shared.rclone) {
            items.push(format!(
                "{{\"Path\":{},\"Name\":{},\"Size\":-1,\"IsDir\":true,\"MimeType\":\"inode/directory\",\"ModTime\":\"\",\"kind\":\"remote\"}}",
                js(&format!("{}:", r)),
                js(&format!("{}:", r))
            ));
        }
        return Ok(format!(
            "{{\"ok\":true,\"path\":\"\",\"items\":[{}]}}",
            items.join(",")
        ));
    }
    let text = run_capture(&shared.rclone, &["lsjson", path])?;
    let items = parse_json(text.trim()).as_arr();
    // Gan duong dan day du de giao dien di tiep khong can doan.
    let base = path.trim_end_matches(['/', '\\']);
    let sep = if is_remote_path(path) || base.contains('/') { "/" } else { "\\" };
    let shown: Vec<String> = items
        .iter()
        .map(|item| {
            let name = item.get("Name").map(|v| v.as_str()).unwrap_or("");
            let full = if base.ends_with(':') {
                format!("{}{}", base, name)
            } else {
                format!("{}{}{}", base, sep, name)
            };
            let mut obj = match item.clone() {
                Json::Obj(m) => m,
                _ => Vec::new(),
            };
            obj.push(("full_path".to_string(), Json::Str(full)));
            json_compact(&Json::Obj(obj))
        })
        .collect();
    Ok(format!(
        "{{\"ok\":true,\"path\":{},\"count\":{},\"items\":[{}]}}",
        js(path),
        shown.len(),
        shown.join(",")
    ))
}
fn sanitize_virtual_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let cleaned = cleaned.trim().trim_matches('-').to_string();
    if cleaned.is_empty() {
        "Source".to_string()
    } else {
        cleaned
    }
}
fn create_virtual_drive(shared: &Shared, body: &Json) -> Result<String, String> {
    let sources = body.get("sources").map(|v| v.as_arr()).unwrap_or_default();
    if sources.is_empty() {
        return Err("Choose at least one source for the virtual drive.".to_string());
    }
    let mut upstreams: Vec<String> = Vec::new();
    for src in &sources {
        let name = sanitize_virtual_name(src.get("name").map(|v| v.as_str()).unwrap_or(""));
        let path = src.get("path").map(|v| v.as_str()).unwrap_or("").trim().to_string();
        if path.is_empty() {
            continue;
        }
        upstreams.push(format!("{}={}", name, path));
    }
    if upstreams.is_empty() {
        return Err("The chosen sources have no path yet.".to_string());
    }
    let joined = upstreams.join(" ");
    let exists = list_remotes(&shared.rclone).iter().any(|r| r == "adam-virtual");
    if exists {
        run_capture(
            &shared.rclone,
            &["config", "update", "adam-virtual", &format!("upstreams={}", joined), "--non-interactive"],
        )?;
    } else {
        run_capture(
            &shared.rclone,
            &["config", "create", "adam-virtual", "combine", &format!("upstreams={}", joined), "--non-interactive"],
        )?;
    }
    Ok(format!(
        "{{\"ok\":true,\"remote\":\"adam-virtual:\",\"sources\":[{}],\"message\":\"Combined {} sources into the adam-virtual: drive. Open it in the File Manager or mount it as a drive letter.\"}}",
        upstreams.iter().map(|u| js(u)).collect::<Vec<_>>().join(","),
        upstreams.len()
    ))
}
fn mount_virtual(shared: &Arc<Shared>, body: &Json) -> Result<String, String> {
    let remote = body
        .get("remote")
        .map(|v| v.as_str())
        .unwrap_or("adam-virtual:")
        .trim()
        .to_string();
    let target = body.get("target").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let read_only = body.get("read_only").map(|v| v.as_bool()).unwrap_or(false);
    if target.is_empty() {
        return Err("Choose a drive letter, e.g. X: (Windows), or an empty folder (Linux/macOS).".to_string());
    }
    {
        let mut guard = shared.mount_child.lock().unwrap();
        if let Some(child) = guard.as_mut() {
            if child.try_wait().map(|s| s.is_none()).unwrap_or(false) {
                return Err("A virtual drive is already mounted. Unmount it first.".to_string());
            }
        }
        *guard = None;
    }
    if !cfg!(windows) {
        let _ = fs::create_dir_all(&target);
    }
    let _ = fs::create_dir_all(&shared.log_dir);
    let log_path = shared.log_dir.join("mount.log");
    let log_file = fs::File::create(&log_path).map_err(|e| e.to_string())?;
    let log_file2 = log_file.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&shared.rclone);
    cmd.args([
        "mount",
        &remote,
        &target,
        "--vfs-cache-mode",
        "writes",
        "--dir-cache-time",
        "10s",
        "--volname",
        "Adam Virtual",
    ]);
    if read_only {
        cmd.arg("--read-only");
    }
    let mut child = cmd
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_file2))
        .spawn()
        .map_err(|e| format!("Could not run the mount engine: {}", e))?;
    std::thread::sleep(std::time::Duration::from_millis(2500));
    match child.try_wait() {
        Ok(Some(status)) => {
            let log = fs::read_to_string(&log_path).unwrap_or_default();
            let hint = if cfg!(windows) {
                " On Windows, install WinFsp first (winfsp.dev), then mount again."
            } else {
                " This machine needs FUSE to mount drives."
            };
            Err(format!(
                "Mount failed ({}).{}{}",
                status,
                hint,
                if log.trim().is_empty() {
                    String::new()
                } else {
                    format!(" Log: {}", log.trim().chars().take(600).collect::<String>())
                }
            ))
        }
        _ => {
            *shared.mount_child.lock().unwrap() = Some(child);
            *shared.mount_info.lock().unwrap() = format!("{} -> {}", remote, target);
            Ok(format!(
                "{{\"ok\":true,\"mounted\":{},\"message\":\"Mounted {} as drive {}. Open it in your file explorer and use it like a normal disk.\"}}",
                js(&target),
                remote,
                target
            ))
        }
    }
}
fn unmount_virtual(shared: &Shared) -> Result<String, String> {
    let mut guard = shared.mount_child.lock().unwrap();
    if let Some(child) = guard.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
    *guard = None;
    *shared.mount_info.lock().unwrap() = String::new();
    Ok("{\"ok\":true,\"message\":\"Virtual drive unmounted.\"}".to_string())
}
fn stream_preview(shared: &Shared, stream: &TcpStream, path: &str, download: bool) {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty() && !s.ends_with(':'))
        .unwrap_or("file")
        .to_string();
    let mut child = match Command::new(&shared.rclone)
        .args(["cat", path])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let mut s = stream;
            let payload = format!("Could not read file: {}", e);
            let _ = write!(
                s,
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            return;
        }
    };
    let mut s = stream;
    let disposition = if download { "attachment" } else { "inline" };
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Disposition: {}; filename=\"{}\"\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        mime_for(path),
        disposition,
        name.replace('"', "")
    );
    if s.write_all(header.as_bytes()).is_err() {
        let _ = child.kill();
        return;
    }
    if let Some(mut out) = child.stdout.take() {
        let mut buf = [0u8; 65536];
        loop {
            match out.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if s.write_all(&buf[..n]).is_err() {
                        let _ = child.kill();
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    let _ = child.wait();
    let _ = s.flush();
}


fn stream_thumb(shared: &Shared, stream: &TcpStream, path: &str) {
    // Anh thu nho sieu nhe: doc file anh (tran 30 MB), thu ve toi da 160x160,
    // nen JPEG chat luong 55. File khong phai anh hoac qua lon thi tra 415,
    // giao dien tu dung bieu tuong chung theo nhom.
    let mut s = stream;
    let fail = |s: &mut &TcpStream| {
        let payload = "Khong tao duoc anh thu nho.";
        let _ = write!(s, "HTTP/1.1 415 Unsupported Media Type\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload);
    };
    let out = Command::new(&shared.rclone).args(["cat", path]).output();
    let bytes = match out { Ok(o) if o.status.success() && o.stdout.len() <= 30_000_000 => o.stdout, _ => { fail(&mut s); return; } };
    let img = match image::load_from_memory(&bytes) { Ok(i) => i, Err(_) => { fail(&mut s); return; } };
    let thumb = img.thumbnail(160, 160).to_rgb8();
    let mut jpg: Vec<u8> = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 55);
    if enc.encode_image(&thumb).is_err() { fail(&mut s); return; }
    let header = format!("HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nCache-Control: private, max-age=3600\r\nConnection: close\r\n\r\n", jpg.len());
    let _ = s.write_all(header.as_bytes());
    let _ = s.write_all(&jpg);
    let _ = s.flush();
}

// ---------- Agent API + MCP (v0.2) ----------
// Nguyen tac: mac dinh khoa. Agent chi cham duoc thu muc/remote trong
// agent-policy.json; ghi/xoa/sync la ba cong rieng, mac dinh tat.
#[derive(Clone, Debug)]
struct AgentPolicy {
    allowed_roots: Vec<String>,
    allowed_remotes: Vec<String>,
    allow_write: bool,
    allow_delete: bool,
    allow_sync: bool,
    max_list_entries: usize,
}
impl Default for AgentPolicy {
    fn default() -> Self {
        AgentPolicy {
            allowed_roots: Vec::new(),
            allowed_remotes: Vec::new(),
            allow_write: false,
            allow_delete: false,
            allow_sync: false,
            max_list_entries: 500,
        }
    }
}
fn json_compact(v: &Json) -> String {
    match v {
        Json::Null => "null".to_string(),
        Json::Bool(b) => b.to_string(),
        Json::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 9e15 {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Json::Str(s) => js(s),
        Json::Arr(a) => format!("[{}]", a.iter().map(json_compact).collect::<Vec<_>>().join(",")),
        Json::Obj(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, val)| format!("{}:{}", js(k), json_compact(val)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}
fn ensure_agent_files(exe_dir: &Path) -> (PathBuf, PathBuf, String) {
    let policy_path = std::env::var("ADAM_AGENT_POLICY")
        .map(PathBuf::from)
        .unwrap_or_else(|_| exe_dir.join("agent-policy.json"));
    let token_path = std::env::var("ADAM_AGENT_TOKEN_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| exe_dir.join("agent-token.txt"));
    if !policy_path.exists() {
        let _ = fs::write(
            &policy_path,
            "{\n  \"_huong_dan\": \"Chi cac thu muc/remote ghi o day agent moi cham duoc. Vi du allowed_roots: [\\\"D:\\\\\\\\Adam AI Working\\\"] , allowed_remotes: [\\\"drive-chinh\\\"] . allow_write cho Copy/Mkdir/Move, allow_delete cho xoa, allow_sync cho Sync guong that. Mac dinh tat het.\",\n  \"allowed_roots\": [],\n  \"allowed_remotes\": [],\n  \"allow_write\": false,\n  \"allow_delete\": false,\n  \"allow_sync\": false,\n  \"max_list_entries\": 500\n}\n",
        );
    }
    let token = match fs::read_to_string(&token_path) {
        Ok(t) if t.trim().len() >= 16 => t.trim().to_string(),
        _ => {
            let t = format!("ats_{}", make_token());
            let _ = fs::write(&token_path, format!("{}\n", t));
            t
        }
    };
    (policy_path, token_path, token)
}
fn load_policy(shared: &Shared) -> AgentPolicy {
    let mut p = AgentPolicy::default();
    if let Ok(text) = fs::read_to_string(&shared.policy_path) {
        let j = parse_json(&text);
        if let Some(a) = j.get("allowed_roots") {
            p.allowed_roots = a.as_arr().iter().map(|v| v.as_str().to_string()).filter(|s| !s.is_empty()).collect();
        }
        if let Some(a) = j.get("allowed_remotes") {
            p.allowed_remotes = a.as_arr().iter().map(|v| v.as_str().trim_end_matches(':').to_string()).filter(|s| !s.is_empty()).collect();
        }
        p.allow_write = j.get("allow_write").map(|v| v.as_bool()).unwrap_or(false);
        p.allow_delete = j.get("allow_delete").map(|v| v.as_bool()).unwrap_or(false);
        p.allow_sync = j.get("allow_sync").map(|v| v.as_bool()).unwrap_or(false);
        let max = j.get("max_list_entries").map(|v| v.as_f64() as i64).unwrap_or(500);
        p.max_list_entries = max.clamp(1, 10000) as usize;
    }
    p
}
fn policy_json(p: &AgentPolicy) -> String {
    format!(
        "{{\"allowed_roots\":[{}],\"allowed_remotes\":[{}],\"allow_write\":{},\"allow_delete\":{},\"allow_sync\":{},\"max_list_entries\":{}}}",
        p.allowed_roots.iter().map(|s| js(s)).collect::<Vec<_>>().join(","),
        p.allowed_remotes.iter().map(|s| js(s)).collect::<Vec<_>>().join(","),
        p.allow_write,
        p.allow_delete,
        p.allow_sync,
        p.max_list_entries
    )
}
fn normalize_local(path: &str) -> String {
    let unified = path.trim().replace('\\', "/");
    let (prefix, rest) = if unified.len() >= 2 && unified.as_bytes()[1] == b':' {
        (format!("{}:", &unified[..1]), &unified[2..])
    } else if unified.starts_with('/') {
        (String::new(), unified.as_str())
    } else {
        (String::new(), unified.as_str())
    };
    let absolute = unified.starts_with('/') || prefix.len() == 2;
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if prefix.len() == 2 {
        format!("{}/{}", prefix, parts.join("/"))
    } else if absolute {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}
fn path_compare_key(path: &str) -> String {
    let n = normalize_local(path);
    // Duong dan Windows so sanh khong phan biet hoa thuong.
    if cfg!(windows) || (n.len() >= 2 && n.as_bytes()[1] == b':') {
        n.to_lowercase()
    } else {
        n
    }
}
fn is_absolute_local(path: &str) -> bool {
    let p = path.trim();
    p.starts_with('/')
        || p.starts_with("\\\\")
        || (p.len() >= 3 && p.as_bytes()[1] == b':' && (p.as_bytes()[2] == b'\\' || p.as_bytes()[2] == b'/'))
}
fn authorize_path(policy: &AgentPolicy, path: &str) -> Result<(), String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Path is missing.".to_string());
    }
    if is_remote_path(path) {
        let name = path.split(':').next().unwrap_or("");
        if policy.allowed_remotes.iter().any(|r| r == "*" || r.eq_ignore_ascii_case(name)) {
            return Ok(());
        }
        return Err(format!(
            "Remote “{}” is not in allowed_remotes in agent-policy.json. The agent is blocked here.",
            name
        ));
    }
    if !is_absolute_local(path) {
        return Err("Agents only accept absolute local paths, for example D:\\Folder or /home/user/folder.".to_string());
    }
    let key = path_compare_key(path);
    for root in &policy.allowed_roots {
        let root_key = path_compare_key(root);
        if key == root_key || key.starts_with(&format!("{}/", root_key.trim_end_matches('/'))) {
            return Ok(());
        }
    }
    Err(format!(
        "Path “{}” is outside allowed_roots in agent-policy.json. The agent is blocked here.",
        path
    ))
}
fn audit_agent(shared: &Shared, tool: &str, args: &Json, ok: bool, note: &str) {
    let _ = fs::create_dir_all(&shared.log_dir);
    let line = format!(
        "{} tool={} ok={} args={} note={}\n",
        now_stamp_vn(),
        tool,
        ok,
        json_compact(args),
        note.replace('\n', " ")
    );
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(shared.log_dir.join("agent-audit.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}
fn arg_str(args: &Json, key: &str) -> String {
    args.get(key).map(|v| v.as_str()).unwrap_or("").trim().to_string()
}
fn start_agent_job(shared: &Arc<Shared>, job: Json) -> Result<String, String> {
    {
        let mut q = shared.queue.lock().unwrap();
        if q.running {
            return Err("A queue is already running. Wait for it or check ats_job_status.".to_string());
        }
        q.running = true;
        q.stop_requested = false;
        q.jobs = vec![JobInfo {
            source: arg_str(&job, "source"),
            dest: arg_str(&job, "dest"),
            mode: arg_str(&job, "mode"),
            status: "queued".to_string(),
            log_path: String::new(),
            command: String::new(),
            exit_code: None,
        }];
    }
    let shared2 = shared.clone();
    std::thread::spawn(move || run_queue(shared2, vec![job]));
    Ok("{\"ok\":true,\"started\":true,\"message\":\"Started. Call ats_job_status for progress and the log.\"}".to_string())
}
fn agent_tool_inner(shared: &Arc<Shared>, tool: &str, args: &Json) -> Result<String, String> {
    let policy = load_policy(shared);
    match tool {
        "ats_status" => Ok(format!(
            "{{\"ok\":true,\"app\":{},\"policy\":{}}}",
            status_json(shared),
            policy_json(&policy)
        )),
        "ats_policy" => Ok(format!(
            "{{\"ok\":true,\"policy_path\":{},\"policy\":{}}}",
            js(&shared.policy_path.to_string_lossy()),
            policy_json(&policy)
        )),
        "ats_list_remotes" => {
            let remotes = list_remotes(&shared.rclone);
            Ok(format!(
                "{{\"ok\":true,\"remotes\":[{}],\"allowed_remotes\":[{}]}}",
                remotes.iter().map(|r| js(r)).collect::<Vec<_>>().join(","),
                policy.allowed_remotes.iter().map(|r| js(r)).collect::<Vec<_>>().join(",")
            ))
        }
        "ats_list_files" => {
            let path = arg_str(args, "path");
            authorize_path(&policy, &path)?;
            let recursive = args.get("recursive").map(|v| v.as_bool()).unwrap_or(false);
            let max = args
                .get("max_entries")
                .map(|v| v.as_f64() as i64)
                .unwrap_or(policy.max_list_entries as i64)
                .clamp(1, policy.max_list_entries as i64) as usize;
            let mut cmd: Vec<&str> = vec!["lsjson", &path];
            if recursive {
                cmd.push("--recursive");
            }
            let text = run_capture(&shared.rclone, &cmd)?;
            let items = parse_json(text.trim()).as_arr();
            let total = items.len();
            let shown: Vec<String> = items.iter().take(max).map(json_compact).collect();
            Ok(format!(
                "{{\"ok\":true,\"path\":{},\"count\":{},\"truncated\":{},\"items\":[{}]}}",
                js(&path),
                total,
                total > max,
                shown.join(",")
            ))
        }
        "ats_stat" => {
            let path = arg_str(args, "path");
            authorize_path(&policy, &path)?;
            let text = run_capture(&shared.rclone, &["lsjson", &path, "--stat"])?;
            Ok(format!("{{\"ok\":true,\"path\":{},\"item\":{}}}", js(&path), text.trim()))
        }
        "ats_search" => {
            let path = arg_str(args, "path");
            let pattern = arg_str(args, "pattern").to_lowercase().replace('*', "");
            authorize_path(&policy, &path)?;
            let max = args
                .get("max_entries")
                .map(|v| v.as_f64() as i64)
                .unwrap_or(policy.max_list_entries as i64)
                .clamp(1, policy.max_list_entries as i64) as usize;
            let text = run_capture(&shared.rclone, &["lsf", &path, "-R", "--format", "p"])?;
            let matches: Vec<&str> = text
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty() && (pattern.is_empty() || l.to_lowercase().contains(&pattern)))
                .collect();
            let total = matches.len();
            Ok(format!(
                "{{\"ok\":true,\"path\":{},\"count\":{},\"truncated\":{},\"matches\":[{}]}}",
                js(&path),
                total,
                total > max,
                matches.iter().take(max).map(|m| js(m)).collect::<Vec<_>>().join(",")
            ))
        }
        "ats_size" => {
            let path = arg_str(args, "path");
            authorize_path(&policy, &path)?;
            if is_remote_path(&path) {
                scan_remote(shared, &path)
            } else {
                scan_local(&path)
            }
        }
        "ats_copy" | "ats_snapshot" | "ats_sync" => {
            let mode = match tool {
                "ats_copy" => "copy",
                "ats_snapshot" => "snapshot",
                _ => "sync",
            };
            let source = arg_str(args, "source");
            let dest = arg_str(args, "dest");
            let dry = match args.get("dry_run") {
                Some(v) => v.as_bool(),
                None => mode == "sync",
            };
            if extract_drive_link(&source).map(|(k, _)| k) == Some("folder") {
                let via = arg_str(args, "via_remote");
                if via.is_empty() {
                    return Err("A Drive folder link needs via_remote to be in allowed_remotes.".to_string());
                }
                authorize_path(&policy, &format!("{}:", via))?;
            } else if extract_drive_link(&source).is_none() {
                authorize_path(&policy, &source)?;
            }
            authorize_path(&policy, &dest)?;
            if !dry && !policy.allow_write {
                return Err("Policy has allow_write off. Agents can only dry-run; enable allow_write in agent-policy.json to allow writes.".to_string());
            }
            if mode == "sync" && !dry {
                if !policy.allow_sync {
                    return Err("Policy has allow_sync off. Real mirror sync is blocked; dry runs only.".to_string());
                }
                if !args.get("confirm").map(|v| v.as_bool()).unwrap_or(false) {
                    return Err("Real mirror sync needs confirm=true after a dry run and reading the log.".to_string());
                }
            }
            let job = Json::Obj(vec![
                ("source".to_string(), Json::Str(source)),
                ("dest".to_string(), Json::Str(dest)),
                ("mode".to_string(), Json::Str(mode.to_string())),
                ("via_remote".to_string(), Json::Str(arg_str(args, "via_remote"))),
                ("dry_run".to_string(), Json::Bool(dry)),
                (
                    "checksum".to_string(),
                    Json::Bool(args.get("checksum").map(|v| v.as_bool()).unwrap_or(true)),
                ),
                (
                    "exclude_secrets".to_string(),
                    Json::Bool(args.get("exclude_secrets").map(|v| v.as_bool()).unwrap_or(false)),
                ),
                (
                    "transfers".to_string(),
                    Json::Num(args.get("transfers").map(|v| v.as_f64()).unwrap_or(4.0)),
                ),
            ]);
            // Kiem tra lenh hop le truoc khi dua vao hang doi.
            build_job_args(&job)?;
            start_agent_job(shared, job)
        }
        "ats_job_status" => Ok(jobs_json(shared)),
        "ats_mkdir" => {
            let path = arg_str(args, "path");
            authorize_path(&policy, &path)?;
            if !policy.allow_write {
                return Err("Policy has allow_write off, so agents cannot create folders.".to_string());
            }
            run_capture(&shared.rclone, &["mkdir", &path])?;
            Ok(format!("{{\"ok\":true,\"created\":{}}}", js(&path)))
        }
        "ats_move" => {
            let source = arg_str(args, "source");
            let dest = arg_str(args, "dest");
            authorize_path(&policy, &source)?;
            authorize_path(&policy, &dest)?;
            if !policy.allow_write {
                return Err("Policy has allow_write off, so agents cannot move files.".to_string());
            }
            let out = run_capture(&shared.rclone, &["moveto", &source, &dest, "-v"])?;
            Ok(format!(
                "{{\"ok\":true,\"source\":{},\"dest\":{},\"log\":{}}}",
                js(&source),
                js(&dest),
                js(out.trim())
            ))
        }
        "ats_delete" => {
            let path = arg_str(args, "path");
            authorize_path(&policy, &path)?;
            if !policy.allow_delete {
                return Err("Policy has allow_delete off. Agents cannot delete anything.".to_string());
            }
            if arg_str(args, "confirm") != path {
                return Err("Delete needs confirm to match the exact path being deleted.".to_string());
            }
            if dest_is_root(&path)
                || policy.allowed_roots.iter().any(|r| path_compare_key(r) == path_compare_key(&path))
            {
                return Err("Deleting a drive root, a remote root, or an allowed root itself is blocked.".to_string());
            }
            let stat_text = run_capture(&shared.rclone, &["lsjson", &path, "--stat"])?;
            let is_dir = parse_json(stat_text.trim())
                .get("IsDir")
                .map(|v| v.as_bool())
                .unwrap_or(false);
            if is_dir {
                run_capture(&shared.rclone, &["purge", &path])?;
            } else {
                run_capture(&shared.rclone, &["deletefile", &path])?;
            }
            Ok(format!("{{\"ok\":true,\"deleted\":{},\"is_dir\":{}}}", js(&path), is_dir))
        }
        _ => Err(format!(
            "Unknown tool: {}. Available tools: ats_status, ats_policy, ats_list_remotes, ats_list_files, ats_stat, ats_search, ats_size, ats_copy, ats_snapshot, ats_sync, ats_job_status, ats_mkdir, ats_move, ats_delete.",
            tool
        )),
    }
}
fn agent_tool(shared: &Arc<Shared>, tool: &str, args: &Json) -> Result<String, String> {
    let result = agent_tool_inner(shared, tool, args);
    match &result {
        Ok(_) => audit_agent(shared, tool, args, true, "ok"),
        Err(e) => audit_agent(shared, tool, args, false, e),
    }
    result
}
fn agent_tools_list_json() -> String {
    let path_prop = "{\"type\":\"string\",\"description\":\"Absolute local path or remote:path; must be inside the policy\"}";
    let tools: Vec<String> = vec![
        format!("{{\"name\":\"ats_status\",\"description\":\"App, engine, remotes and agent policy status\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{}}}}}}"),
        format!("{{\"name\":\"ats_policy\",\"description\":\"View the current agent policy and policy file path\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{}}}}}}"),
        format!("{{\"name\":\"ats_list_remotes\",\"description\":\"List connected storage remotes\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{}}}}}}"),
        format!("{{\"name\":\"ats_list_files\",\"description\":\"List files and folders inside the allowed area\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"path\"],\"properties\":{{\"path\":{},\"recursive\":{{\"type\":\"boolean\"}},\"max_entries\":{{\"type\":\"number\"}}}}}}}}", path_prop),
        format!("{{\"name\":\"ats_stat\",\"description\":\"Details of one file or folder\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"path\"],\"properties\":{{\"path\":{}}}}}}}", path_prop),
        format!("{{\"name\":\"ats_search\",\"description\":\"Search files by text in the name or path\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"path\",\"pattern\"],\"properties\":{{\"path\":{},\"pattern\":{{\"type\":\"string\"}},\"max_entries\":{{\"type\":\"number\"}}}}}}}}", path_prop),
        format!("{{\"name\":\"ats_size\",\"description\":\"Total size and largest subfolders\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"path\"],\"properties\":{{\"path\":{}}}}}}}", path_prop),
        "{\"name\":\"ats_copy\",\"description\":\"Copy without deleting the destination; runs in the background, see ats_job_status. dry_run=true for a dry run\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"source\",\"dest\"],\"properties\":{\"source\":{\"type\":\"string\"},\"dest\":{\"type\":\"string\"},\"via_remote\":{\"type\":\"string\"},\"dry_run\":{\"type\":\"boolean\"},\"checksum\":{\"type\":\"boolean\"},\"exclude_secrets\":{\"type\":\"boolean\"},\"transfers\":{\"type\":\"number\"}}}}".to_string(),
        "{\"name\":\"ats_snapshot\",\"description\":\"Snapshot backup into dest/current, older versions into dest/versions/timestamp\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"source\",\"dest\"],\"properties\":{\"source\":{\"type\":\"string\"},\"dest\":{\"type\":\"string\"},\"via_remote\":{\"type\":\"string\"},\"dry_run\":{\"type\":\"boolean\"},\"checksum\":{\"type\":\"boolean\"},\"exclude_secrets\":{\"type\":\"boolean\"},\"transfers\":{\"type\":\"number\"}}}}".to_string(),
        "{\"name\":\"ats_sync\",\"description\":\"Mirror sync deletes extra files at the destination. Dry run by default; a real run needs allow_sync and confirm=true\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"source\",\"dest\"],\"properties\":{\"source\":{\"type\":\"string\"},\"dest\":{\"type\":\"string\"},\"via_remote\":{\"type\":\"string\"},\"dry_run\":{\"type\":\"boolean\"},\"confirm\":{\"type\":\"boolean\"},\"checksum\":{\"type\":\"boolean\"}}}}".to_string(),
        "{\"name\":\"ats_job_status\",\"description\":\"Transfer queue status and log\",\"inputSchema\":{\"type\":\"object\",\"properties\":{}}}".to_string(),
        format!("{{\"name\":\"ats_mkdir\",\"description\":\"Create a folder; needs allow_write\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"path\"],\"properties\":{{\"path\":{}}}}}}}", path_prop),
        "{\"name\":\"ats_move\",\"description\":\"Move or rename a file or folder; needs allow_write\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"source\",\"dest\"],\"properties\":{\"source\":{\"type\":\"string\"},\"dest\":{\"type\":\"string\"}}}}".to_string(),
        format!("{{\"name\":\"ats_delete\",\"description\":\"Delete a file or folder; needs allow_delete and confirm matching the exact path\",\"inputSchema\":{{\"type\":\"object\",\"required\":[\"path\",\"confirm\"],\"properties\":{{\"path\":{},\"confirm\":{{\"type\":\"string\"}}}}}}}}", path_prop),
    ];
    format!("[{}]", tools.join(","))
}
fn run_mcp(shared: Arc<Shared>) {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        if line.trim().is_empty() {
            continue;
        }
        let req = parse_json(line.trim());
        let method = req.get("method").map(|v| v.as_str()).unwrap_or("").to_string();
        if method.starts_with("notifications/") {
            continue;
        }
        let id = req.get("id").cloned().unwrap_or(Json::Null);
        let params = req.get("params").cloned().unwrap_or(Json::Null);
        let response = match method.as_str() {
            "initialize" => {
                let proto = params
                    .get("protocolVersion")
                    .map(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("2024-11-05");
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"protocolVersion\":{},\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"adam-drivika\",\"version\":{}}}}}}}",
                    json_compact(&id),
                    js(proto),
                    js(VERSION)
                )
            }
            "ping" => format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{}}}}", json_compact(&id)),
            "tools/list" => format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"tools\":{}}}}}",
                json_compact(&id),
                agent_tools_list_json()
            ),
            "tools/call" => {
                let name = params.get("name").map(|v| v.as_str()).unwrap_or("").to_string();
                let arguments = params.get("arguments").cloned().unwrap_or(Json::Obj(Vec::new()));
                match agent_tool(&shared, &name, &arguments) {
                    Ok(text) => format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"structuredContent\":{},\"isError\":false}}}}",
                        json_compact(&id),
                        js(&text),
                        text
                    ),
                    Err(e) => format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":true}}}}",
                        json_compact(&id),
                        js(&e)
                    ),
                }
            }
            _ => format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":-32601,\"message\":{}}}}}",
                json_compact(&id),
                js(&format!("Method not found: {}", method))
            ),
        };
        let _ = writeln!(writer, "{}", response);
        let _ = writer.flush();
    }
}
fn agent_info_json(shared: &Shared) -> String {
    let policy = load_policy(shared);
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "Adam-Drivika.exe".to_string());
    format!(
        "{{\"ok\":true,\"policy_path\":{},\"token_path\":{},\"policy\":{},\"mcp_command\":{},\"http_endpoint\":\"POST /agent/tool with header X-Agent-Token\",\"tools\":{}}}",
        js(&shared.policy_path.to_string_lossy()),
        js(&shared.agent_token_path.to_string_lossy()),
        policy_json(&policy),
        js(&format!("\"{}\" mcp", exe)),
        agent_tools_list_json()
    )
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_doc_tieng_viet_va_escape() {
        let j = parse_json(r#"{"source":"C:\\Du lieu\\Video","dry_run":true,"n":4}"#);
        assert_eq!(j.get("source").unwrap().as_str(), "C:\\Du lieu\\Video");
        assert!(j.get("dry_run").unwrap().as_bool());
        assert_eq!(j.get("n").unwrap().as_f64(), 4.0);
    }
    #[test]
    fn nhan_dien_link_drive() {
        assert_eq!(
            extract_drive_link("https://drive.google.com/drive/folders/1E_d9751Ldl15at1GbtuxDpVN0xZF8R-k?usp=sharing"),
            Some(("folder", "1E_d9751Ldl15at1GbtuxDpVN0xZF8R-k".to_string()))
        );
        assert_eq!(
            extract_drive_link("https://drive.google.com/file/d/1AbCdEfGhIjKlMnOpQrStUv/view"),
            Some(("file", "1AbCdEfGhIjKlMnOpQrStUv".to_string()))
        );
        assert_eq!(extract_drive_link("C:\\Video"), None);
    }
    #[test]
    fn phan_biet_remote_va_o_dia() {
        assert!(is_remote_path("drive-chinh:Video/2026"));
        assert!(!is_remote_path("C:\\Users\\Adam"));
        assert!(!is_remote_path("/home/adam"));
        assert!(dest_is_root("drive-chinh:"));
        assert!(dest_is_root("C:\\"));
        assert!(!dest_is_root("drive-chinh:Backup"));
    }
    #[test]
    fn lenh_snapshot_co_backup_dir() {
        let job = parse_json(r#"{"source":"drive-a:DuLieu","dest":"drive-b:Backup","mode":"snapshot","checksum":true,"transfers":4}"#);
        let args = build_job_args(&job).unwrap();
        assert_eq!(args[0], "sync");
        assert_eq!(args[2], "drive-b:Backup/current");
        assert!(args.iter().any(|a| a.starts_with("--backup-dir=drive-b:Backup/versions/")));
        assert!(args.iter().any(|a| a == "--checksum"));
        assert!(args.iter().any(|a| a == "--server-side-across-configs"));
    }
    #[test]
    fn chan_sync_vao_goc() {
        let job = parse_json(r#"{"source":"drive-a:DuLieu","dest":"drive-b:","mode":"sync"}"#);
        assert!(build_job_args(&job).is_err());
    }
    #[test]
    fn link_thu_muc_can_via_remote() {
        let job = parse_json(r#"{"source":"https://drive.google.com/drive/folders/1E_d9751Ldl15at1GbtuxDpVN0xZF8R-k","dest":"D:\\TaiVe","mode":"copy"}"#);
        assert!(build_job_args(&job).is_err());
        let job2 = parse_json(r#"{"source":"https://drive.google.com/drive/folders/1E_d9751Ldl15at1GbtuxDpVN0xZF8R-k","dest":"D:\\TaiVe","mode":"copy","via_remote":"drive-doc"}"#);
        let args = build_job_args(&job2).unwrap();
        assert_eq!(args[1], "drive-doc:");
        assert!(args.iter().any(|a| a == "--drive-root-folder-id=1E_d9751Ldl15at1GbtuxDpVN0xZF8R-k"));
    }
    #[test]
    fn doc_registry_windows() {
        let text = "HKEY_LOCAL_MACHINE\\SOFTWARE\\...\\Uninstall\\App1\n    DisplayName    REG_SZ    Adobe Premiere Pro\n    Publisher    REG_SZ    Adobe Inc.\n    EstimatedSize    REG_DWORD    0x100000\n    InstallDate    REG_SZ    20261201\n\nHKEY_LOCAL_MACHINE\\SOFTWARE\\...\\Uninstall\\App2\n    DisplayName    REG_SZ    Ung dung nho\n    EstimatedSize    REG_DWORD    0x400\n";
        let items = parse_reg_uninstall(text);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "Adobe Premiere Pro");
        assert_eq!(items[0].bytes, 0x100000 * 1024);
        assert_eq!(items[1].bytes, 0x400 * 1024);
    }
    #[test]
    fn agent_policy_chan_ngoai_vung() {
        let mut p = AgentPolicy::default();
        p.allowed_roots = vec!["D:\\Adam AI Working".to_string(), "/tmp/ats".to_string()];
        p.allowed_remotes = vec!["drive-chinh".to_string()];
        assert!(authorize_path(&p, "D:\\Adam AI Working\\Video\\a.mp4").is_ok());
        assert!(authorize_path(&p, "d:\\adam ai working\\video").is_ok());
        assert!(authorize_path(&p, "D:\\Adam AI Working2\\a.mp4").is_err());
        assert!(authorize_path(&p, "D:\\Adam AI Working\\..\\Windows").is_err());
        assert!(authorize_path(&p, "/tmp/ats/sub/a.txt").is_ok());
        assert!(authorize_path(&p, "/tmp/ats2/a.txt").is_err());
        assert!(authorize_path(&p, "drive-chinh:Video").is_ok());
        assert!(authorize_path(&p, "drive-khac:Video").is_err());
        assert!(authorize_path(&p, "duong-dan-tuong-doi").is_err());
    }
    #[test]
    fn agent_tools_list_du_cong_cu() {
        let tools = agent_tools_list_json();
        for name in ["ats_status","ats_list_files","ats_copy","ats_snapshot","ats_sync","ats_delete"] {
            assert!(tools.contains(name), "thieu {}", name);
        }
        let parsed = parse_json(&tools);
        assert_eq!(parsed.as_arr().len(), 14);
    }
    #[test]
    fn explorer_mime_va_ten_ao() {
        assert_eq!(mime_for("Video/a.MP4"), "video/mp4");
        assert_eq!(mime_for("anh.png"), "image/png");
        assert_eq!(mime_for("tai-lieu.pdf"), "application/pdf");
        assert_eq!(sanitize_virtual_name("Drive chinh:Video"), "Drive-chinh-Video");
        assert_eq!(url_decode("drive-chinh%3AVideo%2Fa+b.mp4"), "drive-chinh:Video/a b.mp4");
    }
    #[test]
    fn ngay_thang() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20440), (2025, 12, 18));
    }
}

const INDEX_HTML: &str = include_str!("ui.html");
