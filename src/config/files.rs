//! Private state files: bounded reads, and records that are published once and never rewritten.

#[cfg(any(not(target_os = "linux"), test))]
use crate::js::date;
use crate::retrieval::errors::{ErrorCode, Result};
use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Mutex;
#[cfg(not(target_os = "linux"))]
use std::time::Duration;

/// Larger than any record Dispatch writes; see the schemas for the field limits.
pub const RECORD_BYTE_LIMIT: usize = 256 * 1024;

pub fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("system random source");
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Never follows a symlink, and never blocks on a FIFO.
pub fn open_regular(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
}

#[derive(Debug)]
pub struct StateFile {
    pub text: String,
    pub modified_ms: i64,
}

/// Reads a private state file as UTF-8, or `None` if it does not exist. Refuses symlinks,
/// special files, and anything over the limit.
pub fn read_bounded(path: &Path, max_bytes: usize) -> Result<Option<StateFile>> {
    let invalid = |_| ErrorCode::InvalidConfig;
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ErrorCode::InvalidConfig),
    };
    let stat = file.metadata().map_err(invalid)?;
    if !stat.is_file() || stat.len() > max_bytes as u64 {
        return Err(ErrorCode::InvalidConfig);
    }
    // Limit actual bytes too: the file may grow after stat in an external writer.
    let mut bytes = Vec::with_capacity(stat.len() as usize + 1);
    file.take(stat.len() + 1).read_to_end(&mut bytes).map_err(invalid)?;
    if bytes.len() as u64 > stat.len() {
        return Err(ErrorCode::InvalidConfig);
    }
    let mut text = String::from_utf8(bytes).map_err(|_| ErrorCode::InvalidConfig)?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok(Some(StateFile { text, modified_ms: stat.mtime() * 1000 + stat.mtime_nsec() / 1_000_000 }))
}

pub fn create_private_dir(path: &Path, recursive: bool) -> std::io::Result<()> {
    DirBuilder::new().mode(0o700).recursive(recursive).create(path)
}
pub fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}
pub fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

static ACTIVE: Mutex<Option<HashSet<String>>> = Mutex::new(None);
fn with_active<T>(change: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    let mut active = ACTIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    change(active.get_or_insert_with(HashSet::new))
}

/// Marks a request as running in this process until dropped.
pub struct Owner {
    pub id: String,
}
impl Owner {
    pub fn begin() -> Self {
        let id = format!("{}.{}", std::process::id(), random_uuid());
        with_active(|active| active.insert(id.clone()));
        Self { id }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        with_active(|active| active.remove(&self.id));
    }
}

/// Start time of another process, or `None` when the system does not say.
/// Read from /proc because container images often have no `ps`, or one without start times.
#[cfg(target_os = "linux")]
async fn process_start(pid: i32) -> Option<i64> {
    let ticks = parse_start_ticks(&fs::read(format!("/proc/{pid}/stat")).ok()?)?;
    let system = fs::read_to_string("/proc/stat").ok()?;
    let boot: i64 = system.lines().find_map(|line| line.strip_prefix("btime "))?.trim().parse().ok()?;
    // SAFETY: sysconf only reads a system constant.
    let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as i64;
    (per_second > 0).then(|| boot * 1000 + ticks * 1000 / per_second)
}
/// The 22nd field of /proc/<pid>/stat. The second is the program name, which may contain spaces and parentheses,
/// and invalid UTF-8 where the kernel cut a long name inside a character.
#[cfg(any(target_os = "linux", test))]
fn parse_start_ticks(stat: &[u8]) -> Option<i64> {
    String::from_utf8_lossy(stat).rsplit_once(')')?.1.split_ascii_whitespace().nth(19)?.parse().ok()
}

/// Start time of another process, or `None` when the system does not say.
#[cfg(not(target_os = "linux"))]
async fn process_start(pid: i32) -> Option<i64> {
    let mut command = tokio::process::Command::new("/bin/ps");
    command.args(["-o", "lstart=", "-p", &pid.to_string()]).env_clear().env("LC_ALL", "C").env("TZ", "UTC");
    command.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(2), command.output()).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    parse_start(std::str::from_utf8(&output.stdout).ok()?)
}

/// `Mon Dec 21 22:52:01 2026`, in UTC.
#[cfg(any(not(target_os = "linux"), test))]
fn parse_start(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<_> = text.split_whitespace().collect();
    let [_, month, day, time, year] = parts[..] else { return None };
    let month = MONTHS.iter().position(|name| *name == month)? as i64 + 1;
    let clock: Vec<i64> = time.split(':').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    let [hour, minute, second] = clock[..] else { return None };
    Some(date::from_parts(year.parse().ok()?, month, day.parse().ok()?, hour, minute, second, 0))
}

/// Whether the process that wrote a claim can still finish it. IDs are reused, so a process
/// that started after the claim is a different one. A wrong "no" is safe: the request resolves
/// to unknown and is never submitted again.
pub async fn is_active(id: &str, claimed_ms: i64) -> Result<bool> {
    let pid: u64 = id.split('.').next().and_then(|pid| pid.parse().ok()).ok_or(ErrorCode::InvalidConfig)?;
    if pid < 1 {
        return Err(ErrorCode::InvalidConfig);
    }
    if pid == u64::from(std::process::id()) {
        return Ok(with_active(|active| active.contains(id)));
    }
    let Ok(pid) = i32::try_from(pid) else { return Ok(false) };
    // Signal 0 only checks for existence.
    let foreign = unsafe { libc::kill(pid, 0) } != 0;
    if foreign && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return Ok(false);
    }
    // Refused otherwise: the ID now belongs to another user, so it is ours only if it predates the claim.
    // Start times are only good to a second, and the system can shift them slightly when deriving boot time.
    Ok(match process_start(pid).await {
        None => !foreign,
        Some(started) => started <= claimed_ms + 2000,
    })
}

/// Writes a record that did not exist. Returns false, changing nothing, if it did.
pub fn publish_record(path: &Path, contents: &str) -> Result<bool> {
    let (Some(dir), Some(root)) = (path.parent(), path.parent().and_then(Path::parent)) else {
        return Err(ErrorCode::InvalidConfig);
    };
    let publish = || -> std::io::Result<Option<bool>> {
        create_private_dir(dir, true)?;
        if !fs::symlink_metadata(dir)?.is_dir() {
            return Ok(None);
        }
        sync_dir(root)?;
        let temporary = dir.join(format!("{}.tmp", random_uuid()));
        let written = write_private_file(&temporary, contents.as_bytes());
        let linked = written.and_then(|()| match fs::hard_link(&temporary, path) {
            Ok(()) => sync_dir(dir).map(|()| true),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        });
        let removed = fs::remove_file(&temporary);
        let linked = linked?;
        removed?;
        Ok(Some(linked))
    };
    match publish() {
        Ok(Some(created)) => Ok(created),
        Ok(None) => Err(ErrorCode::InvalidConfig),
        Err(_) => Err(ErrorCode::InternalError),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_process_start_times() {
        let at = parse_start("Mon Dec 21 22:52:01 2026    \n").unwrap();
        assert_eq!(date::to_iso(at), "2026-12-21T22:52:01.000Z");
        assert_eq!(parse_start(""), None);
    }
    #[test]
    fn parses_start_ticks_after_any_program_name() {
        for name in [&b"a) b (c"[..], b"fourteen bytes\xc3"] {
            let fields = b") S 1 71 71 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 200";
            assert_eq!(parse_start_ticks(&[b"71 (", name, fields].concat()), Some(98765));
        }
        assert_eq!(parse_start_ticks(b"71 (a) S 1"), None);
    }
}
