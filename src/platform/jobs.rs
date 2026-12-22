//! Job management and scheduled sync definitions (FastCopy parity).
//!
//! Stores user-defined jobs in `%APPDATA%\SuperCopy\jobs.json` with fallback
//! to the application directory. Provides helpers to register tasks with
//! the native Windows Task Scheduler 2.0 COM API under `\SuperCopyPro`.

use std::fs;
use std::path::PathBuf;

/// Subfolder inside Windows Task Scheduler used for SuperCopy Pro tasks.
pub const TASK_SCHEDULER_FOLDER: &str = "\\SuperCopyPro";

/// Process creation flag to suppress transient console windows on Win32 CLI fallbacks.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Categorized outcome for Windows Task Scheduler HRESULT / Win32 errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerErrorKind {
    NotFound,
    AccessDenied,
    Other,
}

/// Classifies a COM / Win32 HRESULT from Windows Task Scheduler.
pub fn classify_hresult(code: i32) -> SchedulerErrorKind {
    const ERR_FILE_NOT_FOUND: i32 = 0x8007_0002u32 as i32;
    const ERR_PATH_NOT_FOUND: i32 = 0x8007_0003u32 as i32;
    const ERR_ACCESS_DENIED: i32 = 0x8007_0005u32 as i32;
    const ERR_E_ACCESSDENIED: i32 = 0x8000_4005u32 as i32; // generic fallback check
    let _ = ERR_E_ACCESSDENIED;
    match code {
        ERR_FILE_NOT_FOUND | ERR_PATH_NOT_FOUND => SchedulerErrorKind::NotFound,
        ERR_ACCESS_DENIED => SchedulerErrorKind::AccessDenied,
        _ => SchedulerErrorKind::Other,
    }
}

/// Decodes raw process stdout/stderr bytes from Windows tools (UTF-8 first, then active OEM/ANSI code page).
///
/// Prevents CP950/Big5 or CP932/CP936 console output on localized Windows builds from turning
/// into U+FFFD replacement mojibake.
pub fn decode_oem_or_utf8(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.trim_matches('\0').to_owned();
    }
    use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, CP_OEMCP, MB_ERR_INVALID_CHARS};
    for code_page in [CP_OEMCP, CP_ACP] {
        // SAFETY: `bytes` is a non-empty valid byte slice for the duration of both calls.
        let required = unsafe {
            MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes, None)
        };
        if required > 0 {
            let mut wide = vec![0u16; required as usize];
            let written = unsafe {
                MultiByteToWideChar(code_page, MB_ERR_INVALID_CHARS, bytes, Some(&mut wide))
            };
            if written > 0 {
                wide.truncate(written as usize);
                return String::from_utf16_lossy(&wide).trim_matches('\0').to_owned();
            }
        }
    }
    // Best-effort OEM decode without strict flag before falling back to lossy UTF-8.
    let required = unsafe { MultiByteToWideChar(CP_OEMCP, Default::default(), bytes, None) };
    if required > 0 {
        let mut wide = vec![0u16; required as usize];
        let written = unsafe {
            MultiByteToWideChar(CP_OEMCP, Default::default(), bytes, Some(&mut wide))
        };
        if written > 0 {
            wide.truncate(written as usize);
            return String::from_utf16_lossy(&wide).trim_matches('\0').to_owned();
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// A named copy/sync job.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JobDefinition {
    /// Unique name of the job (e.g. "DailyBackup").
    pub name: String,
    /// Source path(s). Multiple paths are separated by semicolons or newlines.
    pub source: String,
    /// Destination directory path.
    pub destination: String,
    /// Transfer mode (e.g. "Diff (Size/Date)", "Sync (Size/Date)").
    pub mode: String,
    /// Include wildcard pattern (e.g. "*.docx;*.xlsx").
    pub include_filter: String,
    /// Exclude wildcard pattern (e.g. "*.tmp;.git\*").
    pub exclude_filter: String,
    /// Cryptographically verify after copy.
    pub verify: bool,
    /// Preserve ACL security descriptors.
    pub preserve_acl: bool,
    /// Preserve timestamps.
    pub preserve_timestamps: bool,
    /// Scheduled interval or trigger (e.g. "Daily 02:00" or empty for manual).
    pub schedule: String,
    /// Explicit opt-in allowing unattended/scheduled Sync jobs to delete extra destination files.
    /// Defaults to `false` for backward compatibility and safety.
    pub allow_sync_delete: bool,
}

/// Directory where `jobs.json` is stored.
pub fn jobs_dir() -> PathBuf {
    if let Ok(app_data) = std::env::var("APPDATA") {
        let p = PathBuf::from(app_data).join("SuperCopy");
        let _ = fs::create_dir_all(&p);
        p
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

/// Path to `jobs.json`.
///
/// `SUPERCOPY_JOBS_FILE` overrides it (integration tests and portable/scripted runs use that so
/// they never touch the real user profile).
pub fn jobs_file_path() -> PathBuf {
    if let Ok(custom) = std::env::var("SUPERCOPY_JOBS_FILE") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    jobs_dir().join("jobs.json")
}

/// Escapes a string for JSON output.
fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Single-pass JSON string unescape for the hand-written jobs reader.
///
/// A chained `replace()` (the previous implementation) double-processed Windows path separators:
/// `"C:\\backup\\target"` became `C:\backup<TAB>arget` because the escaped `\\` was not collapsed
/// before the `\t` escape was looked for. One pass fixes that.
fn unescape_json_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\x08'),
            Some('f') => out.push('\x0C'),
            Some('u') => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    if let Some(digit) = chars.next() {
                        hex.push(digit);
                    }
                }
                if let Ok(code) = u32::from_str_radix(&hex, 16) {
                    if let Some(decoded) = char::from_u32(code) {
                        out.push(decoded);
                    }
                }
            }
            Some(other) => {
                // Unknown escape: keep it verbatim instead of silently dropping data.
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Serializes jobs to hand-written JSON.
pub fn serialize_jobs(jobs: &[JobDefinition]) -> String {
    let mut out = String::from("[\n");
    for (i, j) in jobs.iter().enumerate() {
        out.push_str("  {\n");
        out.push_str(&format!("    \"name\": \"{}\",\n", escape_json(&j.name)));
        out.push_str(&format!("    \"source\": \"{}\",\n", escape_json(&j.source)));
        out.push_str(&format!("    \"destination\": \"{}\",\n", escape_json(&j.destination)));
        out.push_str(&format!("    \"mode\": \"{}\",\n", escape_json(&j.mode)));
        out.push_str(&format!("    \"include_filter\": \"{}\",\n", escape_json(&j.include_filter)));
        out.push_str(&format!("    \"exclude_filter\": \"{}\",\n", escape_json(&j.exclude_filter)));
        out.push_str(&format!("    \"verify\": {},\n", j.verify));
        out.push_str(&format!("    \"preserve_acl\": {},\n", j.preserve_acl));
        out.push_str(&format!("    \"preserve_timestamps\": {},\n", j.preserve_timestamps));
        out.push_str(&format!("    \"schedule\": \"{}\",\n", escape_json(&j.schedule)));
        out.push_str(&format!("    \"allow_sync_delete\": {}\n", j.allow_sync_delete));
        if i + 1 < jobs.len() {
            out.push_str("  },\n");
        } else {
            out.push_str("  }\n");
        }
    }
    out.push_str("]\n");
    out
}

/// Simple hand-written tolerant parser for jobs JSON array.
pub fn parse_jobs(text: &str) -> Vec<JobDefinition> {
    let mut jobs = Vec::new();
    // Hand-edited files (Notepad, some editors/tools) may start with a UTF-8 BOM; without this the
    // `starts_with('[')` check failed and every job looked missing ("job not found", F3 t22).
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return jobs;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    // Quote-aware object splitter so paths containing '}' (e.g. Volume GUIDs) never corrupt JSON parsing.
    let mut blocks: Vec<&str> = Vec::new();
    let mut in_str = false;
    let mut esc = false;
    let mut depth = 0usize;
    let mut obj_start = None;
    for (idx, ch) in inner.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => {
                if depth == 0 {
                    obj_start = Some(idx);
                }
                depth += 1;
            }
            '}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(s) = obj_start.take() {
                            blocks.push(&inner[s..=idx]);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for block in blocks {
        let content = &block[1..block.len() - 1];
        let mut job = JobDefinition::default();

        for line in content.lines() {
            let line = line.trim().trim_end_matches(',');
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().trim_matches('"');
                let raw_val = v.trim();
                let str_val = if raw_val.starts_with('"') && raw_val.ends_with('"') && raw_val.len() >= 2 {
                    unescape_json_string(&raw_val[1..raw_val.len() - 1])
                } else {
                    raw_val.to_string()
                };

                match key {
                    "name" => job.name = str_val,
                    "source" => job.source = str_val,
                    "destination" => job.destination = str_val,
                    "mode" => job.mode = str_val,
                    "include_filter" => job.include_filter = str_val,
                    "exclude_filter" => job.exclude_filter = str_val,
                    "verify" => job.verify = str_val == "true",
                    "preserve_acl" => job.preserve_acl = str_val == "true",
                    "preserve_timestamps" => job.preserve_timestamps = str_val != "false",
                    "schedule" => job.schedule = str_val,
                    "allow_sync_delete" => job.allow_sync_delete = str_val == "true",
                    _ => {}
                }
            }
        }

        if !job.name.is_empty() {
            jobs.push(job);
        }
    }
    jobs
}

/// Loads all jobs from disk.
pub fn load_jobs() -> Vec<JobDefinition> {
    let path = jobs_file_path();
    if let Ok(content) = fs::read_to_string(&path) {
        parse_jobs(&content)
    } else {
        Vec::new()
    }
}

/// Saves jobs to disk.
pub fn save_jobs(jobs: &[JobDefinition]) -> Result<(), String> {
    let path = jobs_file_path();
    let content = serialize_jobs(jobs);
    fs::write(&path, content).map_err(|e| format!("Failed to write {}: {}", path.display(), e))
}

/// Prefix the app uses for the Windows Task Scheduler entries it owns.
pub const SCHEDULED_TASK_PREFIX: &str = "SuperCopy_";

/// Default daily start time used when a job has none.
pub const DEFAULT_SCHEDULE_TIME: &str = "02:00";

/// Windows Task Scheduler task name for `job_name`.
///
/// Only characters that are legal in a task name (and unambiguous to quote) are kept; everything
/// else (spaces, slashes, colons, quotes) becomes `_`. The result is stable, so registering,
/// listing and deleting agree on the name.
pub fn scheduled_task_name(job_name: &str) -> String {
    let mut sanitized = String::with_capacity(job_name.len());
    for ch in job_name.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    let mut sanitized = sanitized.trim_matches('_').to_owned();
    if sanitized.len() > 100 {
        sanitized.truncate(100);
    }
    if sanitized.is_empty() {
        // Names made only of characters a task name cannot take (e.g. all-CJK job names) still need
        // a stable, distinct task name.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in job_name.trim().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        return format!("{SCHEDULED_TASK_PREFIX}Job_{hash:08x}");
    }
    format!("{SCHEDULED_TASK_PREFIX}{sanitized}")
}

/// Rejects a job name that cannot be placed inside the quoted `/TR` string.
pub fn validate_job_name(job_name: &str) -> Result<(), String> {
    let trimmed = job_name.trim();
    if trimmed.is_empty() {
        return Err("The job name is empty.".to_owned());
    }
    if trimmed.len() > 200 {
        return Err("The job name is longer than 200 characters.".to_owned());
    }
    if trimmed.ends_with('\\') {
        return Err("The job name cannot end with a backslash.".to_owned());
    }
    if trimmed.contains('"') || trimmed.contains('\r') || trimmed.contains('\n') || trimmed.contains('\0') {
        return Err(
            "The job name must not contain quotes or line breaks (it is embedded in the scheduled-task command)."
                .to_owned(),
        );
    }
    Ok(())
}

/// Normalizes a `HH:MM` start time; an empty value means [`DEFAULT_SCHEDULE_TIME`].
///
/// Port of the old inline `02:00` default, now with validation so a bad value cannot reach
/// `schtasks` (which would fail with a cryptic error at the scheduled moment).
pub fn normalize_start_time(start_time: &str) -> Result<String, String> {
    let trimmed = start_time.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_SCHEDULE_TIME.to_owned());
    }
    let (hours, minutes) = trimmed
        .split_once(':')
        .ok_or_else(|| format!("'{trimmed}' is not a HH:MM time."))?;
    if hours.is_empty() || minutes.is_empty() || hours.len() > 2 || minutes.len() != 2 {
        return Err(format!("'{trimmed}' is not a HH:MM time."));
    }
    if !hours.chars().all(|c| c.is_ascii_digit()) || !minutes.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("'{trimmed}' is not a HH:MM time."));
    }
    let hours: u32 = hours.parse().map_err(|_| format!("'{trimmed}' is not a HH:MM time."))?;
    let minutes: u32 = minutes.parse().map_err(|_| format!("'{trimmed}' is not a HH:MM time."))?;
    if hours > 23 || minutes > 59 {
        return Err(format!("'{trimmed}' is not a valid time of day."));
    }
    Ok(format!("{hours:02}:{minutes:02}"))
}

/// The `/TR` value that runs one named job: `"<exe>" /job="<name>"`.
pub fn build_task_run_value(executable_path: &str, job_name: &str) -> Result<String, String> {
    let executable = executable_path.trim();
    if executable.is_empty() {
        return Err("Cannot schedule a task without the SuperCopy executable path.".to_owned());
    }
    if executable.contains('"') || executable.contains('\r') || executable.contains('\n') {
        return Err("The executable path contains characters that cannot be quoted.".to_owned());
    }
    validate_job_name(job_name)?;
    // schtasks stores /TR as one command line, so the executable and the argument are quoted here;
    // `Command::args` adds the outer quoting when it builds the process command line.
    Ok(format!(
        "\"{}\" /job=\"{}\"",
        executable,
        job_name.trim()
    ))
}

/// Quote-safe `schtasks /Create` argument vector for a daily job.
///
/// `["/Create", "/TN", task, "/TR", "\"<exe>\" /job=\"<name>\"", "/SC", "DAILY", "/ST", HH:MM, "/F"]`
pub fn build_create_task_args(
    executable_path: &str,
    job_name: &str,
    start_time: &str,
) -> Result<Vec<String>, String> {
    let run_value = build_task_run_value(executable_path, job_name)?;
    let time = normalize_start_time(start_time)?;
    let task_name = scheduled_task_name(job_name);
    Ok(vec![
        "/Create".to_owned(),
        "/TN".to_owned(),
        task_name,
        "/TR".to_owned(),
        run_value,
        "/SC".to_owned(),
        "DAILY".to_owned(),
        "/ST".to_owned(),
        time,
        "/F".to_owned(),
    ])
}

/// `schtasks /Delete /TN <task> /F` argument vector.
pub fn build_delete_task_args(job_name: &str) -> Result<Vec<String>, String> {
    if job_name.trim().is_empty() {
        return Err("The job name is empty.".to_owned());
    }
    Ok(vec![
        "/Delete".to_owned(),
        "/TN".to_owned(),
        scheduled_task_name(job_name),
        "/F".to_owned(),
    ])
}

/// `schtasks /Query /FO CSV /NH` argument vector (all tasks; the parser keeps only SuperCopy's).
pub fn build_query_tasks_args() -> Vec<String> {
    vec![
        "/Query".to_owned(),
        "/FO".to_owned(),
        "CSV".to_owned(),
        "/NH".to_owned(),
    ]
}

/// Parses `schtasks /Query /FO CSV /NH` output and returns the SuperCopy task names, sorted.
///
/// Only the first CSV field (the quoted task name) is needed; `""` inside a quoted field is an
/// escaped quote. Lines starting with `INFO:` or non-matching tasks are ignored.
pub fn parse_task_list_csv(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("INFO:") {
            continue;
        }
        let Some(field) = parse_first_csv_field(line) else {
            continue;
        };
        let name = field.trim();
        if name.starts_with(SCHEDULED_TASK_PREFIX) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names.dedup();
    names
}

fn parse_first_csv_field(line: &str) -> Option<String> {
    let mut chars = line.chars();
    let first = chars.next()?;
    if first != '"' {
        // Unquoted first field: read to the first comma.
        return Some(line.split(',').next().unwrap_or("").to_owned());
    }
    let mut out = String::new();
    let mut chars = chars.peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            if chars.peek() == Some(&'"') {
                chars.next();
                out.push('"');
                continue;
            }
            return Some(out);
        }
        out.push(ch);
    }
    None
}

/// Converts a validated `HH:MM` daily start time into an ISO-8601 COM StartBoundary string
/// anchored to today's UTC/local date so Task Scheduler never triggers unintended historical catch-up runs.
pub fn start_boundary_iso8601(start_time: &str) -> Result<String, String> {
    let normalized = normalize_start_time(start_time)?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    Ok(format!("{y:04}-{m:02}-{d:02}T{normalized}:00"))
}

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, i32> {
        use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { uninit: false })
        } else {
            Err(hr.0)
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

fn connect_task_service() -> Result<(ComGuard, windows::Win32::System::TaskScheduler::ITaskService), String> {
    use windows::core::VARIANT;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};

    let guard = ComGuard::init().map_err(|code| format!("COM initialization failed (0x{:08X})", code as u32))?;
    let service: ITaskService = unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| map_com_error(e.code().0, "ITaskService"))?;
    let empty = VARIANT::default();
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }
        .map_err(|e| map_com_error(e.code().0, "ITaskService::Connect"))?;
    Ok((guard, service))
}

fn map_com_error(code: i32, context: &str) -> String {
    match classify_hresult(code) {
        SchedulerErrorKind::AccessDenied => {
            crate::ui::i18n::t("job.sched.access_denied").to_owned()
        }
        SchedulerErrorKind::NotFound => {
            crate::ui::i18n::t("job.sched.empty").to_owned()
        }
        SchedulerErrorKind::Other => format!("{context} failed (0x{:08X})", code as u32),
    }
}

fn collect_tasks_in_folder(
    folder: &windows::Win32::System::TaskScheduler::ITaskFolder,
    out: &mut Vec<String>,
) -> Result<(), windows::core::Error> {
    use windows::core::VARIANT;
    use windows::Win32::System::TaskScheduler::TASK_ENUM_HIDDEN;

    let collection = unsafe { folder.GetTasks(TASK_ENUM_HIDDEN.0) }?;
    let count = unsafe { collection.Count() }?;
    for index in 1..=count {
        let key = VARIANT::from(index);
        if let Ok(task) = unsafe { collection.get_Item(&key) } {
            if let Ok(name) = unsafe { task.Name() } {
                let name_str = name.to_string();
                if name_str.starts_with(SCHEDULED_TASK_PREFIX) {
                    out.push(name_str);
                }
            }
        }
    }
    Ok(())
}

/// Lists the SuperCopy tasks currently registered in Windows Task Scheduler via COM API 2.0.
///
/// Queries `\SuperCopyPro` (and legacy root `\` tasks); treats missing folders or empty task
/// collections as `Ok(vec![])` instead of failing.
pub fn list_registered_tasks() -> Result<Vec<String>, String> {
    use windows::core::BSTR;

    let (_guard, service) = connect_task_service()?;
    let mut names = Vec::new();

    for folder_path in [TASK_SCHEDULER_FOLDER, "\\"] {
        let bstr = BSTR::from(folder_path);
        match unsafe { service.GetFolder(&bstr) } {
            Ok(folder) => {
                if let Err(err) = collect_tasks_in_folder(&folder, &mut names) {
                    match classify_hresult(err.code().0) {
                        SchedulerErrorKind::NotFound => {}
                        _ => return Err(map_com_error(err.code().0, "ITaskFolder::GetTasks")),
                    }
                }
            }
            Err(err) => match classify_hresult(err.code().0) {
                SchedulerErrorKind::NotFound => {}
                SchedulerErrorKind::AccessDenied => {
                    return Err(crate::ui::i18n::t("job.sched.access_denied").to_owned());
                }
                SchedulerErrorKind::Other => {
                    return Err(map_com_error(err.code().0, "ITaskService::GetFolder"));
                }
            },
        }
    }

    names.sort();
    names.dedup();
    Ok(names)
}

/// Registers a daily scheduled task in Windows Task Scheduler 2.0 under `\SuperCopyPro`.
pub fn register_task_scheduler(job: &JobDefinition, start_time: &str) -> Result<String, String> {
    use windows::core::{BSTR, Interface, VARIANT};
    use windows::Win32::Foundation::VARIANT_TRUE;
    use windows::Win32::System::TaskScheduler::{
        IDailyTrigger, IExecAction, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
        TASK_LOGON_INTERACTIVE_TOKEN, TASK_TRIGGER_DAILY,
    };

    let exe = std::env::current_exe().map_err(|e| format!("Cannot get exe path: {}", e))?;
    let exe_str = exe.to_string_lossy().into_owned();
    let _ = build_task_run_value(&exe_str, &job.name)?;
    let time = normalize_start_time(start_time)?;
    let boundary = start_boundary_iso8601(&time)?;
    let task_name = scheduled_task_name(&job.name);
    let args_str = format!("/job=\"{}\"", job.name.trim());

    let (_guard, service) = connect_task_service()?;
    let folder = match unsafe { service.GetFolder(&BSTR::from(TASK_SCHEDULER_FOLDER)) } {
        Ok(folder) => folder,
        Err(err) if classify_hresult(err.code().0) == SchedulerErrorKind::NotFound => {
            let root = unsafe { service.GetFolder(&BSTR::from("\\")) }
                .map_err(|e| map_com_error(e.code().0, "GetFolder(\\)"))?;
            unsafe { root.CreateFolder(&BSTR::from("SuperCopyPro"), &VARIANT::default()) }
                .map_err(|e| map_com_error(e.code().0, "CreateFolder(SuperCopyPro)"))?
        }
        Err(err) => return Err(map_com_error(err.code().0, "GetFolder(\\SuperCopyPro)")),
    };

    let definition = unsafe { service.NewTask(0) }
        .map_err(|e| map_com_error(e.code().0, "NewTask"))?;
    if let Ok(reg_info) = unsafe { definition.RegistrationInfo() } {
        let _ = unsafe { reg_info.SetAuthor(&BSTR::from("SuperCopy Pro")) };
        let _ = unsafe { reg_info.SetDescription(&BSTR::from(format!("SuperCopy Pro job: {}", job.name.trim()))) };
    }
    if let Ok(settings) = unsafe { definition.Settings() } {
        let _ = unsafe { settings.SetStartWhenAvailable(VARIANT_TRUE) };
        let _ = unsafe { settings.SetEnabled(VARIANT_TRUE) };
    }

    let triggers = unsafe { definition.Triggers() }
        .map_err(|e| map_com_error(e.code().0, "Triggers"))?;
    let trigger_base = unsafe { triggers.Create(TASK_TRIGGER_DAILY) }
        .map_err(|e| map_com_error(e.code().0, "Triggers::Create"))?;
    let daily: IDailyTrigger = trigger_base
        .cast()
        .map_err(|e| map_com_error(e.code().0, "IDailyTrigger"))?;
    unsafe { daily.SetDaysInterval(1) }
        .map_err(|e| map_com_error(e.code().0, "SetDaysInterval"))?;
    unsafe { daily.SetStartBoundary(&BSTR::from(&boundary)) }
        .map_err(|e| map_com_error(e.code().0, "SetStartBoundary"))?;

    let actions = unsafe { definition.Actions() }
        .map_err(|e| map_com_error(e.code().0, "Actions"))?;
    let action_base = unsafe { actions.Create(TASK_ACTION_EXEC) }
        .map_err(|e| map_com_error(e.code().0, "Actions::Create"))?;
    let exec: IExecAction = action_base
        .cast()
        .map_err(|e| map_com_error(e.code().0, "IExecAction"))?;
    unsafe { exec.SetPath(&BSTR::from(&exe_str)) }
        .map_err(|e| map_com_error(e.code().0, "SetPath"))?;
    unsafe { exec.SetArguments(&BSTR::from(&args_str)) }
        .map_err(|e| map_com_error(e.code().0, "SetArguments"))?;

    let empty = VARIANT::default();
    unsafe {
        folder.RegisterTaskDefinition(
            &BSTR::from(&task_name),
            &definition,
            TASK_CREATE_OR_UPDATE.0,
            &empty,
            &empty,
            TASK_LOGON_INTERACTIVE_TOKEN,
            &empty,
        )
    }
    .map_err(|e| map_com_error(e.code().0, "RegisterTaskDefinition"))?;

    Ok(format!(
        "Task '{}' registered for daily execution at {}.",
        task_name, time
    ))
}

/// Deletes a scheduled task from Windows Task Scheduler (`\SuperCopyPro` and legacy `\`).
pub fn delete_task_scheduler(job_name: &str) -> Result<(), String> {
    use windows::core::BSTR;

    if job_name.trim().is_empty() {
        return Err("The job name is empty.".to_owned());
    }
    let task_name = scheduled_task_name(job_name);
    let (_guard, service) = connect_task_service()?;

    for folder_path in [TASK_SCHEDULER_FOLDER, "\\"] {
        match unsafe { service.GetFolder(&BSTR::from(folder_path)) } {
            Ok(folder) => match unsafe { folder.DeleteTask(&BSTR::from(&task_name), 0) } {
                Ok(()) => {}
                Err(err) if classify_hresult(err.code().0) == SchedulerErrorKind::NotFound => {}
                Err(err) => return Err(map_com_error(err.code().0, "DeleteTask")),
            },
            Err(err) if classify_hresult(err.code().0) == SchedulerErrorKind::NotFound => {}
            Err(err) => return Err(map_com_error(err.code().0, "GetFolder")),
        }
    }
    Ok(())
}

/// Directory holding the per-job unattended-run logs.
///
/// `%APPDATA%\SuperCopy\job-logs`; `SUPERCOPY_JOB_LOG_DIR` overrides it (tests use that so they
/// never write into the real user profile).
pub fn job_log_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SUPERCOPY_JOB_LOG_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    jobs_dir().join("job-logs")
}

/// Log file for `job_name` (`<job-log-dir>/<sanitized name>.log`).
pub fn job_log_path(job_name: &str) -> PathBuf {
    let safe: String = job_name
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let base = if safe.is_empty() { "job" } else { safe.as_str() };
    job_log_dir().join(format!("{base}.log"))
}

/// Appends one timestamped line to the job's unattended-run log (created on demand).
pub fn append_job_log(job_name: &str, message: &str) -> Result<(), String> {
    let path = job_log_path(job_name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
    }
    let line = format!("[{}] {}\n", log_timestamp(), message);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("Failed to open {}: {}", path.display(), e))?;
    use std::io::Write;
    file.write_all(line.as_bytes())
        .map_err(|e| format!("Failed to write {}: {}", path.display(), e))
}

/// UTC `YYYY-MM-DD HH:MM:SS` timestamp for job-log lines (no chrono dependency).
fn log_timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (year, month, day) = crate::platform::activation::unix_to_ymd(now);
    let seconds_of_day = now.rem_euclid(86_400);
    let hours = seconds_of_day / 3_600;
    let minutes = (seconds_of_day % 3_600) / 60;
    let seconds = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02} {hours:02}:{minutes:02}:{seconds:02}Z")
}

#[cfg(test)]
mod tests {
    use super::{parse_jobs, serialize_jobs, JobDefinition};

    fn one_job() -> JobDefinition {
        JobDefinition {
            name: "BomJob".to_owned(),
            source: "C:\\source".to_owned(),
            destination: "C:\\destination".to_owned(),
            mode: "Copy (Overwrite)".to_owned(),
            ..JobDefinition::default()
        }
    }

    #[test]
    fn parse_jobs_ignores_a_utf8_bom() {
        // Notepad-style files start with EF BB BF; the BOM must not hide every job (t22 F3).
        let bom_file = format!("\u{feff}{}", serialize_jobs(&[one_job()]));
        let jobs = parse_jobs(&bom_file);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].name, "BomJob");
        assert_eq!(jobs[0].source, "C:\\source");
        assert_eq!(jobs[0].destination, "C:\\destination");

        // The BOM-free form keeps working, and a BOM-only/malformed file still parses to no jobs.
        assert_eq!(parse_jobs(&serialize_jobs(&[one_job()])).len(), 1);
        assert!(parse_jobs("\u{feff}").is_empty());
        assert!(parse_jobs("not json").is_empty());
    }

    #[test]
    fn allow_sync_delete_round_trips_and_defaults_false_for_legacy_json() {
        let mut allowed = one_job();
        allowed.name = "SyncAllowed".to_owned();
        allowed.allow_sync_delete = true;
        let mut denied = one_job();
        denied.name = "SyncSafe".to_owned();
        denied.allow_sync_delete = false;

        let parsed = parse_jobs(&serialize_jobs(&[allowed, denied]));
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].allow_sync_delete);
        assert!(!parsed[1].allow_sync_delete);

        // Legacy JSON missing the `allowSyncDelete` key must safely default to false.
        let legacy = r#"[{"name":"LegacySync","source":"C:\\a","destination":"D:\\b","mode":"Sync (Size/Date)","includeFilter":"","excludeFilter":"","verify":false,"preserveAcl":false,"preserveTimestamps":true,"schedule":"02:00"}]"#;
        let legacy_jobs = parse_jobs(legacy);
        assert_eq!(legacy_jobs.len(), 1);
        assert!(!legacy_jobs[0].allow_sync_delete);
    }

    #[test]
    fn scheduler_hresult_and_boundary_helpers_work() {
        use super::{classify_hresult, decode_oem_or_utf8, start_boundary_iso8601, SchedulerErrorKind};
        assert_eq!(classify_hresult(0x8007_0002u32 as i32), SchedulerErrorKind::NotFound);
        assert_eq!(classify_hresult(0x8007_0003u32 as i32), SchedulerErrorKind::NotFound);
        assert_eq!(classify_hresult(0x8007_0005u32 as i32), SchedulerErrorKind::AccessDenied);
        assert_eq!(classify_hresult(0x8000_4005u32 as i32), SchedulerErrorKind::Other);

        let boundary = start_boundary_iso8601("2:05").unwrap();
        assert!(boundary.ends_with("T02:05:00"), "unexpected boundary: {boundary}");
        assert_eq!(boundary.len(), 19, "expected YYYY-MM-DDTHH:MM:SS: {boundary}");
        assert!(boundary[..4].parse::<u32>().unwrap_or(0) >= 2026);
        assert_eq!(decode_oem_or_utf8("尚未建立系統排程".as_bytes()), "尚未建立系統排程");
        assert_eq!(decode_oem_or_utf8(b""), "");
    }
}
