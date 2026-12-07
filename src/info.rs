//! What the operating system knows about a file, beyond its bytes.
//!
//! A [`FileInfo`] carries a file's size, its created / modified / accessed
//! times, and the application the OS would open it with. Views that want to
//! show it — the hex view, as a header over the dump — receive it through
//! [`FormatView::file_header`](crate::FormatView::file_header).
//!
//! The default application is looked up from the platform's own registry:
//! Launch Services on macOS, `xdg-mime` and the `.desktop` entries on other
//! Unix systems. Elsewhere it is unknown. The lookup is lazy — it runs the
//! first time [`FileInfo::opener`] is called, so a view that never shows it
//! costs nothing.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// A file's size, timestamps, and default application.
#[derive(Debug, Clone)]
pub struct FileInfo {
    path: PathBuf,
    size: u64,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    accessed: Option<SystemTime>,
    opener: OnceLock<Option<String>>,
}

impl FileInfo {
    /// Info for a file of `size` bytes at `path`, with no timestamps.
    ///
    /// Use this for content that does not live on disk as-is (an archive
    /// entry, a download); fill in what is known with the `with_*` methods.
    /// The default application is still looked up from `path` on demand
    /// unless [`with_opener`](Self::with_opener) sets it.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, size: u64) -> Self {
        Self {
            path: path.into(),
            size,
            created: None,
            modified: None,
            accessed: None,
            opener: OnceLock::new(),
        }
    }

    /// Read the metadata of the file at `path`.
    ///
    /// Timestamps the platform or file system does not record are left
    /// unset. Symlinks are followed.
    ///
    /// # Errors
    ///
    /// Whatever [`std::fs::metadata`] returns — the file is missing or
    /// unreadable.
    pub fn from_path(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        let mut info = Self::new(path, meta.len());
        info.created = meta.created().ok();
        info.modified = meta.modified().ok();
        info.accessed = meta.accessed().ok();
        Ok(info)
    }

    /// Set the creation time.
    #[must_use]
    pub fn with_created(mut self, time: SystemTime) -> Self {
        self.created = Some(time);
        self
    }

    /// Set the last-modified time.
    #[must_use]
    pub fn with_modified(mut self, time: SystemTime) -> Self {
        self.modified = Some(time);
        self
    }

    /// Set the last-accessed time.
    #[must_use]
    pub fn with_accessed(mut self, time: SystemTime) -> Self {
        self.accessed = Some(time);
        self
    }

    /// Set the default application, skipping the OS lookup. `None` records
    /// that there is none.
    #[must_use]
    pub fn with_opener(self, opener: Option<impl Into<String>>) -> Self {
        let lock = OnceLock::new();
        let _ = lock.set(opener.map(Into::into));
        Self {
            opener: lock,
            ..self
        }
    }

    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// When the file was created, if recorded.
    #[must_use]
    pub fn created(&self) -> Option<SystemTime> {
        self.created
    }

    /// When the file was last modified, if recorded.
    #[must_use]
    pub fn modified(&self) -> Option<SystemTime> {
        self.modified
    }

    /// When the file was last accessed, if recorded.
    #[must_use]
    pub fn accessed(&self) -> Option<SystemTime> {
        self.accessed
    }

    /// Name of the application the OS opens this file with, e.g.
    /// `"Preview"`, or `None` if there is none or it cannot be told.
    ///
    /// Looked up on the first call and remembered.
    #[must_use]
    pub fn opener(&self) -> Option<&str> {
        self.opener
            .get_or_init(|| default_app(&self.path))
            .as_deref()
    }
}

/// `bytes` as a human-readable size: `"512 bytes"`, or a binary-prefixed
/// figure with the exact count, `"1.2 MiB (1,234,567 bytes)"`.
#[must_use]
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes == 1 {
        return "1 byte".to_owned();
    }
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    // Integer steps keep the unit exact; only the one shown decimal is
    // approximate.
    let mut unit = 0;
    let mut whole = bytes;
    while whole >= 1024 * 1024 && unit + 1 < UNITS.len() {
        whole /= 1024;
        unit += 1;
    }
    let tenths = (whole * 10 + 512) / 1024;
    format!(
        "{}.{} {} ({} bytes)",
        tenths / 10,
        tenths % 10,
        UNITS[unit],
        group_thousands(bytes)
    )
}

/// `n` with `,` between groups of three digits.
fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `time` as `"YYYY-MM-DD HH:MM:SS ZONE"` in the local time zone, or in UTC
/// where the local zone cannot be read.
#[must_use]
pub fn format_time(time: SystemTime) -> String {
    let secs = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_secs()).map_or(i64::MIN, |s| -s),
    };
    local_time(secs).unwrap_or_else(|| {
        let (date, time) = utc_parts(secs);
        format!("{date} {time} UTC")
    })
}

/// `secs` since the epoch as UTC `("YYYY-MM-DD", "HH:MM:SS")`.
fn utc_parts(secs: i64) -> (String, String) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60),
    )
}

/// Proleptic Gregorian `(year, month, day)` for `days` since 1970-01-01.
/// Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// `secs` since the epoch formatted in the local time zone, via the C
/// library's `localtime_r`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn local_time(secs: i64) -> Option<String> {
    let t = libc::time_t::try_from(secs).ok()?;
    // SAFETY: `tm` is plain old data, so all-zero is a valid value, and
    // `localtime_r` only writes through the pointers it is given, both of
    // which point at live locals.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&raw const t, &raw mut tm) }.is_null() {
        return None;
    }
    let zone = if tm.tm_zone.is_null() {
        String::new()
    } else {
        // SAFETY: a non-null `tm_zone` points at a NUL-terminated string the
        // C library keeps alive for the life of the process.
        let zone = unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) };
        format!(" {}", zone.to_string_lossy())
    };
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}{zone}",
        i64::from(tm.tm_year) + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn local_time(_secs: i64) -> Option<String> {
    None
}

/// The application the OS opens `path` with.
#[cfg(target_os = "macos")]
fn default_app(path: &Path) -> Option<String> {
    let path = std::fs::canonicalize(path).ok()?;
    let app = macos::default_app_path(&path)?;
    Some(app.file_stem()?.to_string_lossy().into_owned())
}

/// The application the OS opens `path` with.
#[cfg(all(unix, not(target_os = "macos")))]
fn default_app(path: &Path) -> Option<String> {
    xdg::default_app(path)
}

/// The application the OS opens `path` with.
#[cfg(not(unix))]
fn default_app(_path: &Path) -> Option<String> {
    None
}

/// Launch Services, through `CoreServices`.
#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_void, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;

    type CFTypeRef = *const c_void;
    type CFIndex = isize;
    type Boolean = u8;

    /// `kLSRolesAll`: any role — viewer, editor, shell.
    const LS_ROLES_ALL: u32 = 0xFFFF_FFFF;
    /// `PATH_MAX` on Darwin.
    const PATH_MAX: CFIndex = 1024;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: CFTypeRef,
            buffer: *const u8,
            len: CFIndex,
            is_directory: Boolean,
        ) -> CFTypeRef;
        fn CFURLGetFileSystemRepresentation(
            url: CFTypeRef,
            resolve_against_base: Boolean,
            buffer: *mut u8,
            max_len: CFIndex,
        ) -> Boolean;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSCopyDefaultApplicationURLForURL(
            url: CFTypeRef,
            roles: u32,
            error: *mut CFTypeRef,
        ) -> CFTypeRef;
    }

    /// Path of the `.app` bundle that opens the absolute `path` by default.
    pub(super) fn default_app_path(path: &Path) -> Option<PathBuf> {
        let bytes = path.as_os_str().as_bytes();
        let len = CFIndex::try_from(bytes.len()).ok()?;
        let mut buf = [0u8; 1024];
        // SAFETY: every pointer passed is either null where the API allows it
        // (default allocator, no error out-parameter) or points at a live
        // buffer whose length is passed alongside. Each `Create`/`Copy`
        // result is checked for null and released exactly once.
        let ok = unsafe {
            let url = CFURLCreateFromFileSystemRepresentation(ptr::null(), bytes.as_ptr(), len, 0);
            if url.is_null() {
                return None;
            }
            let app = LSCopyDefaultApplicationURLForURL(url, LS_ROLES_ALL, ptr::null_mut());
            CFRelease(url);
            if app.is_null() {
                return None;
            }
            let ok = CFURLGetFileSystemRepresentation(app, 1, buf.as_mut_ptr(), PATH_MAX);
            CFRelease(app);
            ok
        };
        if ok == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0)?;
        Some(PathBuf::from(OsStr::from_bytes(&buf[..end])))
    }
}

/// The freedesktop.org MIME database, through `xdg-mime`.
#[cfg(all(unix, not(target_os = "macos")))]
mod xdg {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    /// Display name of the desktop entry that opens `path` by default.
    pub(super) fn default_app(path: &Path) -> Option<String> {
        let mime = query(&["query".as_ref(), "filetype".as_ref(), path.as_os_str()])?;
        let desktop = query(&["query".as_ref(), "default".as_ref(), mime.as_ref()])?;
        Some(entry_name(&desktop).unwrap_or_else(|| {
            desktop
                .strip_suffix(".desktop")
                .unwrap_or(&desktop)
                .to_owned()
        }))
    }

    /// First line of `xdg-mime`'s output for `args`, if it succeeds.
    fn query(args: &[&std::ffi::OsStr]) -> Option<String> {
        let out = Command::new("xdg-mime")
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let line = String::from_utf8(out.stdout).ok()?;
        let line = line.lines().next()?.trim();
        (!line.is_empty()).then(|| line.to_owned())
    }

    /// The `Name=` of the desktop entry file `desktop`, searched for in the
    /// XDG data directories.
    fn entry_name(desktop: &str) -> Option<String> {
        let home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")));
        let dirs = std::env::var("XDG_DATA_DIRS")
            .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
        home.into_iter()
            .chain(dirs.split(':').map(PathBuf::from))
            .find_map(|dir| {
                let entry = std::fs::read_to_string(dir.join("applications").join(desktop)).ok()?;
                entry
                    .lines()
                    .skip_while(|l| l.trim() != "[Desktop Entry]")
                    .skip(1)
                    .take_while(|l| !l.starts_with('['))
                    .find_map(|l| l.strip_prefix("Name="))
                    .map(|n| n.trim().to_owned())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1), "1 byte");
        assert_eq!(format_size(1023), "1023 bytes");
        assert_eq!(format_size(1024), "1.0 KiB (1,024 bytes)");
        assert_eq!(format_size(1_234_567), "1.2 MiB (1,234,567 bytes)");
        assert_eq!(
            format_size(5 * 1024 * 1024 * 1024),
            "5.0 GiB (5,368,709,120 bytes)"
        );
    }

    #[test]
    fn epoch_days_map_to_calendar_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        // 2000-02-29: a leap day in a century leap year.
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(
            utc_parts(1_796_651_002),
            ("2026-12-07".to_owned(), "13:43:22".to_owned())
        );
    }

    #[test]
    fn formatted_times_start_with_a_date() {
        let s = format_time(UNIX_EPOCH + Duration::from_secs(1_796_651_002));
        assert!(s.starts_with("2026-12-0"), "{s}");
    }

    #[test]
    fn reads_metadata_from_disk() {
        let info = FileInfo::from_path(Path::new("Cargo.toml")).unwrap();
        assert_eq!(info.size(), std::fs::metadata("Cargo.toml").unwrap().len());
        assert!(info.modified().is_some());
        assert!(FileInfo::from_path(Path::new("no/such/file")).is_err());
    }

    #[test]
    fn preset_opener_skips_the_lookup() {
        let info = FileInfo::new("x.bin", 3).with_opener(Some("Hex Fiend"));
        assert_eq!(info.opener(), Some("Hex Fiend"));
        let none = FileInfo::new("x.bin", 3).with_opener(None::<String>);
        assert_eq!(none.opener(), None);
    }
}
