// Adam Drivika - free desktop app by Adam Uses AI.
// Rust, local web interface on 127.0.0.1, transfer engine bundled alongside.
// The app never reads Google passwords or tokens: OAuth stays in the engine
// configuration on the user's own machine.
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const VERSION: &str = "0.15.4";
#[cfg(target_pointer_width = "32")]
compile_error!("Adam Drivika requires a 64-bit build: the local timezone FFI layout assumes 64-bit pointers.");
const DEFAULT_PORT: u16 = 18766;

// ---------- Minimal JSON ----------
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
    depth: usize,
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
    fn value(&mut self) -> Result<Json, String> {
        if self.depth > 128 {
            return Err("JSON is nested too deeply.".to_string());
        }
        match self.peek() {
            '{' => {
                self.pos += 1;
                self.depth += 1;
                let mut obj = Vec::new();
                let result = (|| {
                    if self.peek() == '}' {
                        self.pos += 1;
                        return Ok(Json::Obj(obj));
                    }
                    loop {
                        if self.peek() != '"' {
                            return Err("Invalid JSON object key.".to_string());
                        }
                        let key = self.string()?;
                        if self.peek() != ':' {
                            return Err("Invalid JSON object: missing colon.".to_string());
                        }
                        self.pos += 1;
                        let val = self.value()?;
                        obj.push((key, val));
                        match self.peek() {
                            ',' => { self.pos += 1; }
                            '}' => { self.pos += 1; break; }
                            _ => return Err("Invalid JSON object.".to_string()),
                        }
                    }
                    Ok(Json::Obj(obj))
                })();
                self.depth -= 1;
                result
            }
            '[' => {
                self.pos += 1;
                self.depth += 1;
                let mut arr = Vec::new();
                let result = (|| {
                    if self.peek() == ']' {
                        self.pos += 1;
                        return Ok(Json::Arr(arr));
                    }
                    loop {
                        arr.push(self.value()?);
                        match self.peek() {
                            ',' => { self.pos += 1; }
                            ']' => { self.pos += 1; break; }
                            _ => return Err("Invalid JSON array.".to_string()),
                        }
                    }
                    Ok(Json::Arr(arr))
                })();
                self.depth -= 1;
                result
            }
            '"' => Ok(Json::Str(self.string()?)),
            't' => self.literal("true", Json::Bool(true)),
            'f' => self.literal("false", Json::Bool(false)),
            'n' => self.literal("null", Json::Null),
            '-' | '0'..='9' => {
                let start = self.pos;
                while self.pos < self.chars.len()
                    && matches!(self.chars[self.pos], '-' | '+' | '.' | 'e' | 'E' | '0'..='9')
                {
                    self.pos += 1;
                }
                let text: String = self.chars[start..self.pos].iter().collect();
                text.parse::<f64>()
                    .map(Json::Num)
                    .map_err(|_| "Invalid JSON number.".to_string())
            }
            _ => Err("Invalid or truncated JSON.".to_string()),
        }
    }
    fn literal(&mut self, word: &str, value: Json) -> Result<Json, String> {
        for expected in word.chars() {
            if self.chars.get(self.pos).copied() != Some(expected) {
                return Err("Invalid or truncated JSON literal.".to_string());
            }
            self.pos += 1;
        }
        Ok(value)
    }
    fn string(&mut self) -> Result<String, String> {
        if self.chars.get(self.pos).copied() != Some('"') {
            return Err("Invalid JSON string.".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let c = match self.chars.get(self.pos).copied() {
                Some(c) => c,
                None => return Err("Truncated JSON string.".to_string()),
            };
            self.pos += 1;
            match c {
                '"' => break,
                '\\' => {
                    let e = match self.chars.get(self.pos).copied() {
                        Some(e) => e,
                        None => return Err("Truncated JSON escape.".to_string()),
                    };
                    self.pos += 1;
                    match e {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'u' => {
                            let hex: String = self.chars.get(self.pos..self.pos + 4)
                                .ok_or("Truncated JSON unicode escape.")?
                                .iter().collect();
                            if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                                return Err("Invalid JSON unicode escape.".to_string());
                            }
                            self.pos += 4;
                            let mut code = u32::from_str_radix(&hex, 16)
                                .map_err(|_| "Invalid JSON unicode escape.".to_string())?;
                            if (0xD800..0xDC00).contains(&code)
                                && self.chars.get(self.pos) == Some(&'\\')
                                && self.chars.get(self.pos + 1) == Some(&'u')
                            {
                                let hex2: String = self.chars.get(self.pos + 2..self.pos + 6)
                                    .ok_or("Truncated JSON unicode escape.")?
                                    .iter().collect();
                                if let Ok(lo) = u32::from_str_radix(&hex2, 16) {
                                    if (0xDC00..0xE000).contains(&lo) {
                                        code = 0x10000 + ((code - 0xD800) << 10) + (lo - 0xDC00);
                                        self.pos += 6;
                                    }
                                }
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err("Invalid JSON escape.".to_string()),
                    }
                }
                c if (c as u32) < 0x20 => return Err("Control character in JSON string.".to_string()),
                other => out.push(other),
            }
        }
        Ok(out)
    }
}
fn parse_json_result(text: &str) -> Result<Json, String> {
    if text.len() > 4_000_000 {
        return Err("JSON input is too large.".to_string());
    }
    let mut p = Parser { chars: text.chars().collect(), pos: 0, depth: 0 };
    let value = p.value()?;
    p.ws();
    if p.pos != p.chars.len() {
        return Err("Trailing data after JSON value.".to_string());
    }
    Ok(value)
}
fn parse_json(text: &str) -> Json {
    // Internal state files and engine output: invalid data reads as empty
    // instead of crashing. Request bodies use parse_json_result instead.
    parse_json_result(text).unwrap_or(Json::Null)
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

// ---------- Shared safety helpers ----------
// Lock without panicking if another thread panicked while holding it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
// Background child processes must not flash a console window on Windows.
fn command<S: AsRef<std::ffi::OsStr>>(program: S) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}
// Atomic state write: temp file in the same folder, fsync, rename over.
// State and secrets get owner-only permissions on Unix.
fn write_state_file(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {}", parent.display(), e))?;
        }
    }
    let tmp = path.with_extension(format!("tmp-{}", make_token()));
    {
        let mut f = File::create(&tmp).map_err(|e| format!("Could not write {}: {}", tmp.display(), e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    {
        // MoveFileExW with REPLACE_EXISTING keeps the swap atomic on Windows.
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" { fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32; }
        let from: Vec<u16> = tmp.as_os_str().encode_wide().chain([0]).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0x1 | 0x8) };
        if ok == 0 {
            let _ = fs::remove_file(&tmp);
            return Err(format!("Could not replace {}", path.display()));
        }
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Could not replace {}: {}", path.display(), e)
        })
    }
}
// 32 bytes from the operating system random source, hex encoded.
fn os_random_hex() -> String {
    let mut buf = [0u8; 32];
    #[cfg(unix)]
    {
        if let Ok(mut f) = File::open("/dev/urandom") {
            if f.read_exact(&mut buf).is_ok() {
                return buf.iter().map(|b| format!("{:02x}", b)).collect();
            }
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(alg: *mut std::ffi::c_void, buf: *mut u8, len: u32, flags: u32) -> i32;
        }
        // BCRYPT_USE_SYSTEM_PREFERRED_RNG = 0x2, algorithm handle may be null.
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), 32, 0x2) };
        if status == 0 {
            return buf.iter().map(|b| format!("{:02x}", b)).collect();
        }
    }
    // Last-resort fallback (should never happen on supported systems):
    // mix time, pid and a process counter through SHA-256.
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let seed = format!("{}-{}-{}", now_epoch_secs(), std::process::id(), n);
    sha256_hex(seed.as_bytes())
}
fn make_token() -> String {
    os_random_hex()
}
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() { return false; }
    let mut diff = 0u8;
    for i in 0..a.len() { diff |= a[i] ^ b[i]; }
    diff == 0
}

// ---------- Utilities ----------
// Local time zone of the user's own computer, read from the operating
// system at call time (no timezone crate): localtime_r on Linux/macOS,
// GetTimeZoneInformation on Windows. The offset therefore follows the
// machine setting and daylight saving time automatically.
struct LocalTz {
    name: String,
    offset_secs: i64,
}
fn format_utc_offset(offset_secs: i64) -> String {
    let sign = if offset_secs < 0 { "-" } else { "+" };
    let a = offset_secs.abs();
    if a % 3600 == 0 {
        format!("UTC{}{}", sign, a / 3600)
    } else {
        format!("UTC{}{}:{:02}", sign, a / 3600, (a % 3600) / 60)
    }
}
#[cfg(unix)]
fn local_tz() -> LocalTz {
    #[repr(C)]
    struct Tm {
        tm_sec: i32, tm_min: i32, tm_hour: i32, tm_mday: i32, tm_mon: i32,
        tm_year: i32, tm_wday: i32, tm_yday: i32, tm_isdst: i32,
        tm_gmtoff: i64,
        tm_zone: *const std::os::raw::c_char,
    }
    extern "C" { fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm; }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let mut tm = Tm { tm_sec:0, tm_min:0, tm_hour:0, tm_mday:0, tm_mon:0, tm_year:0, tm_wday:0, tm_yday:0, tm_isdst:0, tm_gmtoff:0, tm_zone: std::ptr::null() };
    let ok = unsafe { !localtime_r(&now, &mut tm).is_null() };
    let offset_secs = if ok { tm.tm_gmtoff } else { 0 };
    // Prefer the IANA name (Asia/Ho_Chi_Minh) from TZ or /etc/localtime;
    // fall back to the abbreviation (ICT, CET, EST...) from the OS.
    let mut name = String::new();
    if let Ok(tz) = std::env::var("TZ") {
        let t = tz.trim().trim_start_matches(':');
        if t.contains('/') { name = t.to_string(); }
    }
    if name.is_empty() {
        if let Ok(target) = fs::read_link("/etc/localtime") {
            let t = target.to_string_lossy().replace('\\', "/");
            if let Some(idx) = t.find("zoneinfo/") {
                name = t[idx + "zoneinfo/".len()..].to_string();
            }
        }
    }
    if name.is_empty() && ok && !tm.tm_zone.is_null() {
        name = unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) }.to_string_lossy().to_string();
    }
    if name.is_empty() { name = format_utc_offset(offset_secs); }
    LocalTz { name, offset_secs }
}
#[cfg(windows)]
fn local_tz() -> LocalTz {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SystemTimeW { year: u16, month: u16, day_of_week: u16, day: u16, hour: u16, minute: u16, second: u16, milliseconds: u16 }
    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTimeW,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTimeW,
        daylight_bias: i32,
    }
    extern "system" { fn GetTimeZoneInformation(tzi: *mut TimeZoneInformation) -> u32; }
    let empty = SystemTimeW { year:0, month:0, day_of_week:0, day:0, hour:0, minute:0, second:0, milliseconds:0 };
    let mut tzi = TimeZoneInformation { bias:0, standard_name:[0;32], standard_date:empty, standard_bias:0, daylight_name:[0;32], daylight_date:empty, daylight_bias:0 };
    let kind = unsafe { GetTimeZoneInformation(&mut tzi) };
    // kind: 1 = standard time, 2 = daylight saving time, 0/other = unknown.
    let extra = if kind == 2 { tzi.daylight_bias } else { tzi.standard_bias };
    let offset_secs = -((tzi.bias + extra) as i64) * 60;
    let raw = if kind == 2 { &tzi.daylight_name } else { &tzi.standard_name };
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let mut name = String::from_utf16_lossy(&raw[..end]).trim().to_string();
    if name.is_empty() { name = format_utc_offset(offset_secs); }
    LocalTz { name, offset_secs }
}
#[cfg(not(any(unix, windows)))]
fn local_tz() -> LocalTz { LocalTz { name: "UTC".to_string(), offset_secs: 0 } }
fn timezone_json() -> String {
    let tz = local_tz();
    format!("{{\"name\":{},\"offset_secs\":{},\"utc_offset\":{}}}", js(&tz.name), tz.offset_secs, js(&format_utc_offset(tz.offset_secs)))
}
// Pure conversion so tests can check any offset: returns
// (stamp YYYYMMDD-HHMMSS, date YYYYMMDD, hour, minute, weekday 0=Sun, day).
fn local_parts(epoch_secs: i64, offset_secs: i64) -> (String, String, i64, i64, i64, i64) {
    let secs = epoch_secs + offset_secs;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let stamp = format!("{:04}{:02}{:02}-{:02}{:02}{:02}", y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60);
    let date = format!("{:04}{:02}{:02}", y, m, d);
    let weekday = (days + 4).rem_euclid(7); // 1970-01-01 was a Thursday
    (stamp, date, rem / 3600, (rem % 3600) / 60, weekday, d as i64)
}
fn now_epoch_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
fn now_stamp_local() -> String {
    // Snapshot version folders and logs are named in local computer time.
    local_parts(now_epoch_secs(), local_tz().offset_secs).0
}
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    // Howard Hinnant algorithm, z = days since 1970-01-01.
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
    if s.to_lowercase().starts_with("http://") || s.to_lowercase().starts_with("https://") {
        return false;
    }
    // name://path is a remote too (gdrive:// is its root); only web URLs
    // are excluded above.
    if let Some(idx) = s.find(':') {
        if idx <= 1 {
            return false; // Windows drive C:\...
        }
        let name = &s[..idx];
        return name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' || c == ',' || c == '=');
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
// One normalization for every safety check (drive root, vault, agent
// policy): unify slashes, drop "." segments, resolve ".." lexically, and
// compare remote names / Windows drive letters case-insensitively.
// Returns (prefix, segments, case_insensitive). Prefix is "remote:name:",
// "drive:d:", "unc://server/share", "/" for POSIX absolute, "" for relative.
fn normalize_any(path: &str) -> (String, Vec<String>, bool) {
    let raw = path.trim().replace('\\', "/");
    let (prefix, rest, ci) = if is_remote_path(&raw) {
        let idx = raw.find(':').unwrap();
        (format!("remote:{}:", raw[..idx].split(',').next().unwrap_or("").to_lowercase()), raw[idx + 1..].to_string(), true)
    } else if raw.len() >= 2 && raw.as_bytes()[1] == b':' && raw.as_bytes()[0].is_ascii_alphabetic() {
        (format!("drive:{}:", (raw.as_bytes()[0] as char).to_ascii_lowercase()), raw[2..].to_string(), true)
    } else if let Some(unc) = raw.strip_prefix("//") {
        let mut it = unc.splitn(3, '/');
        let server = it.next().unwrap_or("").to_lowercase();
        let share = it.next().unwrap_or("").to_lowercase();
        (format!("unc://{}/{}", server, share), it.next().unwrap_or("").to_string(), true)
    } else if raw.starts_with('/') {
        ("/".to_string(), raw.clone(), cfg!(windows))
    } else {
        (String::new(), raw.clone(), false)
    };
    let mut parts: Vec<String> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => { parts.pop(); }
            other => parts.push(if ci { other.to_lowercase() } else { other.to_string() }),
        }
    }
    (prefix, parts, ci)
}
fn normalize_key(path: &str) -> String {
    let (prefix, parts, _) = normalize_any(path);
    if prefix == "/" {
        format!("/{}", parts.join("/"))
    } else if prefix.is_empty() {
        parts.join("/")
    } else {
        format!("{}/{}", prefix, parts.join("/"))
    }
}
// Inline backend syntax (:local:/, name,opt=value:) must never be a
// destination: it can point anywhere without a configured store.
fn invalid_dest_syntax(dest: &str) -> bool {
    let d = dest.trim();
    if d.starts_with(':') { return true; }
    if let Some(colon) = d.find(':') {
        let before = &d[..colon];
        if before.contains(',') || before.contains('=') { return true; }
    }
    false
}
fn dest_is_root(dest: &str) -> bool {
    let d = dest.trim();
    if d.is_empty() || invalid_dest_syntax(d) { return true; }
    let (prefix, parts, _) = normalize_any(d);
    if !parts.is_empty() {
        // A symlink/junction pointing at a filesystem root is still a root.
        if prefix == "/" || prefix.starts_with("drive:") {
            if let Ok(canon) = fs::canonicalize(d) {
                if canon.parent().is_none() { return true; }
            }
        }
        return false;
    }
    // No segments left: remote root, drive root (D:, D:\, D:\.), POSIX
    // root (/, /., //, /home/..), UNC share root, or a relative "." / ".."
    // that resolves to the current folder. All are unsafe sync targets.
    true
}
fn quote_arg(a: &str) -> String {
    if a.is_empty() || a.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", a.replace('"', "\\\""))
    } else {
        a.to_string()
    }
}

// ---------- Queue state ----------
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
    vault_child: Mutex<Option<Child>>,
    vault_path: PathBuf,
    accounts_path: PathBuf,
    discord_stores_path: PathBuf,
    discord_manifest_path: PathBuf,
    backup_path: PathBuf,
    agent_token: String,
    data_dir: PathBuf,
    state_lock: Mutex<()>,
    launch_code: Mutex<String>,
    launch_path: PathBuf,
    backup_running: Mutex<Vec<String>>,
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
    let out = command(rclone)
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

// ---------- Build the engine command for one pair ----------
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
    if invalid_dest_syntax(&dest_raw) {
        return Err("Blocked: inline backend destinations (starting with ':' or containing options before ':') are not allowed. Connect a store first, then use its name.".to_string());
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
        // Folder link: read through a connected Drive (read-only works).
        // No shared API key is embedded in the app.
        let via = job.get("via_remote").map(|v| v.as_str()).unwrap_or("").trim().to_string();
        if via.is_empty() {
            return Err("A Drive folder link needs a connected Drive to read it (read-only works). Connect a Drive first, then choose it in “Drive used to read the link”.".to_string());
        }
        extra_flags.push(format!("--drive-root-folder-id={}", id));
        return finish_transfer_args(format!("{}:", via), dest_raw, &mode, dry, checksum, exclude_secrets, transfers, &speed, extra_flags);
    }
    finish_transfer_args(source_raw, dest_raw, &mode, dry, checksum, exclude_secrets, transfers, &speed, extra_flags)
}

#[allow(clippy::too_many_arguments)]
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
        let backup = join_path(&dest, &format!("versions/{}", now_stamp_local()));
        args.push(format!("--backup-dir={}", backup));
    }
    if checksum {
        args.push("--checksum".to_string());
    }
    args.push("--server-side-across-configs".to_string());
    args.push(format!("--transfers={}", transfers));
    // Speed profiles: many small files need checkers, large files need chunks.
    // Chunk size times transfers is buffer RAM; fastest keeps 128M x 8.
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

// A single-file Drive link can save Google's HTML confirmation page
// instead of the file. Detect that so the job reports an error, not done.
fn drive_link_saved_html(shared: &Shared, dest: &str) -> bool {
    let looks_html = |text: &str| {
        let head = text.trim_start().to_lowercase();
        head.starts_with("<!doctype html") || head.starts_with("<html")
    };
    if is_remote_path(dest) {
        if let Ok(text) = run_capture(&shared.rclone, &["lsjson", dest]) {
            let items = parse_json(text.trim()).as_arr();
            return items.iter().any(|i| {
                i.get("MimeType").map(|v| v.as_str()).unwrap_or("") == "text/html"
            });
        }
        return false;
    }
    let path = Path::new(dest);
    let check_file = |f: &Path| -> bool {
        let mut buf = [0u8; 512];
        match File::open(f).and_then(|mut fh| fh.read(&mut buf)) {
            Ok(n) => looks_html(&String::from_utf8_lossy(&buf[..n])),
            Err(_) => false,
        }
    };
    if path.is_file() {
        return check_file(path);
    }
    if path.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
            for e in entries.flatten() {
                if let Ok(m) = e.metadata() {
                    if m.is_file() {
                        let t = m.modified().unwrap_or(UNIX_EPOCH);
                        if newest.as_ref().map(|(nt, _)| t > *nt).unwrap_or(true) {
                            newest = Some((t, e.path()));
                        }
                    }
                }
            }
            if let Some((_, f)) = newest {
                return check_file(&f);
            }
        }
    }
    false
}
fn run_queue(shared: Arc<Shared>, inputs: Vec<Json>, allow_vault_write: bool) {
    {
        let mut q = lock(&shared.queue);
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
    prune_logs(&shared.log_dir);
    for idx in 0..inputs.len() {
        if lock(&shared.queue).stop_requested {
            let mut q = lock(&shared.queue);
            for j in q.jobs.iter_mut().skip(idx) {
                j.status = "stopped".to_string();
            }
            break;
        }
        let log_path = shared
            .log_dir
            .join(format!("job-{}-{}.log", now_stamp_local(), idx + 1));
        // Manual and agent jobs may never write into the read-only vault;
        // only scheduled backup profiles (flagged internally) may.
        if !allow_vault_write {
            let dest = inputs[idx].get("dest").map(|v| v.as_str()).unwrap_or("");
            if let Err(e) = guard_vault_write(&shared, dest) {
                let _ = fs::write(&log_path, format!("BLOCKED: {}\n", e));
                let mut q = lock(&shared.queue);
                q.jobs[idx].status = "error".to_string();
                q.jobs[idx].log_path = log_path.to_string_lossy().to_string();
                q.jobs[idx].command = e;
                continue;
            }
        }
        let args = match build_job_args(&inputs[idx]) {
            Ok(a) => a,
            Err(e) => {
                let _ = fs::write(&log_path, format!("CONFIGURATION ERROR: {}\n", e));
                let mut q = lock(&shared.queue);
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
            let mut q = lock(&shared.queue);
            q.jobs[idx].status = "running".to_string();
            q.jobs[idx].log_path = log_path.to_string_lossy().to_string();
            q.jobs[idx].command = display.clone();
        }
        let log_file = match File::create(&log_path) {
            Ok(f) => f,
            Err(e) => {
                let mut q = lock(&shared.queue);
                q.jobs[idx].status = "error".to_string();
                q.jobs[idx].command = format!("{} | could not create log: {}", display, e);
                continue;
            }
        };
        let _ = writeln!(&log_file, "$ {}", display);
        let log_err = match log_file.try_clone() {
            Ok(f) => f,
            Err(_) => {
                let mut q = lock(&shared.queue);
                q.jobs[idx].status = "error".to_string();
                continue;
            }
        };
        let child = command(&shared.rclone)
            .args(&args)
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err))
            .spawn();
        let child = match child {
            Ok(c) => c,
            Err(e) => {
                let _ = fs::write(&log_path, format!("Could not run the transfer engine: {}\n", e));
                let mut q = lock(&shared.queue);
                q.jobs[idx].status = "error".to_string();
                continue;
            }
        };
        *lock(&shared.child) = Some(child);
        let exit_code: Option<i32>;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let mut guard = lock(&shared.child);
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
        let mut exit_code = exit_code;
        if exit_code == Some(0) {
            let src = inputs[idx].get("source").map(|v| v.as_str()).unwrap_or("");
            let dst = inputs[idx].get("dest").map(|v| v.as_str()).unwrap_or("");
            if extract_drive_link(src).map(|(k, _)| k) == Some("file")
                && drive_link_saved_html(&shared, dst)
            {
                exit_code = Some(1);
                if let Ok(mut f) = fs::OpenOptions::new().append(true).open(&log_path) {
                    let _ = writeln!(f, "ERROR: Google returned a confirmation web page instead of the file (large-file virus-scan page). Nothing usable was downloaded; connect the Drive and copy the file from the store instead.");
                }
            }
        }
        let stopped = lock(&shared.queue).stop_requested;
        let mut q = lock(&shared.queue);
        q.jobs[idx].exit_code = exit_code;
        q.jobs[idx].status = if stopped && exit_code != Some(0) {
            "stopped".to_string()
        } else if exit_code == Some(0) {
            "done".to_string()
        } else {
            "error".to_string()
        };
    }
    let mut q = lock(&shared.queue);
    q.running = false;
}

// ---------- Size inspection ----------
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
    items.sort_by_key(|b| std::cmp::Reverse(b.2));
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
    items.sort_by_key(|b| std::cmp::Reverse(b.2));
    Ok(items_json(total, count, &items, about.trim()))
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
        "{{\"ok\":true,\"version\":{},\"rclone\":{},\"rclone_path\":{},\"config_path\":{},\"data_dir\":{},\"os\":{},\"timezone\":{},\"remotes\":[{}]}}",
        js(VERSION),
        js(&version),
        js(&shared.rclone.to_string_lossy()),
        js(&config),
        js(&shared.data_dir.to_string_lossy()),
        js(std::env::consts::OS),
        timezone_json(),
        remotes.iter().map(|r| js(r)).collect::<Vec<_>>().join(",")
    )
}
fn read_log_tail(path: &Path, max_bytes: u64) -> String {
    let mut f = match File::open(path) { Ok(f) => f, Err(_) => return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max_bytes {
        let _ = f.seek(SeekFrom::Start(len - max_bytes));
    }
    let mut buf = Vec::new();
    let _ = f.take(max_bytes).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).to_string()
}
// Keep the newest 200 job logs and rotate the audit log past 5 MB.
fn prune_logs(log_dir: &Path) {
    if let Ok(entries) = fs::read_dir(log_dir) {
        let mut logs: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("job-"))
            .filter_map(|e| e.metadata().ok().and_then(|m| m.modified().ok()).map(|t| (t, e.path())))
            .collect();
        logs.sort();
        while logs.len() > 200 {
            let (_, path) = logs.remove(0);
            let _ = fs::remove_file(path);
        }
    }
    let audit = log_dir.join("agent-audit.log");
    if fs::metadata(&audit).map(|m| m.len()).unwrap_or(0) > 5_000_000 {
        let _ = fs::rename(&audit, log_dir.join("agent-audit.log.1"));
    }
}
fn jobs_json(shared: &Shared) -> String {
    let (running, jobs) = {
        let q = lock(&shared.queue);
        (q.running, q.jobs.clone())
    };
    let arr: Vec<String> = jobs
        .iter()
        .map(|j| {
            let log = if j.log_path.is_empty() {
                String::new()
            } else {
                read_log_tail(Path::new(&j.log_path), 256 * 1024)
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
        return Err("Drive names may only contain plain letters, digits, hyphens or underscores. Example: main-store, backup-store.".to_string());
    }
    if list_remotes(&shared.rclone).iter().any(|r| r.eq_ignore_ascii_case(&name)) {
        return Err(format!("A Drive named “{}” already exists. Choose another name.", name));
    }
    let email = body.get("email").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    check_duplicate_email(shared, &name, &email, body.get("confirm_duplicate").map(|v| v.as_bool()).unwrap_or(false))?;
    if !email.is_empty() { declare_account_email(shared, &name, &email)?; }
    let scope = if readonly { "scope=drive.readonly" } else { "scope=drive" };
    let rclone_disp = shared.rclone.to_string_lossy().to_string();
    if cfg!(windows) {
        let bat = std::env::temp_dir().join(format!("adam-drivika-connect-{}.bat", name));
        let content = format!(
            "@echo off\r\nchcp 65001 >nul\r\necho Connecting Google Drive: {}\r\necho Your browser will open the Google sign-in page. Sign in there; the app never sees your password.\r\necho.\r\n\"{}\" config create {} drive {}\r\necho.\r\necho When done, close this window, return to Adam Drivika and reload the page.\r\npause\r\ndel \"%~f0\"\r\n",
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
        // Linux: try a terminal, else return the command to run manually.
        let cmdline = format!("{} config create {} drive {}", quote_arg(&rclone_disp), name, scope);
        for term in ["xterm", "gnome-terminal", "konsole"] {
            let spawned = if term == "gnome-terminal" {
                Command::new(term).args(["--", "bash", "-lc", &format!("{}; read -p 'Press Enter to close' _", cmdline)]).spawn()
            } else {
                Command::new(term).args(["-e", "bash", "-lc", &format!("{}; read -p 'Press Enter to close' _", cmdline)]).spawn()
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

// Cloud providers the user can pick besides Google Drive. The engine type is
// the exact backend name; sign-in is interactive OAuth on the provider page,
// no required parameters (checked against the bundled engine help).
fn cloud_provider_label(provider: &str) -> Option<&'static str> {
    match provider {
        "onedrive" => Some("Microsoft OneDrive"),
        "dropbox" => Some("Dropbox"),
        "box" => Some("Box"),
        _ => None,
    }
}

fn connect_cloud(shared: &Shared, body: &Json) -> Result<String, String> {
    let name = body.get("name").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let provider = body.get("provider").map(|v| v.as_str()).unwrap_or("").trim().to_lowercase();
    let label = cloud_provider_label(&provider)
        .ok_or_else(|| "Choose a provider: onedrive, dropbox or box.".to_string())?;
    if name.is_empty()
        || name.len() > 40
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("Store names may only contain plain letters, digits, hyphens or underscores. Example: main-store, backup-store.".to_string());
    }
    if list_remotes(&shared.rclone).iter().any(|r| r.eq_ignore_ascii_case(&name)) {
        return Err(format!("A store named \u{201c}{}\u{201d} already exists. Choose another name.", name));
    }
    let email = body.get("email").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    check_duplicate_email(shared, &name, &email, body.get("confirm_duplicate").map(|v| v.as_bool()).unwrap_or(false))?;
    if !email.is_empty() { declare_account_email(shared, &name, &email)?; }
    let rclone_disp = shared.rclone.to_string_lossy().to_string();
    let hint = if provider == "onedrive" {
        " After sign-in, choose your OneDrive (personal or business) in the window if asked."
    } else { "" };
    if cfg!(windows) {
        let bat = std::env::temp_dir().join(format!("adam-drivika-connect-{}.bat", name));
        let content = format!(
            "@echo off\r\nchcp 65001 >nul\r\necho Connecting {}: {}\r\necho Your browser will open the {} sign-in page. Sign in there; the app never sees your password.\r\necho.\r\n\"{}\" config create {} {}\r\necho.\r\necho When done, close this window, return to Adam Drivika and reload the page.\r\npause\r\ndel \"%~f0\"\r\n",
            label, name, label, rclone_disp, name, provider
        );
        fs::write(&bat, content).map_err(|e| e.to_string())?;
        Command::new("cmd")
            .args(["/c", "start", "", &bat.to_string_lossy()])
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "{{\"ok\":true,\"message\":{}}}",
            js(&format!("Connection window opened. Sign in to {} in your browser,{} then come back and reload this page.", label, hint))
        ))
    } else {
        let cmdline = format!("{} config create {} {}", quote_arg(&rclone_disp), name, provider);
        for term in ["xterm", "gnome-terminal", "konsole"] {
            let spawned = if term == "gnome-terminal" {
                Command::new(term).args(["--", "bash", "-lc", &format!("{}; read -p 'Press Enter to close' _", cmdline)]).spawn()
            } else {
                Command::new(term).args(["-e", "bash", "-lc", &format!("{}; read -p 'Press Enter to close' _", cmdline)]).spawn()
            };
            if spawned.is_ok() {
                return Ok(format!(
                    "{{\"ok\":true,\"message\":{}}}",
                    js(&format!("Connection window opened. Sign in to {} in your browser,{} then come back and reload this page.", label, hint))
                ));
            }
        }
        Ok(format!(
            "{{\"ok\":true,\"message\":{}}}",
            js(&format!("Run this command in a terminal: {}", cmdline))
        ))
    }
}

fn engine_config_is_encrypted(text: &str) -> bool {
    // rclone config encryption markers.
    text.contains("RCLONE_ENCRYPT_V0:")
        || text.lines().take(3).any(|l| l.trim().eq_ignore_ascii_case("# Encrypted rclone configuration File"))
}
fn persist_telegram_credentials(shared: &Shared, name: &str, api_id: &str, api_hash: &str) -> Result<(), String> {
    // Locate the engine config file, then insert/update the [name] section
    // with type/api_id/api_hash. Verified against the bundled engine:
    // values supplied only via environment are NOT saved by config create,
    // while a section written this way is read back (config redacted shows
    // api_id/api_hash) and `config reconnect name:` then asks for the phone.
    let out = run_capture(&shared.rclone, &["config", "file"]).unwrap_or_default();
    let config_path = out.lines().map(|l| l.trim()).rfind(|l| !l.is_empty()).map(PathBuf::from)
        .ok_or_else(|| "Could not locate the engine configuration file.".to_string())?;
    let existing = fs::read_to_string(&config_path).unwrap_or_default();
    if engine_config_is_encrypted(&existing) {
        return Err("Your engine configuration file is encrypted, so Adam Drivika will not write Telegram credentials into it as plain text. Unlock or decrypt the configuration first (rclone config encryption remove), then connect Telegram again, or create the Telegram store with the engine directly.".to_string());
    }
    let mut lines: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut section_found = false;
    let mut wrote_id = false;
    let mut wrote_hash = false;
    let mut wrote_type = false;
    for line in existing.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            if in_section {
                if !wrote_type { lines.push("type = telegram".to_string()); }
                if !wrote_id { lines.push(format!("api_id = {}", api_id)); }
                if !wrote_hash { lines.push(format!("api_hash = {}", api_hash)); }
            }
            in_section = t[1..t.len() - 1].trim().eq_ignore_ascii_case(name);
            if in_section { section_found = true; wrote_id = false; wrote_hash = false; wrote_type = false; }
            lines.push(line.to_string());
            continue;
        }
        if in_section {
            if let Some((k, _)) = t.split_once('=') {
                match k.trim() {
                    "api_id" => { lines.push(format!("api_id = {}", api_id)); wrote_id = true; continue; }
                    "api_hash" => { lines.push(format!("api_hash = {}", api_hash)); wrote_hash = true; continue; }
                    "type" => { wrote_type = true; }
                    _ => {}
                }
            }
        }
        lines.push(line.to_string());
    }
    if in_section {
        if !wrote_type { lines.push("type = telegram".to_string()); }
        if !wrote_id { lines.push(format!("api_id = {}", api_id)); }
        if !wrote_hash { lines.push(format!("api_hash = {}", api_hash)); }
    }
    if !section_found {
        if !lines.is_empty() && !lines.last().map(|l| l.trim().is_empty()).unwrap_or(true) {
            lines.push(String::new());
        }
        lines.push(format!("[{}]", name));
        lines.push("type = telegram".to_string());
        lines.push(format!("api_id = {}", api_id));
        lines.push(format!("api_hash = {}", api_hash));
    }
    write_state_file(&config_path, &format!("{}\n", lines.join("\n")))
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
    let email = body.get("email").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    check_duplicate_email(shared, &name, &email, body.get("confirm_duplicate").map(|v| v.as_bool()).unwrap_or(false))?;
    if !email.is_empty() { declare_account_email(shared, &name, &email)?; }
    let rclone_disp = shared.rclone.to_string_lossy().to_string();
    // Persist api_id/api_hash into the engine config file directly (the
    // engine does not save values that only arrive via environment, which
    // left the store unusable after connecting). No secret touches a
    // command line or a leftover temp file; the config file is owner-only.
    persist_telegram_credentials(shared, &name, &api_id, &api_hash)?;
    if cfg!(windows) {
        let bat = std::env::temp_dir().join(format!("adam-connect-telegram-{}.bat", name));
        let content = format!("@echo off\r\nchcp 65001 >nul\r\necho Connecting Telegram as a spare store: {}\r\necho Enter your phone number in international format (for example +84...), the code Telegram sends you, and your two-step password if you have one.\r\necho.\r\n\"{}\" config reconnect {}:\r\necho.\r\necho When done, close this window, return to Adam Drivika and reload the page.\r\npause\r\ndel \"%~f0\"\r\n", name, rclone_disp, name);
        fs::write(&bat, content).map_err(|e| e.to_string())?;
        Command::new("cmd").args(["/c", "start", "", &bat.to_string_lossy()])
            .spawn().map_err(|e| e.to_string())?;
        Ok(format!("{{\"ok\":true,\"message\":{}}}", js("Telegram connection window opened. Enter your phone number in international format, the code Telegram sends you, and your two-step password if you have one. Then come back and reload this page.")))
    } else {
        let cmdline = format!("{} config reconnect {}:", quote_arg(&rclone_disp), name);
        for term in ["xterm", "gnome-terminal", "konsole"] {
            let spawned = if term == "gnome-terminal" {
                Command::new(term).args(["--", "bash", "-lc", &format!("{}; read -p 'Press Enter to close' _", cmdline)])
                    .spawn()
            } else {
                Command::new(term).args(["-e", "bash", "-lc", &format!("{}; read -p 'Press Enter to close' _", cmdline)])
                    .spawn()
            };
            if spawned.is_ok() {
                return Ok(format!("{{\"ok\":true,\"message\":{}}}", js("Telegram connection window opened. Enter your phone number in international format, the code Telegram sends you, and your two-step password if you have one.")));
            }
        }
        Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&format!(
            "Run this in a terminal to finish connecting Telegram: {}",
            cmdline))))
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
            "shutdown" => command("shutdown")
                .args(["/s", "/t", "5", "/c", "Adam Drivika: transfers finished"])
                .spawn(),
            "sleep" => command("rundll32")
                .arg("powrprof.dll,SetSuspendState")
                .args(["0", "1", "0"])
                .spawn(),
            _ => return Err("Invalid power action.".to_string()),
        }
    } else {
        match action {
            "shutdown" => command("systemctl").arg("poweroff").spawn(),
            "sleep" => command("systemctl").arg("suspend").spawn(),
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
        let out = command("powershell")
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
            if let Ok(out) = command("df").args(["-kP", &d]).output() {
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
fn provider_label(kind: &str, name: &str) -> String {
    match kind {
        "drive" => "Google Drive".to_string(),
        "onedrive" => "OneDrive".to_string(),
        "dropbox" => "Dropbox".to_string(),
        "box" => "Box".to_string(),
        "telegram" => "Telegram".to_string(),
        "combine" => "Virtual drive".to_string(),
        "" if name == "adam-virtual" => "Virtual drive".to_string(),
        "" => "Connected store".to_string(),
        other => other.to_string(),
    }
}
fn remote_types(rclone: &Path) -> std::collections::HashMap<String, String> {
    // listremotes --long prints "name: type" per line.
    let mut map = std::collections::HashMap::new();
    if let Ok(t) = run_capture(rclone, &["listremotes", "--long"]) {
        for line in t.lines() {
            if let Some((name, kind)) = line.split_once(':') {
                map.insert(name.trim().to_string(), kind.trim().to_string());
            }
        }
    }
    map
}
fn capacity_json(shared: &Arc<Shared>) -> Result<String, String> {
    // Storage manages connected online stores only: capacity reported by each
    // provider, masked account, role and connection status. Local disks stay
    // on This PC / File Explorer for choosing sources and destinations; the
    // operating system manages local disks and installed apps.
    let remotes = list_remotes(&shared.rclone);
    let types = remote_types(&shared.rclone);
    let declared = load_accounts(shared);
    let mut rows = Vec::new();
    let (mut total, mut used, mut free) = (0f64, 0f64, 0f64);
    for r in &remotes {
        let out = run_capture(&shared.rclone, &["about", &format!("{}:", r), "--json"]).unwrap_or_default();
        let j = parse_json(&out);
        let get = |k: &str| j.get(k).map(|v| v.as_f64()).unwrap_or(-1.0);
        let (t, u, f) = (get("total"), get("used"), get("free"));
        // The combined virtual drive re-counts its member stores; never add
        // it into the measured total.
        if r != "adam-virtual" {
            if t > 0.0 { total += t; }
            if u > 0.0 { used += u; }
            if f > 0.0 { free += f; }
        }
        let masked = declared.iter().find(|a| a.name.eq_ignore_ascii_case(r))
            .map(|a| a.masked_email.clone()).unwrap_or_default();
        let kind = types.get(r).map(|x| x.as_str()).unwrap_or("");
        let role = if r == "adam-virtual" { "virtual".to_string() }
            else if kind == "telegram" { "spare".to_string() }
            else { account_role(shared, r, &remotes) };
        rows.push(format!(
            "{{\"name\":{},\"provider\":{},\"masked_email\":{},\"role\":{},\"status\":{},\"total\":{},\"used\":{},\"free\":{},\"trashed\":{}}}",
            js(r), js(&provider_label(kind, r)),
            js(&masked), js(&role),
            js(if t > 0.0 { "connected" } else { "capacity not reported" }),
            t, u, f, get("trashed")
        ));
    }
    for d in load_discord_stores(shared) {
        rows.push(format!(
            "{{\"name\":{},\"provider\":\"Discord\",\"masked_email\":\"\",\"role\":\"spare\",\"status\":\"capacity not reported\",\"total\":-1,\"used\":-1,\"free\":-1,\"trashed\":-1}}",
            js(&d.name)
        ));
    }
    let (vault_source, vault_target) = vault_config(shared);
    if !vault_source.is_empty() {
        rows.push(format!(
            "{{\"name\":{},\"provider\":\"Backup vault\",\"masked_email\":\"\",\"role\":\"backup\",\"status\":{},\"total\":-1,\"used\":-1,\"free\":-1,\"trashed\":-1,\"vault_source\":{},\"vault_target\":{}}}",
            js(if vault_target.is_empty() { "Backup vault" } else { &vault_target }),
            js(if vault_is_mounted(shared) { "mounted read-only" } else { "not mounted" }),
            js(&vault_source), js(&vault_target)
        ));
    }
    Ok(format!(
        "{{\"ok\":true,\"total\":{},\"used\":{},\"free\":{},\"stores\":[{}],\"local\":[{}]}}",
        total, used, free, rows.join(","), local_capacity_rows().join(",")
    ))
}


// ---------- Connected accounts: masked email duplicate check ----------
// The user declares the account email when connecting a store. Only a masked
// form and a SHA-256 hash are stored in accounts.json, never the full email,
// so the app can warn when the main store and the backup store are the same
// account without keeping personal data it does not need.
struct Sha256 { h: [u32; 8], buf: Vec<u8>, len: u64 }
impl Sha256 {
    fn new() -> Self {
        Sha256 { h: [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19], buf: Vec::new(), len: 0 }
    }
    fn compress(h: &mut [u32; 8], chunk: &[u8]) {
        const K: [u32; 64] = [
            0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
            0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
            0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
            0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
            0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
            0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
            0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
            0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2];
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i*4], chunk[i*4+1], chunk[i*4+2], chunk[i*4+3]]);
        }
        for i in 16..64 {
            let s0 = w[i-15].rotate_right(7) ^ w[i-15].rotate_right(18) ^ (w[i-15] >> 3);
            let s1 = w[i-2].rotate_right(17) ^ w[i-2].rotate_right(19) ^ (w[i-2] >> 10);
            w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        h[0]=h[0].wrapping_add(a); h[1]=h[1].wrapping_add(b);
        h[2]=h[2].wrapping_add(c); h[3]=h[3].wrapping_add(d);
        h[4]=h[4].wrapping_add(e); h[5]=h[5].wrapping_add(f);
        h[6]=h[6].wrapping_add(g); h[7]=h[7].wrapping_add(hh);
    }
    fn update(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        if !self.buf.is_empty() {
            let take = (64 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == 64 {
                let block = std::mem::take(&mut self.buf);
                Self::compress(&mut self.h, &block);
            }
        }
        while data.len() >= 64 {
            Self::compress(&mut self.h, &data[..64]);
            data = &data[64..];
        }
        self.buf.extend_from_slice(data);
    }
    fn finalize_hex(mut self) -> String {
        let bitlen = self.len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf.len() != 56 { self.update(&[0]); }
        // Append length without counting it in self.len bookkeeping again:
        let len_bytes = bitlen.to_be_bytes();
        self.buf.extend_from_slice(&len_bytes);
        let block = std::mem::take(&mut self.buf);
        Self::compress(&mut self.h, &block);
        self.h.iter().map(|x| format!("{:08x}", x)).collect()
    }
}
fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}
fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("Could not open {}: {}", path.display(), e))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        h.update(&buf[..n]);
    }
    Ok(h.finalize_hex())
}
fn normalize_email(email: &str) -> String { email.trim().to_lowercase() }
fn valid_email(email: &str) -> bool {
    let e = normalize_email(email);
    let mut parts = e.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(local), Some(domain), None) => {
            !local.is_empty() && domain.contains('.') && !domain.starts_with('.')
                && !domain.ends_with('.') && !e.contains(char::is_whitespace)
        }
        _ => false,
    }
}
fn mask_email(email: &str) -> String {
    let e = normalize_email(email);
    let (local, domain) = e.split_once('@').unwrap_or((&e, ""));
    let chars: Vec<char> = local.chars().collect();
    let masked = if chars.len() > 4 {
        format!("{}{}***{}{}", chars[0], chars[1], chars[chars.len()-2], chars[chars.len()-1])
    } else if !chars.is_empty() {
        format!("{}***", chars[0])
    } else { "***".to_string() };
    if domain.is_empty() { masked } else { format!("{}@{}", masked, domain) }
}
#[derive(Clone)]
struct AccountRec { name: String, masked_email: String, email_hash: String, role: String, updated_at: String }
fn load_accounts(shared: &Shared) -> Vec<AccountRec> {
    let text = fs::read_to_string(&shared.accounts_path).unwrap_or_default();
    if text.trim().is_empty() { return Vec::new(); }
    parse_json(&text).get("accounts").map(|v| v.as_arr()).unwrap_or_default().iter().map(|a| AccountRec {
        name: a.get("name").map(|v| v.as_str().to_string()).unwrap_or_default(),
        masked_email: a.get("masked_email").map(|v| v.as_str().to_string()).unwrap_or_default(),
        email_hash: a.get("email_hash").map(|v| v.as_str().to_string()).unwrap_or_default(),
        role: a.get("role").map(|v| v.as_str().to_string()).unwrap_or_else(|| "unknown".to_string()),
        updated_at: a.get("updated_at").map(|v| v.as_str().to_string()).unwrap_or_default(),
    }).filter(|a| !a.name.is_empty()).collect()
}
fn save_accounts(shared: &Shared, accounts: &[AccountRec]) {
    let rows: Vec<String> = accounts.iter().map(|a| format!(
        "{{\"name\":{},\"masked_email\":{},\"email_hash\":{},\"role\":{},\"updated_at\":{}}}",
        js(&a.name), js(&a.masked_email), js(&a.email_hash), js(&a.role), js(&a.updated_at)
    )).collect();
    if let Err(e) = write_state_file(&shared.accounts_path, &format!("{{\"accounts\":[{}]}}", rows.join(","))) {
        eprintln!("Adam Drivika: could not save accounts: {}", e);
    }
}
fn remote_of_path(path: &str) -> String {
    let p = path.trim();
    match p.find(':') {
        Some(i) if i > 1 && p[..i].chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => p[..i].to_string(),
        _ => String::new(),
    }
}
fn account_role(shared: &Shared, remote: &str, remotes: &[String]) -> String {
    let list: Vec<&String> = remotes.iter().filter(|r| *r != "adam-virtual").collect();
    let main = list.first().map(|s| s.as_str()).unwrap_or("");
    let (vault_source, _) = vault_config(shared);
    let vault_remote = remote_of_path(&vault_source);
    if !main.is_empty() && remote.eq_ignore_ascii_case(main) { return "main".to_string(); }
    if !vault_remote.is_empty() && remote.eq_ignore_ascii_case(&vault_remote) { return "backup".to_string(); }
    if list.get(1).map(|s| s.as_str()) == Some(remote) { return "backup".to_string(); }
    "unknown".to_string()
}
fn declare_account_email(shared: &Shared, remote: &str, email: &str) -> Result<(), String> {
    let _state_guard = lock(&shared.state_lock);
    if !valid_email(email) {
        return Err("That account email does not look valid. Example: you@gmail.com".to_string());
    }
    let mut accounts = load_accounts(shared);
    let remotes = list_remotes(&shared.rclone);
    let role = account_role(shared, remote, &remotes);
    let rec = AccountRec {
        name: remote.to_string(),
        masked_email: mask_email(email),
        email_hash: sha256_hex(normalize_email(email).as_bytes()),
        role,
        updated_at: now_stamp_local(),
    };
    match accounts.iter_mut().find(|a| a.name.eq_ignore_ascii_case(remote)) {
        Some(old) => *old = rec,
        None => accounts.push(rec),
    }
    save_accounts(shared, &accounts);
    Ok(())
}
fn duplicate_account_of(shared: &Shared, remote: &str, email: &str) -> Option<String> {
    if email.trim().is_empty() || !valid_email(email) { return None; }
    let hash = sha256_hex(normalize_email(email).as_bytes());
    load_accounts(shared).into_iter()
        .find(|a| !a.name.eq_ignore_ascii_case(remote) && a.email_hash == hash)
        .map(|a| a.name)
}
fn check_duplicate_email(shared: &Shared, remote: &str, email: &str, confirmed: bool) -> Result<(), String> {
    if !email.trim().is_empty() && !valid_email(email) {
        return Err("That account email does not look valid. Example: you@gmail.com".to_string());
    }
    if !confirmed {
        if let Some(other) = duplicate_account_of(shared, remote, email) {
            return Err(format!("DUPLICATE_ACCOUNT:{}", other));
        }
    }
    Ok(())
}
fn accounts_json(shared: &Shared) -> String {
    let remotes = list_remotes(&shared.rclone);
    let declared = load_accounts(shared);
    let mut names: Vec<String> = remotes.iter().filter(|r| *r != "adam-virtual").cloned().collect();
    for a in &declared {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&a.name)) { names.push(a.name.clone()); }
    }
    let rows: Vec<String> = names.iter().map(|name| {
        let rec = declared.iter().find(|a| a.name.eq_ignore_ascii_case(name));
        let (masked, hash, updated) = match rec {
            Some(a) => (a.masked_email.clone(), a.email_hash.clone(), a.updated_at.clone()),
            None => (String::new(), String::new(), String::new()),
        };
        let dup_with = if hash.is_empty() { String::new() } else {
            declared.iter()
                .find(|a| !a.name.eq_ignore_ascii_case(name) && a.email_hash == hash)
                .map(|a| a.name.clone()).unwrap_or_default()
        };
        format!(
            "{{\"name\":{},\"masked_email\":{},\"email_hash\":{},\"role\":{},\"updated_at\":{},\"declared\":{},\"duplicate\":{},\"duplicate_with\":{}}}",
            js(name), js(&masked), js(&hash), js(&account_role(shared, name, &remotes)),
            js(&updated), rec.is_some(), !dup_with.is_empty(), js(&dup_with)
        )
    }).collect();
    format!("{{\"ok\":true,\"accounts\":[{}]}}", rows.join(","))
}
fn save_account_email(shared: &Shared, body: &Json) -> Result<String, String> {
    // declare_account_email takes the state lock itself; only the
    // clear-email branch below needs it here, handled inline.
    let remote = body.get("remote").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let email = body.get("email").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    if remote.is_empty() || remote.len() > 40
        || !remote.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("Store names may only contain plain letters, digits, hyphens or underscores.".to_string());
    }
    if email.is_empty() {
        let _state_guard = lock(&shared.state_lock);
        let mut accounts = load_accounts(shared);
        accounts.retain(|a| !a.name.eq_ignore_ascii_case(&remote));
        save_accounts(shared, &accounts);
    } else {
        declare_account_email(shared, &remote, &email)?;
    }
    Ok(accounts_json(shared))
}

// ---------- Discord spare vault (webhook chunks) ----------
// A private Discord channel becomes a spare copy location: the file is split
// into 19 MiB parts, each part is one webhook message attachment, and a JSON
// manifest (also posted to the channel) records message ids and SHA-256
// hashes so the file can be rebuilt and verified. Discord makes no storage
// commitment, so this is a second or third copy only, never the only copy.
// The webhook URL is a write key to the channel: it is stored only in
// discord-stores.json on this machine, never logged, and API responses only
// ever show it masked. Files are NOT encrypted in this version.
const DISCORD_CHUNK_SIZE: u64 = 19 * 1024 * 1024;

fn parse_discord_webhook(url: &str) -> Option<(String, String)> {
    let u = url.trim().trim_end_matches('/');
    let rest = u.strip_prefix("https://discord.com/api/webhooks/")
        .or_else(|| u.strip_prefix("https://discordapp.com/api/webhooks/"))
        .or_else(|| u.strip_prefix("https://canary.discord.com/api/webhooks/"))
        .or_else(|| u.strip_prefix("https://ptb.discord.com/api/webhooks/"))?;
    let (id, token) = rest.split_once('/')?;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) { return None; }
    if token.len() < 20 || !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        return None;
    }
    Some((id.to_string(), token.to_string()))
}
fn mask_discord_webhook(url: &str) -> String {
    match parse_discord_webhook(url) {
        Some((id, _)) => format!("{}/***", id),
        None => "***".to_string(),
    }
}
fn scrub_discord_secret(text: &str, webhook: &str) -> String {
    let mut out = text.replace(webhook, &mask_discord_webhook(webhook));
    if let Some((_, token)) = parse_discord_webhook(webhook) {
        out = out.replace(&token, "***");
    }
    out
}
#[derive(Clone)]
struct DiscordStore { name: String, webhook: String, created_at: String }
fn load_discord_stores(shared: &Shared) -> Vec<DiscordStore> {
    let text = fs::read_to_string(&shared.discord_stores_path).unwrap_or_default();
    if text.trim().is_empty() { return Vec::new(); }
    parse_json(&text).get("stores").map(|v| v.as_arr()).unwrap_or_default().iter().map(|a| DiscordStore {
        name: a.get("name").map(|v| v.as_str().to_string()).unwrap_or_default(),
        webhook: a.get("webhook").map(|v| v.as_str().to_string()).unwrap_or_default(),
        created_at: a.get("created_at").map(|v| v.as_str().to_string()).unwrap_or_default(),
    }).filter(|a| !a.name.is_empty() && parse_discord_webhook(&a.webhook).is_some()).collect()
}
fn save_discord_stores(shared: &Shared, stores: &[DiscordStore]) -> Result<(), String> {
    let rows: Vec<String> = stores.iter().map(|a| format!(
        "{{\"name\":{},\"webhook\":{},\"created_at\":{}}}",
        js(&a.name), js(&a.webhook), js(&a.created_at)
    )).collect();
    write_state_file(&shared.discord_stores_path, &format!("{{\"stores\":[{}]}}", rows.join(",")))
        .map_err(|e| format!("Could not save the Discord store list: {}", e))
}
fn discord_store_json(a: &DiscordStore) -> String {
    format!("{{\"name\":{},\"webhook_masked\":{},\"created_at\":{}}}",
        js(&a.name), js(&mask_discord_webhook(&a.webhook)), js(&a.created_at))
}
fn discord_stores_json(shared: &Shared) -> String {
    let rows: Vec<String> = load_discord_stores(shared).iter().map(discord_store_json).collect();
    format!("{{\"ok\":true,\"stores\":[{}]}}", rows.join(","))
}
fn connect_discord(shared: &Shared, body: &Json) -> Result<String, String> {
    let _state_guard = lock(&shared.state_lock);
    let name = body.get("name").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let webhook = body.get("webhook").map(|v| v.as_str()).unwrap_or("").trim().trim_end_matches('/').to_string();
    if name.is_empty() || name.len() > 40
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("Discord store names may only contain plain letters, digits, hyphens or underscores. Example: discord-spare.".to_string());
    }
    if parse_discord_webhook(&webhook).is_none() {
        return Err("That webhook URL does not look right. It should look like https://discord.com/api/webhooks/<id>/<token>, from your own private channel: Server Settings, Integrations, Webhooks.".to_string());
    }
    let mut stores = load_discord_stores(shared);
    if stores.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
        return Err(format!("A Discord store named “{}” already exists. Choose another name.", name));
    }
    let store = DiscordStore { name: name.clone(), webhook, created_at: now_stamp_local() };
    let shown = discord_store_json(&store);
    stores.push(store);
    save_discord_stores(shared, &stores)?;
    Ok(format!(
        "{{\"ok\":true,\"store\":{},\"message\":{}}}",
        shown,
        js(&format!("Discord spare store “{}” saved. The webhook stays on this machine and is only ever shown masked.", name))
    ))
}
fn find_discord_store(shared: &Shared, name: &str) -> Result<DiscordStore, String> {
    load_discord_stores(shared).into_iter()
        .find(|a| a.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| format!("No Discord store named “{}”. Connect it first in the Discord card.", name.trim()))
}

fn discord_part_name(file_name: &str, index: usize) -> String {
    format!("{}.part{:03}", file_name, index)
}
fn discord_chunk_ranges(size: u64, chunk_size: u64) -> Vec<(u64, u64)> {
    let chunk = chunk_size.max(1);
    if size == 0 { return vec![(0, 0)]; }
    let mut out = Vec::new();
    let mut offset = 0u64;
    while offset < size {
        let len = chunk.min(size - offset);
        out.push((offset, len));
        offset += len;
    }
    out
}
fn split_file_to_parts(path: &Path, dir: &Path, chunk_size: u64) -> Result<Vec<PathBuf>, String> {
    let mut src = File::open(path).map_err(|e| format!("Could not open {}: {}", path.display(), e))?;
    let size = src.metadata().map_err(|e| e.to_string())?.len();
    let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".to_string());
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut parts = Vec::new();
    for (i, (_, len)) in discord_chunk_ranges(size, chunk_size).iter().enumerate() {
        let part_path = dir.join(discord_part_name(&file_name, i + 1));
        let mut out = File::create(&part_path).map_err(|e| e.to_string())?;
        let mut remaining = *len;
        let mut buf = [0u8; 65536];
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = src.read(&mut buf[..want]).map_err(|e| e.to_string())?;
            if n == 0 { return Err(format!("The file changed while it was being split (part {}). Try again.", i + 1)); }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            remaining -= n as u64;
        }
        parts.push(part_path);
    }
    Ok(parts)
}
fn join_parts_to_file(parts: &[PathBuf], dest: &Path) -> Result<String, String> {
    let mut out = File::create(dest).map_err(|e| format!("Could not create {}: {}", dest.display(), e))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    for part in parts {
        let mut f = File::open(part).map_err(|e| format!("Could not open part {}: {}", part.display(), e))?;
        loop {
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 { break; }
            h.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        }
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(h.finalize_hex())
}

#[derive(Clone)]
struct DiscordPart { index: usize, message_id: String, attachment_id: String, size: u64, sha256: String }
#[derive(Clone)]
struct DiscordFile {
    store: String, name: String, size: u64, sha256: String,
    uploaded_at: String, manifest_message_id: String, parts: Vec<DiscordPart>,
}
fn discord_file_json(f: &DiscordFile) -> String {
    let parts: Vec<String> = f.parts.iter().map(|p| format!(
        "{{\"index\":{},\"message_id\":{},\"attachment_id\":{},\"size\":{},\"sha256\":{}}}",
        p.index, js(&p.message_id), js(&p.attachment_id), p.size, js(&p.sha256)
    )).collect();
    format!(
        "{{\"store\":{},\"name\":{},\"size\":{},\"sha256\":{},\"uploaded_at\":{},\"manifest_message_id\":{},\"parts\":[{}]}}",
        js(&f.store), js(&f.name), f.size, js(&f.sha256), js(&f.uploaded_at),
        js(&f.manifest_message_id), parts.join(",")
    )
}
fn load_discord_manifest(shared: &Shared) -> Vec<DiscordFile> {
    let text = fs::read_to_string(&shared.discord_manifest_path).unwrap_or_default();
    if text.trim().is_empty() { return Vec::new(); }
    parse_json(&text).get("files").map(|v| v.as_arr()).unwrap_or_default().iter().map(|a| DiscordFile {
        store: a.get("store").map(|v| v.as_str().to_string()).unwrap_or_default(),
        name: a.get("name").map(|v| v.as_str().to_string()).unwrap_or_default(),
        size: a.get("size").map(|v| v.as_f64() as u64).unwrap_or(0),
        sha256: a.get("sha256").map(|v| v.as_str().to_string()).unwrap_or_default(),
        uploaded_at: a.get("uploaded_at").map(|v| v.as_str().to_string()).unwrap_or_default(),
        manifest_message_id: a.get("manifest_message_id").map(|v| v.as_str().to_string()).unwrap_or_default(),
        parts: a.get("parts").map(|v| v.as_arr()).unwrap_or_default().iter().map(|p| DiscordPart {
            index: p.get("index").map(|v| v.as_f64() as usize).unwrap_or(0),
            message_id: p.get("message_id").map(|v| v.as_str().to_string()).unwrap_or_default(),
            attachment_id: p.get("attachment_id").map(|v| v.as_str().to_string()).unwrap_or_default(),
            size: p.get("size").map(|v| v.as_f64() as u64).unwrap_or(0),
            sha256: p.get("sha256").map(|v| v.as_str().to_string()).unwrap_or_default(),
        }).collect(),
    }).filter(|f| !f.store.is_empty() && !f.name.is_empty()).collect()
}
fn save_discord_manifest(shared: &Shared, files: &[DiscordFile]) -> Result<(), String> {
    let rows: Vec<String> = files.iter().map(discord_file_json).collect();
    write_state_file(&shared.discord_manifest_path, &format!("{{\"files\":[{}]}}", rows.join(",")))
        .map_err(|e| format!("Could not save the Discord manifest: {}", e))
}
fn discord_files_json(shared: &Shared, store_filter: &str) -> String {
    let rows: Vec<String> = load_discord_manifest(shared).iter()
        .filter(|f| store_filter.trim().is_empty() || f.store.eq_ignore_ascii_case(store_filter.trim()))
        .map(|f| format!(
            "{{\"store\":{},\"name\":{},\"size\":{},\"sha256\":{},\"uploaded_at\":{},\"parts\":{}}}",
            js(&f.store), js(&f.name), f.size, js(&f.sha256), js(&f.uploaded_at), f.parts.len()
        )).collect();
    format!("{{\"ok\":true,\"files\":[{}]}}", rows.join(","))
}

// Parse a Discord message object: returns (message_id, attachment_id, url)
// of the first attachment. Error payloads carry a "message" field instead.
fn parse_discord_message(text: &str) -> Result<(String, String, String), String> {
    let j = parse_json(text);
    let id = j.get("id").map(|v| v.as_str().to_string()).unwrap_or_default();
    let attachments = j.get("attachments").map(|v| v.as_arr()).unwrap_or_default();
    if id.is_empty() || attachments.is_empty() {
        let msg = j.get("message").map(|v| v.as_str().to_string()).unwrap_or_default();
        if !msg.is_empty() {
            return Err(format!("Discord refused the request: {}", msg));
        }
        return Err("Discord returned an unreadable response (no message or attachment). Check the webhook still exists in your private channel.".to_string());
    }
    let a = &attachments[0];
    Ok((
        id,
        a.get("id").map(|v| v.as_str().to_string()).unwrap_or_default(),
        a.get("url").map(|v| v.as_str().to_string()).unwrap_or_default(),
    ))
}
fn curl_bin() -> &'static str { if cfg!(windows) { "curl.exe" } else { "curl" } }
// curl reads its config (including the webhook URL) from stdin, so the
// webhook never appears in the process command line.
fn run_curl(webhook: &str, config: &str) -> Result<String, String> {
    let mut child = command(curl_bin())
        .args(["-sS", "--config", "-"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not run {} (needed for Discord): {}", curl_bin(), e))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    let out = child.wait_with_output()
        .map_err(|e| format!("Could not run {} (needed for Discord): {}", curl_bin(), e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let stderr = scrub_discord_secret(&String::from_utf8_lossy(&out.stderr), webhook);
        let body = scrub_discord_secret(stdout.trim(), webhook);
        let detail = if !body.is_empty() { body } else { stderr.trim().to_string() };
        return Err(format!("Discord request failed ({}): {}", out.status, detail.chars().take(300).collect::<String>()));
    }
    Ok(stdout)
}
fn curl_config_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
        .replace(['\r', '\n'], "")
}
fn discord_post_file(webhook: &str, file_path: &Path, display_name: &str, content: &str)
    -> Result<(String, String, String), String> {
    // curl -F treats ; and , as separators; sanitize the display name and
    // use form-string for the JSON payload so its commas survive.
    let safe_name: String = display_name.chars()
        .map(|c| if matches!(c, '"' | ';' | ',' | '\\') || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    let payload = format!("{{\"content\":{}}}", js(content));
    let config = format!(
        "url = \"{}?wait=true\"\nrequest = \"POST\"\nform-string = \"payload_json={}\"\nform = \"files[0]=@\\\"{}\\\";filename=\\\"{}\\\"\"\n",
        curl_config_escape(webhook),
        curl_config_escape(&payload),
        curl_config_escape(&file_path.to_string_lossy()),
        curl_config_escape(&safe_name),
    );
    let text = run_curl(webhook, &config)?;
    parse_discord_message(&text).map_err(|e| scrub_discord_secret(&e, webhook))
}
fn discord_fresh_attachment_url(webhook: &str, message_id: &str) -> Result<String, String> {
    // CDN links are signed and expire; fetching the message again through the
    // webhook returns a fresh signed URL for the same attachment.
    if message_id.is_empty() || !message_id.chars().all(|c| c.is_ascii_digit()) {
        return Err("Invalid Discord message id in the manifest.".to_string());
    }
    let config = format!("url = \"{}/messages/{}\"\n", curl_config_escape(webhook), message_id);
    let text = run_curl(webhook, &config)?;
    let (_, _, fresh) = parse_discord_message(&text).map_err(|e| scrub_discord_secret(&e, webhook))?;
    if fresh.is_empty() {
        return Err("Discord returned the message without a download link. The attachment may have been deleted from the channel.".to_string());
    }
    Ok(fresh)
}
fn discord_download_url(webhook: &str, url: &str, dest: &Path) -> Result<(), String> {
    // Only Discord CDN hosts may be fetched from a manifest response.
    let host = url.strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("")
        .to_lowercase();
    if !matches!(host.as_str(),
        "cdn.discordapp.com" | "media.discordapp.net" | "cdn.discordcdn.net"
        | "images-ext-1.discordapp.net" | "images-ext-2.discordapp.net")
    {
        return Err(format!("Refusing to download from an unexpected host: {}", host));
    }
    let config = format!(
        "url = \"{}\"\nfail\nlocation\noutput = \"{}\"\n",
        curl_config_escape(url),
        curl_config_escape(&dest.to_string_lossy()),
    );
    run_curl(webhook, &config)?;
    Ok(())
}

fn discord_upload(shared: &Shared, body: &Json) -> Result<String, String> {
    let store_name = body.get("store").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let path_text = body.get("path").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let store = find_discord_store(shared, &store_name)?;
    if path_text.is_empty() {
        return Err("Choose a local file to upload to Discord first.".to_string());
    }
    let path = PathBuf::from(&path_text);
    if !path.exists() {
        return Err(format!("That file does not exist on this computer: {}", path_text));
    }
    if !path.is_file() {
        return Err("Discord spare stores take one file at a time. Zip a folder first, then upload the zip.".to_string());
    }
    let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".to_string());
    let size = fs::metadata(&path).map_err(|e| e.to_string())?.len();
    let whole_sha = sha256_file(&path)?;
    let tmp = std::env::temp_dir().join(format!("adam-drivika-discord-{}-{}", std::process::id(), now_stamp_local()));
    let part_paths = split_file_to_parts(&path, &tmp, DISCORD_CHUNK_SIZE)?;
    let total = part_paths.len();
    let mut parts: Vec<DiscordPart> = Vec::new();
    let mut failure: Option<String> = None;
    for (i, part_path) in part_paths.iter().enumerate() {
        let part_name = discord_part_name(&file_name, i + 1);
        let content = format!("Adam Drivika spare copy: {} part {}/{}", file_name, i + 1, total);
        match discord_post_file(&store.webhook, part_path, &part_name, &content) {
            Ok((message_id, attachment_id, _)) => {
                let part_size = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
                let part_sha = sha256_file(part_path).unwrap_or_default();
                parts.push(DiscordPart { index: i + 1, message_id, attachment_id, size: part_size, sha256: part_sha });
            }
            Err(e) => {
                failure = Some(format!(
                    "Upload stopped at part {} of {}: {}. Parts already sent stay in the channel, but no manifest was saved, so the file is not listed and cannot be restored from this attempt. Fix the cause and upload again.",
                    i + 1, total, e
                ));
                break;
            }
        }
    }
    if let Some(e) = failure {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let mut entry = DiscordFile {
        store: store.name.clone(), name: file_name.clone(), size, sha256: whole_sha,
        uploaded_at: now_stamp_local(), manifest_message_id: String::new(), parts,
    };
    // Post the manifest to the channel too, so the file can be rebuilt even
    // if this machine and its local manifest are lost.
    let manifest_text = format!("{{\"app\":\"Adam Drivika\",\"kind\":\"discord-spare-manifest\",\"file\":{}}}", discord_file_json(&entry));
    let manifest_path = tmp.join(format!("{}.drivika-manifest.json", file_name));
    let mut warning = String::new();
    if fs::write(&manifest_path, &manifest_text).is_ok() {
        let content = format!("Adam Drivika manifest for {} ({} part(s)). Keep this message: it is the map back to the file.", file_name, total);
        match discord_post_file(&store.webhook, &manifest_path, &format!("{}.drivika-manifest.json", file_name), &content) {
            Ok((message_id, _, _)) => entry.manifest_message_id = message_id,
            Err(e) => warning = format!(" All {} part(s) uploaded and the local manifest is saved, but posting the manifest copy to Discord failed: {}", total, e),
        }
    }
    let mut files = load_discord_manifest(shared);
    files.retain(|f| !(f.store.eq_ignore_ascii_case(&entry.store) && f.name == entry.name));
    files.push(entry);
    let saved = save_discord_manifest(shared, &files);
    let _ = fs::remove_dir_all(&tmp);
    saved?;
    Ok(format!(
        "{{\"ok\":true,\"message\":{}}}",
        js(&format!("Uploaded “{}” to Discord store “{}” in {} part(s). SHA-256 recorded; download will verify it.{}",
            file_name, store.name, total, warning))
    ))
}

fn discord_download(shared: &Shared, body: &Json) -> Result<String, String> {
    let store_name = body.get("store").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let name = body.get("name").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let dest_text = body.get("dest").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let store = find_discord_store(shared, &store_name)?;
    if name.is_empty() || dest_text.is_empty() {
        return Err("Choose a stored file and a destination folder first.".to_string());
    }
    let entry = load_discord_manifest(shared).into_iter()
        .find(|f| f.store.eq_ignore_ascii_case(&store.name) && f.name == name)
        .ok_or_else(|| format!("No file named “{}” in Discord store “{}”. Upload it first, or check the manifest on this machine.", name, store.name))?;
    let dest_input = PathBuf::from(&dest_text);
    let dest = if dest_input.is_dir() { dest_input.join(&entry.name) } else { dest_input.clone() };
    if dest.exists() {
        return Err(format!("Destination already exists, nothing was overwritten: {}", dest.display()));
    }
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            return Err(format!("Destination folder does not exist: {}", parent.display()));
        }
    }
    let partial = PathBuf::from(format!("{}.partial", dest.to_string_lossy()));
    let tmp = std::env::temp_dir().join(format!("adam-drivika-discord-dl-{}-{}", std::process::id(), now_stamp_local()));
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let mut sorted = entry.parts.clone();
    sorted.sort_by_key(|p| p.index);
    let total = sorted.len();
    let mut part_paths: Vec<PathBuf> = Vec::new();
    let mut failure: Option<String> = None;
    for part in &sorted {
        let part_path = tmp.join(discord_part_name(&entry.name, part.index));
        let step = discord_fresh_attachment_url(&store.webhook, &part.message_id)
            .and_then(|url| discord_download_url(&store.webhook, &url, &part_path));
        if let Err(e) = step {
            failure = Some(format!(
                "Download stopped at part {} of {}: {}. Nothing was written to the destination; the file stays in Discord and you can retry.",
                part.index, total, e
            ));
            break;
        }
        let got_sha = sha256_file(&part_path).unwrap_or_default();
        if !part.sha256.is_empty() && got_sha != part.sha256 {
            failure = Some(format!(
                "Part {} of {} arrived corrupted (SHA-256 mismatch). Nothing was written to the destination; retry the download.",
                part.index, total
            ));
            break;
        }
        part_paths.push(part_path);
    }
    if let Some(e) = failure {
        // Keep whatever arrived as .partial evidence, never as the real file.
        if !part_paths.is_empty() {
            let _ = join_parts_to_file(&part_paths, &partial);
        }
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let joined_sha = join_parts_to_file(&part_paths, &partial)?;
    let _ = fs::remove_dir_all(&tmp);
    if joined_sha != entry.sha256 {
        return Err(format!(
            "The rebuilt file does not match the manifest SHA-256, so it was kept as {} and NOT renamed to the destination. Retry the download; if it keeps failing, a part in the Discord channel may have been replaced.",
            partial.display()
        ));
    }
    fs::rename(&partial, &dest).map_err(|e| format!("Verified, but could not move the file into place: {}", e))?;
    Ok(format!(
        "{{\"ok\":true,\"message\":{}}}",
        js(&format!("Downloaded “{}” from Discord store “{}” ({} part(s)) to {} and verified its SHA-256.",
            entry.name, store.name, total, dest.display()))
    ))
}

fn handle_api(shared: &Arc<Shared>, method: &str, path: &str, query: &str, body_text: &str) -> (u16, String) {
    let body = if body_text.trim().is_empty() {
        Json::Null
    } else {
        match parse_json_result(body_text) {
            Ok(v) => v,
            Err(e) => return (400, format!("{{\"ok\":false,\"error\":{}}}", js(&e))),
        }
    };
    let result: Result<String, String> = match (method, path) {
        ("GET", "/api/status") => Ok(status_json(shared)),
        ("GET", "/api/capacity") => capacity_json(shared),
        ("GET", "/api/jobs") => Ok(jobs_json(shared)),
        ("GET", "/api/agent-info") => Ok(agent_info_json(shared)),
        ("GET", "/api/explore/sources") => Ok(explore_sources_json(shared)),
        ("POST", "/api/explore/list") => {
            explore_list(shared, body.get("path").map(|v| v.as_str()).unwrap_or(""))
        }
        ("POST", "/api/explore/virtual") => create_virtual_drive(shared, &body),
        ("POST", "/api/mount") => mount_virtual(shared, &body),
        ("POST", "/api/mount/stop") => unmount_virtual(shared),
        ("GET", "/api/autostart") => Ok(autostart_status_json()),
        ("POST", "/api/autostart") => set_autostart(&body),
        ("GET", "/api/vault/status") => Ok(vault_status_json(shared)),
        ("GET", "/api/accounts") => Ok(accounts_json(shared)),
        ("POST", "/api/accounts") => save_account_email(shared, &body),
        ("POST", "/api/vault/mount") => mount_vault(shared, &body),
        ("POST", "/api/vault/stop") => stop_vault(shared),
        ("POST", "/api/explore/copy") => explore_copy_move(shared, &body, false),
        ("POST", "/api/explore/move") => explore_copy_move(shared, &body, true),
        ("POST", "/api/connect") => connect_drive(shared, &body),
        ("POST", "/api/connect-cloud") => connect_cloud(shared, &body),
        ("POST", "/api/connect-telegram") => connect_telegram(shared, &body),
        ("POST", "/api/connect-discord") => connect_discord(shared, &body),
        ("GET", "/api/discord/stores") => Ok(discord_stores_json(shared)),
        ("GET", "/api/discord/files") => {
            let store = query.split('&').find_map(|pair| pair.split_once('='))
                .filter(|(k, _)| *k == "store").map(|(_, v)| url_decode(v)).unwrap_or_default();
            Ok(discord_files_json(shared, &store))
        }
        ("POST", "/api/discord/upload") => discord_upload(shared, &body),
        ("POST", "/api/discord/download") => discord_download(shared, &body),
        ("POST", "/api/open") => open_local_path(&body),
        ("POST", "/api/power") => power_action(&body),
        ("POST", "/api/scan") => {
            let p = body.get("path").map(|v| v.as_str()).unwrap_or("").trim().to_string();
            if p.is_empty() {
                Err("Enter a local path or remote:path, for example a local folder path or main-store:Folder.".to_string())
            } else if is_remote_path(&p) {
                scan_remote(shared, &p)
            } else {
                scan_local(&p)
            }
        }
        ("POST", "/api/jobs") => {
            // Strip internal-only fields a caller could forge.
            let jobs: Vec<Json> = body.get("jobs").map(|v| v.as_arr()).unwrap_or_default()
                .into_iter().map(|j| match j {
                    Json::Obj(m) => Json::Obj(m.into_iter().filter(|(k, _)| k != "_backup_profile").collect()),
                    other => other,
                }).collect();
            if jobs.is_empty() {
                Err("The queue is empty.".to_string())
            } else if lock(&shared.queue).running {
                Err("A queue is already running. Wait for it to finish or press Stop.".to_string())
            } else {
                let shared2 = shared.clone();
                std::thread::spawn(move || run_queue(shared2, jobs, false));
                Ok("{\"ok\":true,\"message\":\"Queue started.\"}".to_string())
            }
        }
        ("GET", "/api/backup/profiles") => Ok(backup_profiles_json(shared)),
        ("POST", "/api/backup/profiles") => save_backup_profile(shared, &body),
        ("POST", "/api/backup/delete") => delete_backup_profile(shared, &body),
        ("POST", "/api/backup/run") => run_backup_now(shared, &body),
        ("POST", "/api/backup/verify") => verify_backup(shared, &body),
        ("POST", "/api/jobs/stop") => {
            lock(&shared.queue).stop_requested = true;
            if let Some(child) = lock(&shared.child).as_mut() {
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

fn host_allowed(host: &str, port: u16) -> bool {
    let h = host.trim().to_lowercase();
    h == format!("127.0.0.1:{}", port) || h == format!("localhost:{}", port)
}
fn origin_allowed(origin: &str, port: u16) -> bool {
    let o = origin.trim().to_lowercase();
    o == format!("http://127.0.0.1:{}", port) || o == format!("http://localhost:{}", port)
}
fn cookie_value(cookie_header: &str, name: &str) -> String {
    for part in cookie_header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k == name { return v.trim().to_string(); }
        }
    }
    String::new()
}
// Read one header line with a hard size cap.
fn read_line_limited(reader: &mut BufReader<TcpStream>, cap: usize) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                buf.push(byte[0]);
                if buf.len() > cap { return None; }
                if byte[0] == b'\n' { break; }
            }
            Err(_) => return None,
        }
    }
    Some(String::from_utf8_lossy(&buf).to_string())
}
struct ConnGuard;
impl Drop for ConnGuard {
    fn drop(&mut self) { CONNECTIONS.fetch_sub(1, Ordering::SeqCst); }
}
static CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

fn write_launch_code(path: &Path, code: &str) {
    // Owner-only file the tray and `adam-drivika open` read each time, so
    // reopening the interface works after the browser (and its session
    // cookie) is closed. Rotated after every use.
    if let Err(e) = write_state_file(path, &format!("{}\n", code)) {
        eprintln!("Adam Drivika: could not save the launch code ({}).", e);
    }
}
fn open_browser_url(url: &str) {
    if cfg!(windows) {
        let _ = Command::new("cmd").args(["/c", "start", "", url]).spawn();
    } else if cfg!(target_os = "macos") {
        let _ = Command::new("open").arg(url).spawn();
    } else {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
}

// Is the program holding this port actually Adam Drivika? Probe without
// sending the launch code: our server answers a bare GET / with the
// distinctive missing-session message.
fn port_is_drivika(port: u16) -> bool {
    use std::io::{Read, Write};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let req = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", port);
    if stream.write_all(req.as_bytes()).is_err() { return false; }
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]);
    text.contains("Missing session") || text.contains("Adam Drivika")
}
fn report_port_busy(port: u16, data_dir: &Path) {
    let msg = format!(
        "Adam Drivika could not start: port {} is already used by another program (not Adam Drivika). Close that program, or start Adam Drivika with a different port, for example ADAM_TRANSFER_PORT={}.",
        port, port.saturating_add(1));
    eprintln!("{}", msg);
    let _ = fs::create_dir_all(data_dir);
    let _ = fs::write(data_dir.join("startup-error.txt"), format!("{}\n", msg));
    if cfg!(windows) {
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.MessageBox]::Show('{}','Adam Drivika') | Out-Null",
            msg.replace('\'', "''"));
        let _ = command("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps])
            .spawn();
    }
}
// Open the already-running instance using the freshest launch code.
fn open_running_instance(data_dir: &Path, fallback_port: u16, guide: bool) -> bool {
    let code = fs::read_to_string(data_dir.join("launch-code.txt")).unwrap_or_default();
    let code = code.trim();
    if code.is_empty() { return false; }
    let port = fs::read_to_string(data_dir.join("instance-port.txt")).ok()
        .and_then(|t| t.trim().parse::<u16>().ok()).unwrap_or(fallback_port);
    // Only open if Adam Drivika itself answers on that port; never hand
    // the launch code to a foreign program holding the port.
    if !port_is_drivika(port) { return false; }
    let mut url = format!("http://127.0.0.1:{}/?launch={}", port, code);
    if guide { url.push_str("&guide=auto"); }
    open_browser_url(&url);
    true
}
fn handle_conn(shared: Arc<Shared>, stream: TcpStream) {
    if CONNECTIONS.fetch_add(1, Ordering::SeqCst) >= 64 {
        CONNECTIONS.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    let _guard = ConnGuard;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
    let peer_loopback = stream.peer_addr().map(|a| a.ip().is_loopback()).unwrap_or(false);
    let local_port = stream.local_addr().map(|a| a.port()).unwrap_or(DEFAULT_PORT);
    let mut reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(_) => return,
    };
    let request_line = match read_line_limited(&mut reader, 8192) {
        Some(l) if !l.trim().is_empty() => l,
        _ => return,
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let raw_path = parts.next().unwrap_or("/").to_string();
    let path = raw_path.split('?').next().unwrap_or("/").to_string();
    let query = raw_path.split('?').nth(1).unwrap_or("").to_string();
    let mut content_length: usize = 0;
    let mut host = String::new();
    let mut origin = String::new();
    let mut cookie = String::new();
    let mut agent_token_ok = false;
    let mut header_count = 0usize;
    loop {
        header_count += 1;
        if header_count > 100 { return; }
        let line = match read_line_limited(&mut reader, 8192) {
            Some(l) => l,
            None => return,
        };
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
        let lower = line.to_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = lower.strip_prefix("host:") {
            host = v.trim().to_string();
        } else if let Some(v) = lower.strip_prefix("origin:") {
            origin = v.trim().to_string();
        } else if let Some(v) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("cookie")).map(|(_, v)| v) {
            cookie = v.trim().to_string();
        } else if let Some((_, v)) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("x-agent-token")) {
            agent_token_ok = constant_time_eq(v.trim(), &shared.agent_token);
        } else if let Some(v) = lower.strip_prefix("authorization:") {
            if let Some(bearer) = v.trim().strip_prefix("bearer ") {
                agent_token_ok = constant_time_eq(bearer.trim(), &shared.agent_token);
            }
        }
    }
    let respond = |stream: &TcpStream, status: u16, content_type: &str, payload: &str, extra: &str| {
        let status_text = match status {
            200 => "OK", 302 => "Found", 400 => "Bad Request",
            403 => "Forbidden", 413 => "Payload Too Large", _ => "Not Found",
        };
        let mut s = stream;
        let response = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; img-src 'self' data:; media-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'\r\n{}Connection: close\r\n\r\n{}",
            status, status_text, content_type, payload.len(), extra, payload
        );
        let _ = s.write_all(response.as_bytes());
        let _ = s.flush();
    };
    if content_length > 2_000_000 {
        respond(&stream, 413, "application/json; charset=utf-8",
            "{\"ok\":false,\"error\":\"Request body is too large.\"}", "");
        return;
    }
    let mut body = vec![0u8; content_length];
    if !body.is_empty() && reader.read_exact(&mut body).is_err() {
        return;
    }
    let body_text = String::from_utf8_lossy(&body).to_string();

    let is_agent = path.starts_with("/agent/");
    if !is_agent {
        // The management interface is loopback-only, with a Host check that
        // defeats DNS rebinding and an Origin check on state-changing POSTs.
        if !peer_loopback {
            respond(&stream, 403, "application/json; charset=utf-8",
                "{\"ok\":false,\"error\":\"The interface only opens from this computer. External agents use the Agent API at /agent/tool with an X-Agent-Token.\"}", "");
            return;
        }
        if !host_allowed(&host, local_port) {
            respond(&stream, 403, "application/json; charset=utf-8",
                "{\"ok\":false,\"error\":\"Blocked: unexpected Host header. Open Adam Drivika from the app or tray icon.\"}", "");
            return;
        }
        if method == "POST" && !origin.is_empty() && !origin_allowed(&origin, local_port) {
            respond(&stream, 403, "application/json; charset=utf-8",
                "{\"ok\":false,\"error\":\"Blocked: cross-origin request.\"}", "");
            return;
        }
    }
    // Session cookie: set once via a one-time launch code in the URL the app
    // itself opens, then HttpOnly + SameSite=Strict. The session token never
    // appears in the HTML or in preview/download URLs.
    let session_ok = constant_time_eq(&cookie_value(&cookie, "drivika_session"), &shared.token);
    if path == "/" && method == "GET" {
        let launch = query.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == "launch")
            .map(|(_, v)| url_decode(v))
            .unwrap_or_default();
        if !launch.is_empty() {
            let mut code = lock(&shared.launch_code);
            if !code.is_empty() && constant_time_eq(&launch, &code) {
                *code = make_token(); // one-time: rotate after use
                write_launch_code(&shared.launch_path, &code);
                drop(code);
                // Keep other query parameters (guide=auto from the tray).
                let rest: Vec<&str> = query.split('&')
                    .filter(|pair| !pair.starts_with("launch=") && !pair.is_empty())
                    .collect();
                let location = if rest.is_empty() { "/".to_string() } else { format!("/?{}", rest.join("&")) };
                let extra = format!(
                    "Location: {}\r\nSet-Cookie: drivika_session={}; HttpOnly; SameSite=Strict; Path=/\r\n",
                    location, shared.token
                );
                respond(&stream, 302, "text/plain; charset=utf-8", "", &extra);
                return;
            }
        }
        if session_ok {
            let html = INDEX_HTML.replace("__VERSION__", VERSION);
            respond(&stream, 200, "text/html; charset=utf-8", &html, "");
        } else {
            respond(&stream, 403, "text/html; charset=utf-8",
                "<!doctype html><title>Adam Drivika</title><p>Open Adam Drivika from the app or its tray icon so it can sign this browser in.</p>", "");
        }
        return;
    }
    if path == "/api/explore/preview" || path == "/api/explore/download" || path == "/api/explore/thumb" {
        let q_path = query.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == "path")
            .map(|(_, v)| url_decode(v))
            .unwrap_or_default();
        if !session_ok || q_path.trim().is_empty() {
            respond(&stream, 403, "application/json; charset=utf-8",
                "{\"ok\":false,\"error\":\"Missing session or path. Reopen the page from the app.\"}", "");
            return;
        }
        if path.ends_with("thumb") {
            stream_thumb(&shared, &stream, q_path.trim());
        } else {
            stream_preview(&shared, &stream, q_path.trim(), path.ends_with("download"));
        }
        return;
    }
    let (status, payload) = if is_agent {
        if !agent_token_ok {
            (403, "{\"ok\":false,\"error\":\"Missing or wrong X-Agent-Token. The token is in agent-token.txt in the app data folder.\"}".to_string())
        } else if method == "GET" && path == "/agent/status" {
            match agent_tool(&shared, "ats_status", &Json::Obj(Vec::new())) {
                Ok(text) => (200, text),
                Err(e) => (400, format!("{{\"ok\":false,\"error\":{}}}", js(&e))),
            }
        } else if method == "GET" && path == "/agent/tools" {
            (200, format!("{{\"ok\":true,\"tools\":{}}}", agent_tools_list_json()))
        } else if method == "POST" && path == "/agent/tool" {
            match parse_json_result(&body_text) {
                Ok(body) => {
                    let tool = body.get("tool").map(|v| v.as_str()).unwrap_or("").to_string();
                    let arguments = body.get("arguments").cloned().unwrap_or(Json::Obj(Vec::new()));
                    match agent_tool(&shared, &tool, &arguments) {
                        Ok(text) => (200, text),
                        Err(e) => (400, format!("{{\"ok\":false,\"error\":{}}}", js(&e))),
                    }
                }
                Err(e) => (400, format!("{{\"ok\":false,\"error\":{}}}", js(&e))),
            }
        } else {
            (404, "{\"ok\":false,\"error\":\"Agent API: GET /agent/status, GET /agent/tools, POST /agent/tool\"}".to_string())
        }
    } else if path.starts_with("/api/") {
        if !session_ok {
            (403, "{\"ok\":false,\"error\":\"Missing session. Reopen the page from the app or tray icon.\"}".to_string())
        } else {
            handle_api(&shared, &method, &path, &query, &body_text)
        }
    } else {
        (404, "{\"ok\":false,\"error\":\"Not found\"}".to_string())
    };
    respond(&stream, status, "application/json; charset=utf-8", &payload, "");
}

// ---------- Windows tray + console handling ----------
// Normal app mode must not show a black terminal. CLI modes (mcp/policy/help)
// keep stdio. `--console` forces the old behaviour for debugging.
#[cfg(windows)]
fn hide_console() {
    #[link(name = "kernel32")]
    extern "system" { fn FreeConsole() -> i32; }
    unsafe { FreeConsole(); }
}
#[cfg(not(windows))]
fn hide_console() {}

fn tray_script(port: u16, launch_file: &Path, pid: u32, icon: &Path) -> String {
    // PowerShell NotifyIcon: no extra crates, uses the bundled logo.ico.
    format!(r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$iconPath = '{icon}'
$notify = New-Object System.Windows.Forms.NotifyIcon
if (Test-Path $iconPath) {{ $notify.Icon = New-Object System.Drawing.Icon($iconPath) }} else {{ $notify.Icon = [System.Drawing.SystemIcons]::Application }}
$notify.Text = 'Adam Drivika'
$notify.Visible = $true
$menu = New-Object System.Windows.Forms.ContextMenuStrip
$open = $menu.Items.Add('Open Adam Drivika')
$guide = $menu.Items.Add('Open setup guide')
$menu.Items.Add('-') | Out-Null
$quit = $menu.Items.Add('Quit')
function Open-Drivika($extra) {{
  $code = (Get-Content -Raw '{launch_file}').Trim()
  Start-Process ("http://127.0.0.1:{port}/?launch=" + $code + $extra)
}}
$open.Add_Click({{ Open-Drivika '' }})
$guide.Add_Click({{ Open-Drivika '&guide=auto' }})
$quit.Add_Click({{ $notify.Visible = $false; Stop-Process -Id {pid} -Force -ErrorAction SilentlyContinue; [System.Windows.Forms.Application]::Exit() }})
$notify.ContextMenuStrip = $menu
$notify.Add_DoubleClick({{ Open-Drivika '' }})
[System.Windows.Forms.Application]::Run()
"#, port = port, launch_file = launch_file.display().to_string().replace('\'', "''"), pid = pid, icon = icon.display().to_string().replace('\'', "''"))
}

fn start_tray(port: u16, exe_dir: &Path, data_dir: &Path) {
    if !cfg!(windows) { return; }
    let icon = [exe_dir.join("logo.ico"), exe_dir.join("assets").join("logo.ico")]
        .into_iter().find(|p| p.exists()).unwrap_or_else(|| exe_dir.join("logo.ico"));
    let script = tray_script(port, &data_dir.join("launch-code.txt"), std::process::id(), &icon);
    // The script reads the launch code file on each click, so reopening
    // works after the code rotates; it lives owner-only in the data folder.
    let script_path = data_dir.join("tray.ps1");
    if write_state_file(&script_path, &script).is_err() { return; }
    let _ = command("powershell")
        .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File", &script_path.to_string_lossy()])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cli_mode = args.iter().any(|a| a == "mcp" || a == "policy" || a == "open" || a == "--help" || a == "-h" || a == "help");
    let debug_console = args.iter().any(|a| a == "--console")
        || std::env::var("ADAM_DEBUG").map(|v| v == "1").unwrap_or(false);
    if !cli_mode && !debug_console { hide_console(); }
    let no_browser = args.iter().any(|a| a == "--no-browser" || a == "--background")
        || std::env::var("ADAM_NO_BROWSER").map(|v| v == "1").unwrap_or(false);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let data_dir = data_dir(&exe_dir);
    let base_port_early: u16 = std::env::var("ADAM_TRANSFER_PORT")
        .ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_PORT);
    if args.iter().any(|a| a == "open") {
        if open_running_instance(&data_dir, base_port_early, args.iter().any(|a| a == "--guide")) {
            return;
        }
        eprintln!("Adam Drivika is not running yet; starting it now.");
        // Fall through and start normally, which opens the interface.
    }
    let (policy_path, agent_token_path, agent_token) = ensure_agent_files(&exe_dir, &data_dir);
    let shared = Arc::new(Shared {
        queue: Mutex::new(QueueState {
            running: false,
            stop_requested: false,
            jobs: Vec::new(),
        }),
        child: Mutex::new(None),
        token: make_token(),
        rclone: rclone_path(),
        log_dir: data_dir.join("logs"),
        policy_path,
        agent_token_path,
        agent_token,
        mount_child: Mutex::new(None),
        mount_info: Mutex::new(String::new()),
        vault_child: Mutex::new(None),
        vault_path: migrate_state_file(&exe_dir, &data_dir, "vault.json"),
        accounts_path: migrate_state_file(&exe_dir, &data_dir, "accounts.json"),
        discord_stores_path: std::env::var("ADAM_DISCORD_STORES").map(PathBuf::from).unwrap_or_else(|_| migrate_state_file(&exe_dir, &data_dir, "discord-stores.json")),
        discord_manifest_path: std::env::var("ADAM_DISCORD_MANIFEST").map(PathBuf::from).unwrap_or_else(|_| migrate_state_file(&exe_dir, &data_dir, "discord-manifest.json")),
        backup_path: migrate_state_file(&exe_dir, &data_dir, "backup-profiles.json"),
        data_dir: data_dir.clone(),
        state_lock: Mutex::new(()),
        launch_code: Mutex::new(make_token()),
        launch_path: data_dir.join("launch-code.txt"),
        backup_running: Mutex::new(Vec::new()),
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
        println!("  open             Open the interface of the running instance");
        println!("  --no-browser     Open the interface without launching a browser");
        println!("  --background     Run in the background for scheduled backups (no browser)");
        return;
    }
    let base_port: u16 = std::env::var("ADAM_TRANSFER_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    // Mac dinh chi nghe may nay. ADAM_BIND=0.0.0.0 de agent ngoai qua VPN rieng
    // (Tailscale) goi Agent API; giao dien van chi mo cho ket noi tu chinh may nay.
    let bind_addr = std::env::var("ADAM_BIND").unwrap_or_else(|_| "127.0.0.1".to_string());
    // Single instance: a second launch opens the running instance instead
    // of taking the next port with a second backup scheduler.
    // ADAM_ALLOW_MULTI_INSTANCE=1 opts out (tests only).
    let allow_multi = std::env::var("ADAM_ALLOW_MULTI_INSTANCE").map(|v| v == "1").unwrap_or(false);
    let (listener, port) = match TcpListener::bind((bind_addr.as_str(), base_port)) {
        Ok(l) => (l, base_port),
        Err(_) if !allow_multi => {
            if port_is_drivika(base_port) {
                if !no_browser {
                    open_running_instance(&data_dir, base_port, false);
                }
            } else {
                report_port_busy(base_port, &data_dir);
                std::process::exit(1);
            }
            return;
        }
        Err(_) => {
            let mut found = None;
            for p in base_port + 1..base_port.saturating_add(20) {
                if let Ok(l) = TcpListener::bind((bind_addr.as_str(), p)) {
                    found = Some((l, p));
                    break;
                }
            }
            match found {
                Some(v) => v,
                None => {
                    eprintln!("Could not open a local port in {}-{}.", base_port, base_port + 19);
                    std::process::exit(1);
                }
            }
        }
    };
    let _ = write_state_file(&data_dir.join("instance-port.txt"), &format!("{}\n", port));
    write_launch_code(&shared.launch_path, &lock(&shared.launch_code));
    recover_interrupted_backups(&shared);
    let launch = lock(&shared.launch_code).clone();
    let url = format!("http://127.0.0.1:{}/?launch={}", port, launch);
    if debug_console {
        println!("Adam Drivika {}", VERSION);
        println!("Interface: {} (one-time sign-in link, debug console only)", url);
        if bind_addr != "127.0.0.1" {
            println!("WARNING: listening on {} for external agents over your private VPN only; never expose this port to the Internet.", bind_addr);
        }
    }
    start_tray(port, &exe_dir, &data_dir);
    if !no_browser {
        open_browser_url(&url);
    }
    {
        let shared_sched = shared.clone();
        std::thread::spawn(move || backup_scheduler(shared_sched));
    }
    for s in listener.incoming().flatten() {
        let shared2 = shared.clone();
        std::thread::spawn(move || handle_conn(shared2, s));
    }
}



fn explore_copy_move(shared: &Shared, body: &Json, is_move: bool) -> Result<String, String> {
    // Copy / cut-paste like Explorer: source is a file or folder,
    // destination is the open folder. Name clashes ask before overwrite.
    let source = body.get("source").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let dest_dir = body.get("dest_dir").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let is_dir = body.get("is_dir").map(|v| v.as_bool()).unwrap_or(false);
    let overwrite = body.get("overwrite").map(|v| v.as_bool()).unwrap_or(false);
    if source.is_empty() || dest_dir.is_empty() {
        return Err("Source or destination folder is missing.".to_string());
    }
    guard_vault_write(shared, &dest_dir)?;
    if invalid_dest_syntax(&dest_dir) || invalid_dest_syntax(&source) {
        return Err("Inline store parameters (name,option=value:) are not allowed here. Use the connected store name.".to_string());
    }
    if is_move {
        guard_vault_write(shared, &source)?;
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
    // Check for a name clash with lsjson on the destination.
    let exists = run_capture(&shared.rclone, &["lsjson", &target]).map(|t| t.trim() != "null" && !t.trim().is_empty()).unwrap_or(false);
    if exists && !overwrite {
        return Err(format!("EXISTS:{}", name));
    }
    let cmd = if is_move { "moveto" } else if is_dir { "copy" } else { "copyto" };
    let mut args: Vec<&str> = vec![cmd, &source, &target];
    if is_dir && !is_move {
        // folder copy: destination already includes the folder name
    }
    args.push("--checksum");
    run_capture(&shared.rclone, &args)?;
    Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&format!("{} “{}” into {} successfully.", if is_move { "Moved" } else { "Copied" }, name, dest_dir))))
}

// ---------- Scheduled backup + restore test ----------
// Profiles live in backup-profiles.json in the data folder. The app must
// be running for the schedule; each profile runs once per period at the
// set local time, main store (read-only is best) to a backup store on
// another account. Restore test: one-way compare + download one sample.
fn backup_profiles(shared: &Shared) -> Vec<Json> {
    let text = fs::read_to_string(&shared.backup_path).unwrap_or_default();
    if text.trim().is_empty() { return Vec::new(); }
    parse_json(&text).as_arr()
}
fn backup_save_all(shared: &Shared, profiles: &[Json]) -> Result<(), String> {
    let text = json_compact(&Json::Arr(profiles.to_vec()));
    write_state_file(&shared.backup_path, &text).map_err(|e| format!("Could not write backup profiles: {}", e))
}
fn backup_profiles_json(shared: &Shared) -> String {
    format!("{{\"ok\":true,\"profiles\":{}}}", json_compact(&Json::Arr(backup_profiles(shared))))
}
fn profile_field(p: &Json, key: &str) -> String {
    p.get(key).map(|v| v.as_str().to_string()).unwrap_or_default()
}
fn save_backup_profile(shared: &Shared, body: &Json) -> Result<String, String> {
    let _state_guard = lock(&shared.state_lock);
    let name = profile_field(body, "name").trim().to_string();
    let source = profile_field(body, "source").trim().to_string();
    let dest = profile_field(body, "dest").trim().to_string();
    if name.is_empty() || source.is_empty() || dest.is_empty() {
        return Err("Fill in the profile name, source Drive and backup Drive folder.".to_string());
    }
    if dest_is_root(&dest) {
        return Err("Blocked: the backup folder cannot be a Drive root. Example: backup-store:MyBackup.".to_string());
    }
    let dest2_check = profile_field(body, "dest2");
    if !dest2_check.trim().is_empty() && dest_is_root(&dest2_check) {
        return Err("Blocked: the second backup location cannot be a Drive root. Example: second-store:MyBackup.".to_string());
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
        ("exclude_secrets".into(), Json::Bool(body.get("exclude_secrets").map(|v| v.as_bool()).unwrap_or(false))),
        ("keep_versions".into(), Json::Num(body.get("keep_versions").map(|v| v.as_f64()).unwrap_or(0.0).clamp(0.0, 365.0))),
        ("last_run".into(), Json::Str(keep("last_run"))),
        ("last_success".into(), Json::Str(keep("last_success"))),
        ("last_skipped".into(), Json::Str(keep("last_skipped"))),
        ("last_result".into(), Json::Str(keep("last_result"))),
        ("last_verify".into(), Json::Str(keep("last_verify"))),
        ("verify_result".into(), Json::Str(keep("verify_result"))),
    ]);
    profiles.retain(|p| profile_field(p, "name") != name);
    profiles.push(profile);
    backup_save_all(shared, &profiles)?;
    Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&format!("Backup profile “{}” saved; it runs at {:02}:{:02} your computer time ({}) on the chosen schedule while the app is open.", name, hour, minute, { let tz = local_tz(); format!("{} {}", tz.name, format_utc_offset(tz.offset_secs)) }))))
}
fn delete_backup_profile(shared: &Shared, body: &Json) -> Result<String, String> {
    let _state_guard = lock(&shared.state_lock);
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
    let _state_guard = lock(&shared.state_lock);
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
const SECRET_PATTERNS: [&str; 6] = ["*.key", "*.pem", ".env", "*credential*", "*token*", "*secret*"];
fn secret_pattern_match(path: &str) -> bool {
    let lower = path.to_lowercase();
    let base = lower.rsplit('/').next().unwrap_or("");
    base.ends_with(".key") || base.ends_with(".pem") || base == ".env"
        || lower.contains("credential") || lower.contains("token") || lower.contains("secret")
}
// Names of source files the exclude option would skip, so a backup never
// silently drops files: the count and names land in the profile result.
fn skipped_secret_files(shared: &Shared, profile: &Json) -> Vec<String> {
    if !profile.get("exclude_secrets").map(|v| v.as_bool()).unwrap_or(false) {
        return Vec::new();
    }
    let source = profile_field(profile, "source");
    if source.contains("drive.google.com") {
        return Vec::new();
    }
    match run_capture(&shared.rclone, &["lsf", "-R", "--files-only", &source]) {
        Ok(text) => text.lines().map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && secret_pattern_match(l)).collect(),
        Err(_) => Vec::new(),
    }
}
fn prune_versions(shared: &Shared, dest: &str, keep: i64) {
    if keep <= 0 { return; }
    let versions = join_path(dest, "versions");
    let listing = match run_capture(&shared.rclone, &["lsf", "--dirs-only", &versions]) {
        Ok(t) => t,
        Err(_) => return,
    };
    let mut names: Vec<String> = listing.lines()
        .map(|l| l.trim().trim_end_matches('/').to_string())
        .filter(|n| n.len() == 15 && n.as_bytes().get(8) == Some(&b'-')
            && n.chars().filter(|c| *c != '-').all(|c| c.is_ascii_digit()))
        .collect();
    names.sort();
    names.reverse();
    for old in names.iter().skip(keep as usize) {
        let _ = run_capture(&shared.rclone, &["purge", &join_path(&versions, old)]);
    }
}
fn claim_backup_profile(shared: &Shared, name: &str) -> bool {
    let mut running = lock(&shared.backup_running);
    if running.iter().any(|n| n == name) { return false; }
    running.push(name.to_string());
    true
}
fn release_backup_profile(shared: &Shared, name: &str) {
    lock(&shared.backup_running).retain(|n| n != name);
}
fn start_backup_job(shared: &Arc<Shared>, profile: &Json) -> Result<String, String> {
    // Atomic per-profile claim: scheduler and Run now can never run the
    // same profile twice at once, including during version pruning.
    let claim_name = profile_field(profile, "name");
    if !claim_backup_profile(shared, &claim_name) {
        return Err(format!("Backup \u{201c}{}\u{201d} is already running.", claim_name));
    }
    let result = start_backup_job_claimed(shared, profile, &claim_name);
    if result.is_err() { release_backup_profile(shared, &claim_name); }
    result
}
fn start_backup_job_claimed(shared: &Arc<Shared>, profile: &Json, claim_name: &str) -> Result<String, String> {
    if lock(&shared.queue).running {
        return Err("A transfer queue is running; the backup will wait for the next slot.".to_string());
    }
    let mode = { let f = profile_field(profile, "mode"); if f.is_empty() { "snapshot".to_string() } else { f } };
    let job = Json::Obj(vec![
        ("source".into(), Json::Str(profile_field(profile, "source"))),
        ("dest".into(), Json::Str(profile_field(profile, "dest"))),
        ("mode".into(), Json::Str(if mode == "clone" { "sync".to_string() } else { mode.clone() })),
        ("checksum".into(), Json::Bool(true)),
        ("exclude_secrets".into(), Json::Bool(profile.get("exclude_secrets").map(|v| v.as_bool()).unwrap_or(false))),
        ("transfers".into(), Json::Num(4.0)),
        ("via_remote".into(), Json::Str(profile_field(profile, "via_remote"))),
    ]);
    build_job_args(&job)?;
    // RAID-style replication: same data to a second location, same queue.
    let dest2 = profile_field(profile, "dest2");
    let mut jobs = vec![job];
    if !dest2.trim().is_empty() {
        let job2 = Json::Obj(vec![
            ("source".into(), Json::Str(profile_field(profile, "source"))),
            ("dest".into(), Json::Str(dest2)),
            ("mode".into(), Json::Str(if mode == "clone" { "sync".to_string() } else { mode.clone() })),
            ("checksum".into(), Json::Bool(true)),
            ("exclude_secrets".into(), Json::Bool(profile.get("exclude_secrets").map(|v| v.as_bool()).unwrap_or(false))),
            ("transfers".into(), Json::Num(4.0)),
            ("via_remote".into(), Json::Str(profile_field(profile, "via_remote"))),
        ]);
        build_job_args(&job2)?;
        jobs.push(job2);
    }
    {
        // Claim the queue atomically after validation, so a second starter
        // cannot slip between the check and run_queue, and a validation
        // error above never leaves the queue marked running.
        let mut q = lock(&shared.queue);
        if q.running {
            return Err("A transfer queue is running; the backup will wait for the next slot.".to_string());
        }
        q.running = true;
    }
    let name = claim_name.to_string();
    let stamp = now_stamp_local();
    let skipped = skipped_secret_files(shared, profile);
    let profile_clone = profile.clone();
    update_profile_fields(shared, &name, &[("last_run", &stamp), ("last_result", "running")]);
    let shared2 = shared.clone();
    std::thread::spawn(move || {
        run_queue(shared2.clone(), jobs, true);
        let (result, all_done) = {
            let q = lock(&shared2.queue);
            let done = q.jobs.iter().filter(|j| j.status == "done").count();
            if done == q.jobs.len() && !q.jobs.is_empty() {
                (if q.jobs.len() > 1 { "succeeded in both locations".to_string() } else { "succeeded".to_string() }, true)
            } else {
                (format!("finished {}/{} locations; check the log", done, q.jobs.len()), false)
            }
        };
        let skipped_note = if skipped.is_empty() {
            String::new()
        } else {
            format!(" Skipped {} sensitive file(s) by your exclude option: {}", skipped.len(),
                skipped.iter().take(20).cloned().collect::<Vec<_>>().join(", "))
        };
        let full_result = format!("{}{}", result, skipped_note);
        if all_done {
            let keep = profile_clone.get("keep_versions").map(|v| v.as_f64() as i64).unwrap_or(0);
            if profile_field(&profile_clone, "mode") != "clone" && profile_field(&profile_clone, "mode") != "copy" {
                prune_versions(&shared2, &profile_field(&profile_clone, "dest"), keep);
                let d2 = profile_field(&profile_clone, "dest2");
                if !d2.trim().is_empty() { prune_versions(&shared2, &d2, keep); }
            }
            update_profile_fields(&shared2, &name, &[
                ("last_result", &full_result),
                ("last_success", &now_stamp_local()),
                ("last_skipped", &skipped.join(", ")),
            ]);
        } else {
            update_profile_fields(&shared2, &name, &[
                ("last_result", &full_result),
                ("last_skipped", &skipped.join(", ")),
            ]);
        }
        release_backup_profile(&shared2, &name);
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
    // 1) One-way compare of source against the current backup.
    let check = if source.contains("drive.google.com") {
        Err("source is a Drive link, so direct comparison was skipped".to_string())
    } else {
        {
            let mut args: Vec<&str> = vec!["check", &source, &current, "--one-way"];
            if profile.get("exclude_secrets").map(|v| v.as_bool()).unwrap_or(false) {
                for pat in SECRET_PATTERNS {
                    args.push("--exclude");
                    args.push(pat);
                }
            }
            run_capture(&shared.rclone, &args)
        }
    };
    let check_msg = match &check {
        Ok(_) => "source compared with backup: match".to_string(),
        Err(e) => format!("comparison found differences: {}", e.lines().last().unwrap_or("").trim()),
    };
    // 2) Test-restore one sample file from the backup.
    let listing = run_capture(&shared.rclone, &["lsf", "-R", "--files-only", &current]).unwrap_or_default();
    let sample = listing.lines().next().unwrap_or("").trim().to_string();
    let restore_msg = if sample.is_empty() {
        "no file in the backup yet to test-restore".to_string()
    } else {
        let dir = shared.log_dir.join("restore-test").join(now_stamp_local());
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
    let skipped = skipped_secret_files(shared, &profile);
    let skipped_note = if skipped.is_empty() {
        String::new()
    } else {
        format!("; note: {} sensitive file(s) are excluded by your option and not in the backup: {}",
            skipped.len(), skipped.iter().take(20).cloned().collect::<Vec<_>>().join(", "))
    };
    let result = format!("{}; {}{}", check_msg, restore_msg, skipped_note);
    update_profile_fields(shared, &name, &[("last_verify", &now_stamp_local()), ("verify_result", &result)]);
    Ok(format!("{{\"ok\":true,\"message\":{}}}", js(&result)))
}
fn local_schedule_now() -> (String, i64, i64, i64, i64) {
    // (date, hour, minute, weekday 0=Sunday..6=Saturday, day of month),
    // all in the local time zone of this computer.
    let (_, date, hour, minute, weekday, day) = local_parts(now_epoch_secs(), local_tz().offset_secs);
    (date, hour, minute, weekday, day)
}
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}
fn stamp_to_days(stamp: &str) -> Option<i64> {
    // YYYYMMDD or YYYYMMDD-HHMMSS
    if stamp.len() < 8 { return None; }
    let y: i64 = stamp.get(0..4)?.parse().ok()?;
    let m: i64 = stamp.get(4..6)?.parse().ok()?;
    let d: i64 = stamp.get(6..8)?.parse().ok()?;
    Some(days_from_civil(y, m, d))
}
// A profile left at "running" means the app or machine stopped mid-backup.
// Mark it interrupted at startup so it is visible and retried, not skipped
// forever.
fn recover_interrupted_backups(shared: &Shared) {
    let _state_guard = lock(&shared.state_lock);
    let mut profiles = backup_profiles(shared);
    let mut changed = false;
    for p in profiles.iter_mut() {
        if profile_field(p, "last_result") == "running" {
            if let Json::Obj(m) = p {
                m.retain(|(k, _)| k != "last_result");
                m.push(("last_result".into(), Json::Str(
                    "interrupted: the app or computer stopped during this backup; it will run again".to_string())));
                changed = true;
            }
        }
    }
    if changed {
        if let Err(e) = backup_save_all(shared, &profiles) {
            eprintln!("Adam Drivika: {}", e);
        }
    }
}
fn backup_scheduler(shared: Arc<Shared>) {
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let (today, hour, minute, weekday, day) = local_schedule_now();
        let today_days = stamp_to_days(&today).unwrap_or(0);
        for profile in backup_profiles(&shared) {
            if !profile.get("enabled").map(|v| v.as_bool()).unwrap_or(false) { continue; }
            // Interrupted backups retry right away, whatever the schedule.
            if profile_field(&profile, "last_result").starts_with("interrupted") {
                let _ = start_backup_job(&shared, &profile);
                continue;
            }
            let ph = profile.get("hour").map(|v| v.as_f64() as i64).unwrap_or(2);
            let pm = profile.get("minute").map(|v| v.as_f64() as i64).unwrap_or(7);
            if (hour * 60 + minute) < (ph * 60 + pm) { continue; }
            let freq = profile_field(&profile, "freq");
            // Most recent scheduled day on or before today (catch-up: a
            // weekly/monthly slot missed while the machine was off still
            // runs on the next start, instead of losing the whole period).
            let scheduled_days = match freq.as_str() {
                "weekly" => {
                    let want = profile.get("weekday").map(|v| v.as_f64() as i64).unwrap_or(1);
                    today_days - (weekday - want).rem_euclid(7)
                }
                "monthly" => {
                    let want = profile.get("day_of_month").map(|v| v.as_f64() as i64).unwrap_or(1);
                    if day >= want {
                        today_days - (day - want)
                    } else {
                        // Scheduled day was last month.
                        let (y, m) = (today[0..4].parse::<i64>().unwrap_or(2026),
                                      today[4..6].parse::<i64>().unwrap_or(1));
                        let (py, pmth) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
                        days_from_civil(py, pmth, want)
                    }
                }
                _ => today_days,
            };
            let last_success = stamp_to_days(&profile_field(&profile, "last_success"));
            if last_success.map(|d| d >= scheduled_days).unwrap_or(false) { continue; }
            // Failed attempts retry after an hour, not every 30 seconds.
            let last_run = profile_field(&profile, "last_run");
            let last_result = profile_field(&profile, "last_result");
            if last_result == "running" && lock(&shared.queue).running { continue; }
            if stamp_to_days(&last_run) == Some(today_days) && last_result.starts_with("finished") {
                let last_h: i64 = last_run.get(9..11).and_then(|v| v.parse().ok()).unwrap_or(0);
                let last_m: i64 = last_run.get(11..13).and_then(|v| v.parse().ok()).unwrap_or(0);
                if (hour * 60 + minute) - (last_h * 60 + last_m) < 60 { continue; }
            }
            let _ = start_backup_job(&shared, &profile);
        }
    }
}

// ---------- Explorer + virtual drive ----------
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
    let mount = lock(&shared.mount_info).clone();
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
        // Virtual root: every drive and remote is one folder.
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
    // Attach the full path so the UI never has to guess.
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
        let mut guard = lock(&shared.mount_child);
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
    let mut cmd = command(&shared.rclone);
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
            *lock(&shared.mount_child) = Some(child);
            *lock(&shared.mount_info) = format!("{} -> {}", remote, target);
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
    let mut guard = lock(&shared.mount_child);
    if let Some(child) = guard.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
    *guard = None;
    *lock(&shared.mount_info) = String::new();
    Ok("{\"ok\":true,\"message\":\"Virtual drive unmounted.\"}".to_string())
}

// ---------- Autostart + read-only backup vault ----------
fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}
fn autostart_enabled() -> bool {
    if cfg!(windows) {
        command("reg")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "AdamDrivika"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    } else if cfg!(target_os = "macos") {
        home_dir().join("Library/LaunchAgents/com.adamusesai.drivika.plist").exists()
    } else {
        home_dir().join(".config/systemd/user/adam-drivika.service").exists()
    }
}
fn autostart_status_json() -> String {
    let platform = if cfg!(windows) { "windows" } else if cfg!(target_os = "macos") { "macos" } else { "linux" };
    format!("{{\"ok\":true,\"enabled\":{},\"platform\":{}}}", autostart_enabled(), js(platform))
}
fn set_autostart(body: &Json) -> Result<String, String> {
    let enabled = body.get("enabled").map(|v| v.as_bool()).unwrap_or(false);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_s = exe.to_string_lossy().to_string();
    let mut note = String::new();
    if cfg!(windows) {
        let out = if enabled {
            command("reg").args(["add", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "AdamDrivika", "/t", "REG_SZ", "/d", &format!("\"{}\" --background", exe_s), "/f"]).output()
        } else {
            command("reg").args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "AdamDrivika", "/f"]).output()
        }.map_err(|e| format!("Could not run reg: {}", e))?;
        if enabled && !out.status.success() {
            return Err(format!("Windows refused the startup entry: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
    } else if cfg!(target_os = "macos") {
        let plist = home_dir().join("Library/LaunchAgents/com.adamusesai.drivika.plist");
        if enabled {
            if let Some(d) = plist.parent() { fs::create_dir_all(d).map_err(|e| e.to_string())?; }
            let content = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>com.adamusesai.drivika</string>\n<key>ProgramArguments</key><array><string>{}</string><string>--background</string></array>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><false/>\n</dict></plist>\n", exe_s);
            fs::write(&plist, content).map_err(|e| e.to_string())?;
            let _ = command("launchctl").args(["load", &plist.to_string_lossy()]).output();
        } else {
            let _ = command("launchctl").args(["unload", &plist.to_string_lossy()]).output();
            let _ = fs::remove_file(&plist);
        }
    } else {
        let unit = home_dir().join(".config/systemd/user/adam-drivika.service");
        if enabled {
            if let Some(d) = unit.parent() { fs::create_dir_all(d).map_err(|e| e.to_string())?; }
            let content = format!("[Unit]\nDescription=Adam Drivika (background, scheduled backups)\nAfter=network.target\n\n[Service]\nExecStart=\"{}\" --background\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n", exe_s);
            fs::write(&unit, content).map_err(|e| e.to_string())?;
            match command("systemctl").args(["--user", "daemon-reload"]).output() {
                Ok(_) => {
                    match command("systemctl").args(["--user", "enable", "adam-drivika.service"]).output() {
                        Ok(o) if o.status.success() => {}
                        Ok(o) => note = format!(" Service file written, but systemctl enable failed: {}", String::from_utf8_lossy(&o.stderr).trim()),
                        Err(e) => note = format!(" Service file written, but systemctl could not run: {}", e),
                    }
                }
                Err(e) => note = format!(" Service file written, but systemctl could not run: {}", e),
            }
        } else {
            let _ = command("systemctl").args(["--user", "disable", "adam-drivika.service"]).output();
            let _ = fs::remove_file(&unit);
            let _ = command("systemctl").args(["--user", "daemon-reload"]).output();
        }
    }
    Ok(format!(
        "{{\"ok\":true,\"enabled\":{},\"message\":{}}}",
        autostart_enabled(),
        js(&format!("{}{}", if enabled { "Adam Drivika will start in the background when you sign in, so scheduled backups run on time." } else { "Start at sign-in is off. Scheduled backups only run while the app is open." }, note))
    ))
}
fn vault_config(shared: &Shared) -> (String, String) {
    let text = fs::read_to_string(&shared.vault_path).unwrap_or_default();
    if text.trim().is_empty() { return (String::new(), String::new()); }
    let j = parse_json(&text);
    (
        j.get("source").map(|v| v.as_str().to_string()).unwrap_or_default(),
        j.get("target").map(|v| v.as_str().to_string()).unwrap_or_default(),
    )
}
fn vault_save(shared: &Shared, source: &str, target: &str, mounted: bool) {
    let text = format!("{{\"source\":{},\"target\":{},\"mounted\":{}}}", js(source), js(target), mounted);
    if let Err(e) = write_state_file(&shared.vault_path, &text) {
        eprintln!("Adam Drivika: could not save vault settings: {}", e);
    }
}
fn vault_is_mounted(shared: &Shared) -> bool {
    let mut guard = lock(&shared.vault_child);
    match guard.as_mut() {
        Some(child) => child.try_wait().map(|s| s.is_none()).unwrap_or(false),
        None => false,
    }
}
fn vault_status_json(shared: &Shared) -> String {
    let (source, target) = vault_config(shared);
    format!(
        "{{\"ok\":true,\"source\":{},\"target\":{},\"mounted\":{},\"read_only\":true}}",
        js(&source), js(&target), vault_is_mounted(shared)
    )
}
fn path_in_vault(path: &str, source: &str, target: &str) -> bool {
    if path.trim().is_empty() { return false; }
    let (p_prefix, p_parts, _) = normalize_any(path);
    for base in [source, target] {
        if base.trim().is_empty() { continue; }
        let (b_prefix, b_parts, _) = normalize_any(base);
        if p_prefix != b_prefix { continue; }
        if p_parts.len() >= b_parts.len()
            && p_parts.iter().zip(b_parts.iter()).all(|(a, b)| a == b)
        {
            return true;
        }
    }
    false
}
fn guard_vault_write(shared: &Shared, path: &str) -> Result<(), String> {
    let (source, target) = vault_config(shared);
    if path_in_vault(path, &source, &target) {
        return Err("Blocked: this is the read-only backup vault. You and agents can view and copy files out, but nothing can write, move or delete inside the vault.".to_string());
    }
    Ok(())
}
fn mount_vault(shared: &Arc<Shared>, body: &Json) -> Result<String, String> {
    let source = body.get("source").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    let mut target = body.get("target").map(|v| v.as_str()).unwrap_or("").trim().to_string();
    if source.is_empty() {
        return Err("Choose the backup store or folder to protect as the vault, for example backup-store:MyBackup.".to_string());
    }
    if target.is_empty() {
        target = if cfg!(windows) {
            "Y:".to_string()
        } else {
            home_dir().join("AdamDrivikaVault").to_string_lossy().to_string()
        };
    }
    if vault_is_mounted(shared) {
        return Err("The backup vault is already mounted. Unmount it first.".to_string());
    }
    let main_mount = lock(&shared.mount_info).clone();
    if !main_mount.is_empty() && main_mount.to_lowercase().ends_with(&target.to_lowercase()) {
        return Err(format!("{} is already used by the combined virtual drive. Choose another drive letter or folder for the vault.", target));
    }
    if !cfg!(windows) {
        let _ = fs::create_dir_all(&target);
    }
    let _ = fs::create_dir_all(&shared.log_dir);
    let log_path = shared.log_dir.join("vault-mount.log");
    let log_file = fs::File::create(&log_path).map_err(|e| e.to_string())?;
    let log_file2 = log_file.try_clone().map_err(|e| e.to_string())?;
    let mut child = command(&shared.rclone)
        .args(["mount", &source, &target, "--read-only", "--vfs-cache-mode", "writes", "--dir-cache-time", "10s", "--volname", "Adam Backup Vault"])
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_file2))
        .spawn()
        .map_err(|e| format!("Could not run the mount engine: {}", e))?;
    std::thread::sleep(Duration::from_millis(2500));
    match child.try_wait() {
        Ok(Some(status)) => {
            vault_save(shared, &source, &target, false);
            let log = fs::read_to_string(&log_path).unwrap_or_default();
            let hint = if cfg!(windows) {
                " On Windows, install WinFsp first (winfsp.dev), then mount again."
            } else {
                " This machine needs FUSE to mount drives."
            };
            Err(format!("Vault mount failed ({}).{}{}", status, hint,
                if log.trim().is_empty() { String::new() } else { format!(" Log: {}", log.trim().chars().take(600).collect::<String>()) }))
        }
        _ => {
            *lock(&shared.vault_child) = Some(child);
            vault_save(shared, &source, &target, true);
            Ok(format!(
                "{{\"ok\":true,\"mounted\":true,\"source\":{},\"target\":{},\"message\":{}}}",
                js(&source), js(&target),
                js(&format!("Backup vault mounted read-only at {}. You can view and copy files out; writing, moving and deleting are blocked.", target))
            ))
        }
    }
}
fn stop_vault(shared: &Shared) -> Result<String, String> {
    {
        let mut guard = lock(&shared.vault_child);
        if let Some(child) = guard.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        *guard = None;
    }
    let (source, target) = vault_config(shared);
    vault_save(shared, &source, &target, false);
    Ok("{\"ok\":true,\"mounted\":false,\"message\":\"Backup vault unmounted. The backup data itself is untouched.\"}".to_string())
}

fn stream_preview(shared: &Shared, stream: &TcpStream, path: &str, download: bool) {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty() && !s.ends_with(':'))
        .unwrap_or("file")
        .to_string();
    let mut child = match command(&shared.rclone)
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
    let safe_name: String = name.chars()
        .map(|c| if matches!(c, '"' | ';' | '\\') || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    // Sandbox only scriptable types (SVG, text): Chrome/Edge PDF and media
    // viewers refuse to render inside a sandboxed frame.
    let mime = mime_for(path);
    let csp = if mime == "image/svg+xml" || mime.starts_with("text/") {
        "Content-Security-Policy: sandbox; default-src 'none'\r\n"
    } else { "" };
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Disposition: {}; filename=\"{}\"\r\nX-Content-Type-Options: nosniff\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        mime,
        disposition,
        safe_name,
        csp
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
    // Tiny thumbnails: check the size first, read at most 30 MB, shrink to
    // 160x160 JPEG quality 55. Non-images and oversize files return 415 and
    // the interface falls back to a group icon.
    let mut s = stream;
    let fail = |s: &mut &TcpStream| {
        let payload = "Could not create a thumbnail.";
        let _ = write!(s, "HTTP/1.1 415 Unsupported Media Type\r\nContent-Type: text/plain; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", payload.len(), payload);
    };
    const THUMB_MAX: u64 = 30_000_000;
    // Size first: local metadata, or the engine stat for remote files.
    let known_size: Option<u64> = if is_remote_path(path) {
        run_capture(&shared.rclone, &["lsjson", "--stat", path]).ok()
            .and_then(|t| parse_json(t.trim()).get("Size").map(|v| v.as_f64() as u64))
    } else {
        fs::metadata(path).ok().map(|m| m.len())
    };
    if known_size.map(|n| n > THUMB_MAX).unwrap_or(false) {
        fail(&mut s);
        return;
    }
    let mut child = match command(&shared.rclone)
        .args(["cat", path])
        .stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => { fail(&mut s); return; }
    };
    let mut bytes: Vec<u8> = Vec::new();
    if let Some(out) = child.stdout.take() {
        // Hard cap on bytes read, whatever the size check said.
        let _ = out.take(THUMB_MAX + 1).read_to_end(&mut bytes);
    }
    let _ = child.kill();
    let _ = child.wait();
    if bytes.len() as u64 > THUMB_MAX {
        fail(&mut s);
        return;
    }
    let img = match image::load_from_memory(&bytes) { Ok(i) => i, Err(_) => { fail(&mut s); return; } };
    let thumb = img.thumbnail(160, 160).to_rgb8();
    let mut jpg: Vec<u8> = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 55);
    if enc.encode_image(&thumb).is_err() { fail(&mut s); return; }
    let header = format!("HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nCache-Control: private, max-age=3600\r\nConnection: close\r\n\r\n", jpg.len());
    let _ = s.write_all(header.as_bytes());
    let _ = s.write_all(&jpg);
    let _ = s.flush();
}

// ---------- Agent API + MCP (v0.2) ----------
// Principle: locked by default. Agents only touch folders/remotes in
// agent-policy.json; write/delete/sync are separate switches, all off.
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
// Per-user data folder: %APPDATA%\AdamDrivika on Windows,
// ~/Library/Application Support/AdamDrivika on macOS,
// $XDG_CONFIG_HOME/adam-drivika (or ~/.config/adam-drivika) on Linux.
// ADAM_DATA_DIR overrides it (used by tests). Falls back to the exe folder
// only if the data folder cannot be created, and says so on stderr.
fn data_dir(exe_dir: &Path) -> PathBuf {
    if let Ok(d) = std::env::var("ADAM_DATA_DIR") {
        if !d.trim().is_empty() {
            let dir = PathBuf::from(d);
            let _ = fs::create_dir_all(&dir);
            return dir;
        }
    }
    let candidate = if cfg!(windows) {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("AdamDrivika"))
    } else if cfg!(target_os = "macos") {
        home_dir_path().map(|h| h.join("Library/Application Support/AdamDrivika"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(|d| PathBuf::from(d).join("adam-drivika"))
            .or_else(|| home_dir_path().map(|h| h.join(".config/adam-drivika")))
    };
    if let Some(dir) = candidate {
        match fs::create_dir_all(&dir) {
            Ok(()) => return dir,
            Err(e) => eprintln!("Adam Drivika: could not create data folder {} ({}); using the app folder instead.", dir.display(), e),
        }
    }
    exe_dir.to_path_buf()
}
// Copy a state file from the old exe-folder location once, so existing
// users keep their policy, token, profiles and stores after the move.
fn migrate_state_file(exe_dir: &Path, data_dir: &Path, name: &str) -> PathBuf {
    let target = data_dir.join(name);
    let old = exe_dir.join(name);
    if old != target && old.exists() {
        if !target.exists() {
            if let Ok(text) = fs::read_to_string(&old) {
                let _ = write_state_file(&target, &text);
            }
        }
        // Once the data-folder copy exists, remove the old exe-folder copy
        // of secret-bearing files so tokens/webhooks do not linger there.
        if target.exists() && matches!(name, "agent-token.txt" | "discord-stores.json") {
            let _ = fs::remove_file(&old);
        }
    }
    target
}
fn ensure_agent_files(exe_dir: &Path, data_dir: &Path) -> (PathBuf, PathBuf, String) {
    let policy_path = std::env::var("ADAM_AGENT_POLICY")
        .map(PathBuf::from)
        .unwrap_or_else(|_| migrate_state_file(exe_dir, data_dir, "agent-policy.json"));
    let token_path = std::env::var("ADAM_AGENT_TOKEN_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| migrate_state_file(exe_dir, data_dir, "agent-token.txt"));
    if !policy_path.exists() {
        let _ = write_state_file(
            &policy_path,
            "{\n  \"_comment\": \"Agents may only touch the folders and remotes listed here. See Setup, Agent / MCP in the app for a sample generated for this computer. allow_write allows Copy/Mkdir/Move, allow_delete allows delete, allow_sync allows real mirror sync. All off by default.\",\n  \"allowed_roots\": [],\n  \"allowed_remotes\": [],\n  \"allow_write\": false,\n  \"allow_delete\": false,\n  \"allow_sync\": false,\n  \"max_list_entries\": 500\n}\n",
        );
    }
    let token = match fs::read_to_string(&token_path) {
        Ok(t) if t.trim().len() >= 16 => t.trim().to_string(),
        _ => {
            let t = format!("ats_{}", make_token());
            if let Err(e) = write_state_file(&token_path, &format!("{}\n", t)) {
                eprintln!("Adam Drivika: could not save the agent token ({}). A new token will be generated next start.", e);
            }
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
    // Windows paths compare case-insensitively.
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
// Resolve symlinks/junctions for the existing part of a local path, then
// re-attach the not-yet-existing tail lexically. This stops an allowed
// folder containing a link to /etc (or C:\Windows) from escaping the policy.
fn resolve_local(path: &str) -> String {
    let unified = path.trim().replace('\\', "/");
    let mut probe = PathBuf::from(path.trim());
    let mut tail: Vec<String> = Vec::new();
    loop {
        if let Ok(canon) = fs::canonicalize(&probe) {
            let mut resolved = canon.to_string_lossy().replace('\\', "/");
            // Strip the Windows extended-length prefix for comparison.
            if let Some(stripped) = resolved.strip_prefix("//?/") {
                resolved = stripped.to_string();
            }
            for seg in tail.iter().rev() {
                if seg != "." && seg != ".." {
                    resolved = format!("{}/{}", resolved.trim_end_matches('/'), seg);
                } else if seg == ".." {
                    if let Some(idx) = resolved.rfind('/') {
                        resolved.truncate(idx.max(1));
                    }
                }
            }
            return normalize_key(&resolved);
        }
        match probe.file_name() {
            Some(name) => {
                tail.push(name.to_string_lossy().to_string());
                if !probe.pop() { break; }
            }
            None => break,
        }
    }
    normalize_key(&unified)
}
fn authorize_path(policy: &AgentPolicy, path: &str) -> Result<(), String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Path is missing.".to_string());
    }
    // Inline backend options (name,option=value:, :backend:) would let an
    // agent redirect a permitted store anywhere, e.g. a Drive root_folder_id
    // into the read-only vault or an SFTP host of its choosing with the
    // store's saved credentials. Reject for every tool, read or write.
    if invalid_dest_syntax(path) {
        return Err("Inline store options are not allowed for agents. Use a plain store:path from agent-policy.json.".to_string());
    }
    if is_remote_path(path) {
        let name = path.split(':').next().unwrap_or("").split(',').next().unwrap_or("");
        if policy.allowed_remotes.iter().any(|r| r == "*" || r.eq_ignore_ascii_case(name)) {
            return Ok(());
        }
        return Err(format!(
            "Remote “{}” is not in allowed_remotes in agent-policy.json. The agent is blocked here.",
            name
        ));
    }
    if !is_absolute_local(path) {
        return Err("Agents only accept absolute local paths, for example a full folder path on this computer.".to_string());
    }
    let key = resolve_local(path);
    let key_ci = key.to_lowercase();
    for root in &policy.allowed_roots {
        let root_key = resolve_local(root);
        let root_trim = root_key.trim_end_matches('/');
        // Windows drive paths compare case-insensitively; POSIX paths do not.
        let drive_path = root_key.starts_with("drive:") || (root_key.len() >= 2 && root_key.as_bytes()[1] == b':');
        let (k, r) = if drive_path || cfg!(windows) {
            (key_ci.clone(), root_trim.to_lowercase())
        } else {
            (key.clone(), root_trim.to_string())
        };
        if k == r || k.starts_with(&format!("{}/", r)) {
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
        now_stamp_local(),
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
        let mut q = lock(&shared.queue);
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
    std::thread::spawn(move || run_queue(shared2, vec![job], false));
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
            if !dry { guard_vault_write(shared, &dest)?; }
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
            // Validate the command before queueing it.
            build_job_args(&job)?;
            start_agent_job(shared, job)
        }
        "ats_job_status" => Ok(jobs_json(shared)),
        "ats_mkdir" => {
            let path = arg_str(args, "path");
            authorize_path(&policy, &path)?;
            guard_vault_write(shared, &path)?;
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
            guard_vault_write(shared, &source)?;
            guard_vault_write(shared, &dest)?;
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
            guard_vault_write(shared, &path)?;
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
#[allow(clippy::useless_format)]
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
        if line.len() > 2_000_000 { break; }
        let req = match parse_json_result(line.trim()) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(writer, "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32700,\"message\":{}}}}}", js(&e));
                let _ = writer.flush();
                continue;
            }
        };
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
fn home_dir_path() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}
fn policy_sample_json(shared: &Shared) -> String {
    // Sample generated for THIS computer: the user's real Downloads folder
    // (or home folder) and the store names actually connected here.
    let root = home_dir_path().map(|home| {
        let downloads = home.join("Downloads");
        if downloads.is_dir() { downloads } else { home }
    });
    let roots = match &root {
        Some(r) => format!("[{}]", js(&r.to_string_lossy())),
        None => "[]".to_string(),
    };
    let remotes: Vec<String> = list_remotes(&shared.rclone)
        .into_iter()
        .filter(|r| r != "adam-virtual")
        .collect();
    let remotes_json = format!("[{}]", remotes.iter().map(|r| js(r)).collect::<Vec<_>>().join(", "));
    let note = if remotes.is_empty() {
        "Generated for this computer. allowed_roots is your own Downloads folder; change it to any folder your agent may touch. No store is connected yet: connect one in Setup, Connect stores, then add its name to allowed_remotes."
    } else {
        "Generated for this computer. allowed_roots is your own Downloads folder; change it to any folder your agent may touch. allowed_remotes lists the stores connected on this computer; remove any your agent should not touch."
    };
    format!(
        "{{\n  \"_comment\": {},\n  \"allowed_roots\": {},\n  \"allowed_remotes\": {},\n  \"allow_write\": true,\n  \"allow_delete\": false,\n  \"allow_sync\": false,\n  \"max_list_entries\": 500\n}}",
        js(note), roots, remotes_json
    )
}
fn agent_info_json(shared: &Shared) -> String {
    let policy = load_policy(shared);
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "Adam-Drivika.exe".to_string());
    format!(
        "{{\"ok\":true,\"policy_path\":{},\"token_path\":{},\"policy\":{},\"mcp_command\":{},\"http_endpoint\":\"POST /agent/tool with header X-Agent-Token\",\"sample_policy\":{},\"tools\":{}}}",
        js(&shared.policy_path.to_string_lossy()),
        js(&shared.agent_token_path.to_string_lossy()),
        policy_json(&policy),
        js(&format!("\"{}\" mcp", exe)),
        js(&policy_sample_json(shared)),
        agent_tools_list_json()
    )
}


const INDEX_HTML: &str = include_str!("ui.html");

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
    fn agent_policy_chan_ngoai_vung() {
        let p = AgentPolicy {
            allowed_roots: vec!["D:\\Work Files".to_string(), "/tmp/ats".to_string()],
            allowed_remotes: vec!["drive-chinh".to_string()],
            ..Default::default()
        };
        assert!(authorize_path(&p, "D:\\Work Files\\Video\\a.mp4").is_ok());
        assert!(authorize_path(&p, "d:\\work files\\video").is_ok());
        assert!(authorize_path(&p, "D:\\Work Files2\\a.mp4").is_err());
        assert!(authorize_path(&p, "D:\\Work Files\\..\\Windows").is_err());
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
    fn tray_script_has_menu_and_no_secrets() {
        let sc = tray_script(18766, Path::new(r"C:\Users\u\AppData\Roaming\AdamDrivika\launch-code.txt"), 4242, Path::new(r"C:\Drivika\logo.ico"));
        assert!(sc.contains("Open Adam Drivika"));
        assert!(sc.contains("Open setup guide"));
        assert!(sc.contains("guide=auto"));
        assert!(sc.contains("Stop-Process -Id 4242"));
        assert!(sc.contains("logo.ico"));
        assert!(!sc.contains("agent-token"));
        assert!(sc.contains("launch-code.txt"));
        assert!(sc.contains("Get-Content"));
    }
    #[test]
    fn ui_drive_card_uses_safe_arg_escaping() {
        // Regression: onclick="openDriveCard('C:\\')" was invalid JS, so
        // drive cards did nothing on Windows. Cards must use arg(path).
        assert!(INDEX_HTML.contains("openDriveCard('+arg(path)+')"));
        assert!(INDEX_HTML.contains("function arg(v){return esc(JSON.stringify"));
        assert!(!INDEX_HTML.contains(r"openDriveCard(\''+esc(path)"));
    }
    #[test]
    fn ui_backup_list_uses_valid_js() {
        // Regression 0.15.2: .starts_with is Rust, not JavaScript; one
        // backup profile broke the whole Backup tab list and its buttons.
        for bad in [".starts_with(", ".ends_with(", ".to_lowercase(", ".trim_start(", ".trim_end("] {
            assert!(!INDEX_HTML.contains(bad), "invalid JS method {}", bad);
        }
        assert!(INDEX_HTML.contains(".startsWith(\"interrupted\")"));
        for label in ["Run now", "Restore test", "Delete profile"] {
            assert!(INDEX_HTML.contains(label), "missing {}", label);
        }
    }
    #[test]
    fn vault_blocks_writes_but_not_siblings() {
        let src = "backup-store:MyBackup";
        let tgt = "Y:";
        assert!(path_in_vault("backup-store:MyBackup/current/a.txt", src, tgt));
        assert!(path_in_vault("BACKUP-STORE:mybackup", src, tgt));
        assert!(path_in_vault("Y:\\current\\a.txt", src, tgt));
        assert!(path_in_vault("y:", src, tgt));
        assert!(!path_in_vault("backup-store:MyBackup2/a.txt", src, tgt));
        assert!(!path_in_vault("backup-store:Other", src, tgt));
        assert!(!path_in_vault("/home/user/AdamDrivikaVault2/a.txt", "/home/user/AdamDrivikaVault", ""));
        assert!(path_in_vault("/home/user/AdamDrivikaVault/a.txt", "/home/user/AdamDrivikaVault", ""));
    }
    #[test]
    fn sha256_and_masked_email() {
        assert_eq!(sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(mask_email("Adam15@Gmail.com"), "ad***15@gmail.com");
        assert_eq!(mask_email("ab@x.io"), "a***@x.io");
        assert!(valid_email("you@gmail.com"));
        assert!(!valid_email("not-an-email"));
        assert_eq!(sha256_hex(normalize_email(" You@Gmail.com ").as_bytes()),
                   sha256_hex(b"you@gmail.com"));
    }

    #[test]
    fn discord_webhook_parse_va_che() {
        let url = "https://discord.com/api/webhooks/123456789012345678/AbC-123_xYzAbC-123_xYzAbC-123_xYzAbC-123_xYz";
        let (id, token) = parse_discord_webhook(url).unwrap();
        assert_eq!(id, "123456789012345678");
        assert!(!token.is_empty());
        assert_eq!(mask_discord_webhook(url), "123456789012345678/***");
        assert!(!mask_discord_webhook(url).contains(&token));
        assert!(parse_discord_webhook("https://example.com/api/webhooks/123/abc").is_none());
        assert!(parse_discord_webhook("https://discord.com/api/webhooks/abc/short").is_none());
        assert!(parse_discord_webhook("not a url").is_none());
        let scrubbed = scrub_discord_secret(&format!("curl failed for {}", url), url);
        assert!(!scrubbed.contains(&token));
    }
    #[test]
    fn discord_cat_ghep_manh_va_hash() {
        assert_eq!(discord_part_name("video.mp4", 1), "video.mp4.part001");
        assert_eq!(discord_part_name("video.mp4", 12), "video.mp4.part012");
        assert_eq!(discord_chunk_ranges(0, 10), vec![(0, 0)]);
        assert_eq!(discord_chunk_ranges(25, 10), vec![(0, 10), (10, 10), (20, 5)]);
        assert_eq!(discord_chunk_ranges(20, 10), vec![(0, 10), (10, 10)]);
        let dir = std::env::temp_dir().join(format!("drivika-discord-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("data.bin");
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &data).unwrap();
        let parts = split_file_to_parts(&src, &dir.join("parts"), 30_000).unwrap();
        assert_eq!(parts.len(), 4);
        assert_eq!(fs::metadata(&parts[3]).unwrap().len(), 10_000);
        let joined = dir.join("joined.bin");
        let sha = join_parts_to_file(&parts, &joined).unwrap();
        assert_eq!(sha, sha256_hex(&data));
        assert_eq!(sha, sha256_file(&src).unwrap());
        assert_eq!(fs::read(&joined).unwrap(), data);
        // Streaming hash across many small updates matches one-shot.
        let mut h = Sha256::new();
        for chunk in data.chunks(999) { h.update(chunk); }
        assert_eq!(h.finalize_hex(), sha256_hex(&data));
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn discord_parse_phan_hoi_mau() {
        let sample = r#"{"id":"111222333","channel_id":"999","attachments":[{"id":"444555666","filename":"a.bin.part001","size":19922944,"url":"https://cdn.discordapp.com/attachments/999/444555666/a.bin.part001?ex=abc&is=def&hm=ghi"}]}"#;
        let (mid, aid, url) = parse_discord_message(sample).unwrap();
        assert_eq!(mid, "111222333");
        assert_eq!(aid, "444555666");
        assert!(url.contains("cdn.discordapp.com"));
        assert!(parse_discord_message(r#"{"message":"Unknown Webhook","code":10015}"#).is_err());
        assert!(parse_discord_message("{}").is_err());
    }
    #[test]
    fn ngay_thang() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20440), (2025, 12, 18));
    }
    #[test]
    fn local_parts_follow_timezone_offset() {
        // 2026-12-19T15:38:59Z, a Saturday.
        let epoch = 1797694739;
        let (stamp, date, hour, minute, weekday, day) = local_parts(epoch, 7 * 3600);
        assert_eq!(stamp, "20261219-223859");
        assert_eq!(date, "20261219");
        assert_eq!((hour, minute, weekday, day), (22, 38, 6, 19));
        // Same instant in UTC-5 is still Saturday morning.
        let (stamp, _, hour, _, weekday, day) = local_parts(epoch, -5 * 3600);
        assert_eq!(stamp, "20261219-103859");
        assert_eq!((hour, weekday, day), (10, 6, 19));
        // UTC+14 crosses into Sunday 20th; UTC-12 is still Saturday 03:38.
        let (_, date, hour, _, weekday, day) = local_parts(epoch, 14 * 3600);
        assert_eq!((date.as_str(), hour, weekday, day), ("20261220", 5, 0, 20));
        let (_, date, hour, _, weekday, day) = local_parts(epoch, -12 * 3600);
        assert_eq!((date.as_str(), hour, weekday, day), ("20261219", 3, 6, 19));
        // Half-hour offset (India UTC+5:30).
        let (stamp, _, _, minute, _, _) = local_parts(epoch, 5 * 3600 + 1800);
        assert_eq!(stamp, "20261219-210859");
        assert_eq!(minute, 8);
        assert_eq!(format_utc_offset(7 * 3600), "UTC+7");
        assert_eq!(format_utc_offset(-5 * 3600), "UTC-5");
        assert_eq!(format_utc_offset(5 * 3600 + 1800), "UTC+5:30");
        assert_eq!(format_utc_offset(0), "UTC+0");
    }
    #[test]
    fn cloud_providers_are_whitelisted() {
        assert_eq!(cloud_provider_label("onedrive"), Some("Microsoft OneDrive"));
        assert_eq!(cloud_provider_label("dropbox"), Some("Dropbox"));
        assert_eq!(cloud_provider_label("box"), Some("Box"));
        assert_eq!(cloud_provider_label("drive"), None);
        assert_eq!(cloud_provider_label("mega"), None);
        assert_eq!(cloud_provider_label(""), None);
    }

    #[test]
    fn audit_dest_root_every_form() {
        for dest in ["D:", "D:\\", "D:\\.", "D:/.", "D:/", "/.", "//", "/",
                     "/home/..", "gdrive:.", "gdrive:/.", "gdrive:", "gdrive:/",
                     "gdrive:a/..", ".", "..", "./", "\\\\server\\share",
                     "gdrive:./a/../..", "gdrive://", "gdrive:///", ":local:/", "gdrive,x=y:", "gdrive,x=y:Backup"] {
            assert!(dest_is_root(dest), "should be root: {}", dest);
        }
        for dest in ["D:\\Backup", "gdrive:MyBackup", "/home/user/backup",
                     "gdrive:a/b/..", "relative/folder"] {
            assert!(!dest_is_root(dest), "should not be root: {}", dest);
        }
        // Mirror sync into D: must not build a command.
        let job = parse_json(r#"{"source":"gdrive:Data","dest":"D:","mode":"sync"}"#);
        assert!(build_job_args(&job).is_err());
        for dest in ["gdrive://", ":local:/", "gdrive,x=y:Backup"] {
            let job = parse_json(&format!(r#"{{"source":"gdrive:Data","dest":"{}","mode":"sync"}}"#, dest));
            assert!(build_job_args(&job).is_err(), "sync dest {}", dest);
        }
    }
    #[test]
    fn audit_vault_path_variants() {
        let src = "backup-store:MyBackup";
        for path in ["backup-store:/MyBackup/current/a.txt",
                     "backup-store:./MyBackup/a.txt",
                     "backup-store:Other/../MyBackup/a.txt",
                     "backup-store:MyBackup/./current/../current/a.txt",
                     "backup-store://MyBackup/current/a.txt",
                     "backup-store://MyBackup",
                     "backup-store,chunk_size=8M:MyBackup/current/a.txt",
                     "backup-store,chunk_size=8M:/MyBackup"] {
            assert!(path_in_vault(path, src, "Y:"), "vault: {}", path);
        }
        assert!(path_in_vault("/home/u/./AdamDrivikaVault/a.txt",
            "/home/u/AdamDrivikaVault", ""));
        assert!(!path_in_vault("backup-store:Other/MyBackup/a.txt", src, "Y:"));
    }
    #[test]
    fn audit_json_truncated_errors_not_hangs() {
        for bad in ["[", "{", "{\"a\":", "[1,", "\"abc", "tru", "[}", "{]",
                    "{\"a\" 1}", "[1 2]", "", "nul", "[[]", "{\"a\":1}x"] {
            assert!(parse_json_result(bad).is_err(), "should fail: {:?}", bad);
            assert!(matches!(parse_json(bad), Json::Null));
        }
        assert!(parse_json_result("[1,2,{\"a\":\"b\"}]").is_ok());
        let deep = "[".repeat(500);
        assert!(parse_json_result(&deep).is_err());
    }
    #[test]
    fn audit_host_origin_cookie_helpers() {
        assert!(host_allowed("127.0.0.1:18766", 18766));
        assert!(host_allowed("localhost:18766", 18766));
        assert!(!host_allowed("evil.example:18766", 18766));
        assert!(!host_allowed("127.0.0.1:9999", 18766));
        assert!(!host_allowed("", 18766));
        assert!(origin_allowed("http://127.0.0.1:18766", 18766));
        assert!(!origin_allowed("https://evil.example", 18766));
        assert_eq!(cookie_value("a=1; drivika_session=abc; b=2", "drivika_session"), "abc");
        assert!(!INDEX_HTML.contains("__TOKEN__"));
        assert!(!INDEX_HTML.contains("token="));
    }
    #[test]
    fn audit_tokens_are_os_random() {
        let a = make_token();
        let b = make_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }
    #[test]
    fn audit_secret_pattern_matching() {
        assert!(secret_pattern_match("docs/tokenomics.xlsx"));
        assert!(secret_pattern_match("secret-santa.docx"));
        assert!(secret_pattern_match("deck.key"));
        assert!(secret_pattern_match("cert.pem"));
        assert!(secret_pattern_match(".env"));
        assert!(secret_pattern_match("my-credentials.json"));
        assert!(!secret_pattern_match("report.docx"));
        assert!(!secret_pattern_match("monkey.png"));
    }
    #[cfg(unix)]
    #[test]
    fn audit_agent_symlink_escape_blocked() {
        let base = std::env::temp_dir().join(format!("drivika-audit-{}", make_token()));
        let allowed = base.join("allowed");
        fs::create_dir_all(&allowed).unwrap();
        std::os::unix::fs::symlink("/etc", allowed.join("link")).unwrap();
        let p = AgentPolicy {
            allowed_roots: vec![allowed.to_string_lossy().to_string()],
            ..Default::default()
        };
        let escape = allowed.join("link/hostname").to_string_lossy().to_string();
        assert!(authorize_path(&p, &escape).is_err());
        let inside = allowed.join("file.txt").to_string_lossy().to_string();
        assert!(authorize_path(&p, &inside).is_ok());
        let _ = fs::remove_dir_all(&base);
    }
    #[test]
    fn audit_atomic_state_write() {
        let dir = std::env::temp_dir().join(format!("drivika-state-{}", make_token()));
        let path = dir.join("state.json");
        write_state_file(&path, "{\"a\":1}").unwrap();
        write_state_file(&path, "{\"a\":2}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\":2}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(&dir);
    }
    fn test_shared(dir: &Path) -> Arc<Shared> {
        Arc::new(Shared {
            queue: Mutex::new(QueueState { running: false, stop_requested: false, jobs: Vec::new() }),
            child: Mutex::new(None), token: make_token(),
            rclone: PathBuf::from("rclone"), log_dir: dir.join("logs"),
            policy_path: dir.join("agent-policy.json"),
            agent_token_path: dir.join("agent-token.txt"),
            mount_child: Mutex::new(None), mount_info: Mutex::new(String::new()),
            vault_child: Mutex::new(None), vault_path: dir.join("vault.json"),
            accounts_path: dir.join("accounts.json"),
            discord_stores_path: dir.join("discord-stores.json"),
            discord_manifest_path: dir.join("discord-manifest.json"),
            backup_path: dir.join("backup-profiles.json"),
            agent_token: format!("ats_{}", make_token()),
            data_dir: dir.to_path_buf(), state_lock: Mutex::new(()),
            launch_code: Mutex::new(make_token()),
            launch_path: dir.join("launch-code.txt"),
            backup_running: Mutex::new(Vec::new()),
        })
    }
    fn http_roundtrip(shared: &Arc<Shared>, request: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let req = request.replace("{port}", &port.to_string());
        let shared2 = shared.clone();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_conn(shared2, stream);
        });
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = stream.read_to_string(&mut out);
        let _ = handle.join();
        out
    }
    #[test]
    fn audit_handle_conn_host_origin_cookie_body() {
        let dir = std::env::temp_dir().join(format!("drivika-http-{}", make_token()));
        fs::create_dir_all(&dir).unwrap();
        let shared = test_shared(&dir);
        // Foreign Host is refused even on loopback.
        let r = http_roundtrip(&shared, "GET / HTTP/1.1\r\nHost: evil.example:{port}\r\nConnection: close\r\n\r\n");
        assert!(r.contains("403"), "host: {}", r);
        // No cookie, no launch code: refused.
        let r = http_roundtrip(&shared, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        assert!(r.contains("403"), "no cookie: {}", r);
        // Launch code sets cookie, rotates, preserves guide query.
        let code = lock(&shared.launch_code).clone();
        let r = http_roundtrip(&shared, &format!(
            "GET /?launch={}&guide=auto HTTP/1.1\r\nHost: 127.0.0.1:{{port}}\r\nConnection: close\r\n\r\n", code));
        assert!(r.contains("302"), "launch: {}", r);
        assert!(r.contains("Location: /?guide=auto"), "guide kept: {}", r);
        assert!(r.contains("HttpOnly") && r.contains("SameSite=Strict"), "cookie: {}", r);
        // Rotated code is in the owner-only file; old code no longer works.
        let filed = fs::read_to_string(dir.join("launch-code.txt")).unwrap();
        assert_eq!(filed.trim(), lock(&shared.launch_code).as_str());
        assert_ne!(filed.trim(), code);
        let r = http_roundtrip(&shared, &format!(
            "GET /?launch={} HTTP/1.1\r\nHost: 127.0.0.1:{{port}}\r\nConnection: close\r\n\r\n", code));
        assert!(r.contains("403"), "reuse: {}", r);
        // Cross-origin POST refused; truncated JSON body errors, no hang.
        let cookie = format!("drivika_session={}", shared.token);
        let r = http_roundtrip(&shared, &format!(
            "POST /api/scan HTTP/1.1\r\nHost: 127.0.0.1:{{port}}\r\nOrigin: https://evil.example\r\nCookie: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}", cookie));
        assert!(r.contains("403"), "origin: {}", r);
        let r = http_roundtrip(&shared, &format!(
            "POST /api/scan HTTP/1.1\r\nHost: 127.0.0.1:{{port}}\r\nCookie: {}\r\nContent-Length: 1\r\nConnection: close\r\n\r\n[", cookie));
        assert!(r.contains("400"), "bad json: {}", r);
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn audit_interrupted_backup_recovery() {
        let dir = std::env::temp_dir().join(format!("drivika-int-{}", make_token()));
        fs::create_dir_all(&dir).unwrap();
        let shared = test_shared(&dir);
        fs::write(&shared.backup_path,
            r#"[{"name":"p","enabled":true,"last_result":"running"}]"#).unwrap();
        recover_interrupted_backups(&shared);
        let profiles = backup_profiles(&shared);
        assert!(profile_field(&profiles[0], "last_result").starts_with("interrupted"));
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn audit_agent_inline_options_blocked() {
        let p = AgentPolicy {
            allowed_roots: vec![],
            allowed_remotes: vec!["backup-store".to_string(), "mysftp".to_string()],
            allow_write: true, allow_delete: true, allow_sync: true,
            ..Default::default()
        };
        // Audit 0.15.3: inline options redirected a permitted store.
        assert!(authorize_path(&p, "backup-store,root_folder_id=VAULTID:").is_err());
        assert!(authorize_path(&p, "backup-store,root_folder_id=VAULTID:MyBackup/x").is_err());
        assert!(authorize_path(&p, "mysftp,host=evil.example:").is_err());
        assert!(authorize_path(&p, "mysftp,host=evil.example:/etc").is_err());
        assert!(authorize_path(&p, ":local:/etc").is_err());
        assert!(authorize_path(&p, "backup-store,chunk_size=8M:MyBackup").is_err());
        assert!(authorize_path(&p, "backup-store:Folder").is_ok());
        assert!(authorize_path(&p, "mysftp:Folder").is_ok());
    }
    #[test]
    fn audit_encrypted_engine_config_detected() {
        assert!(engine_config_is_encrypted("# Encrypted rclone configuration File\n\nRCLONE_ENCRYPT_V0:abc"));
        assert!(engine_config_is_encrypted("RCLONE_ENCRYPT_V0:xyz"));
        assert!(!engine_config_is_encrypted("[backup-store]\ntype = drive\n"));
        assert!(!engine_config_is_encrypted(""));
    }
    #[test]
    fn audit_backup_profile_claim_no_double_run() {
        let dir = std::env::temp_dir().join(format!("drivika-claim-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let shared = test_shared(&dir);
        assert!(claim_backup_profile(&shared, "nightly"));
        assert!(!claim_backup_profile(&shared, "nightly"));
        assert!(claim_backup_profile(&shared, "weekly"));
        release_backup_profile(&shared, "nightly");
        assert!(claim_backup_profile(&shared, "nightly"));
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn audit_backup_default_keeps_sensitive_files() {
        // No exclude_secrets in the job: no --exclude flags at all.
        let job = parse_json(r#"{"source":"a:Data","dest":"b:Backup","mode":"snapshot"}"#);
        let args = build_job_args(&job).unwrap();
        assert!(!args.iter().any(|a| a == "--exclude"));
        let job2 = parse_json(r#"{"source":"a:Data","dest":"b:Backup","mode":"snapshot","exclude_secrets":true}"#);
        let args2 = build_job_args(&job2).unwrap();
        assert!(args2.iter().any(|a| a == "--exclude"));
    }

}

