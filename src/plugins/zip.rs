//! A ZIP archive [`FormatView`].
//!
//! Lists the archive's **first level** — the files and directories directly
//! under its root — the way a file manager shows a folder. Nested entries are
//! not listed individually; they are folded into the directory they sit under,
//! which is shown with the number of entries it holds and their total size.
//!
//! ```text
//! 24 files in 3 directories · 1.2 MiB stored as 452.0 KiB (37%)
//!
//! src/                        14 items    812.0 KiB  2024-03-11 09:42
//! tests/                       6 items    102.0 KiB  2024-03-11 09:40
//! Cargo.toml                                  1.2 KiB  2024-03-09 18:02
//! ```
//!
//! Only the central directory is read, so listing is cheap and no entry is
//! decompressed. The view claims ZIP content through
//! [`matches_content`](FormatView::matches_content), so archives whose
//! extension says otherwise — `.jar`, `.whl`, `.docx` — list too, provided the
//! view is registered ahead of the hex view (as
//! [`ViewRegistry::with_defaults`](crate::ViewRegistry::with_defaults) does).

use std::collections::HashMap;
use std::fmt;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};

use crate::view::FormatView;

/// Renders ZIP archives as a first-level entry listing.
#[derive(Debug, Clone, Default)]
pub struct ZipView {
    theme: ZipTheme,
}

impl ZipView {
    /// A ZIP view with the default [`ZipTheme`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A ZIP view with a custom [`ZipTheme`].
    #[must_use]
    pub fn with_theme(theme: ZipTheme) -> Self {
        Self { theme }
    }

    /// The listing for `listing`, laid out for `width` columns.
    fn listing_text(&self, listing: &ZipListing, width: u16) -> Text<'static> {
        let width = width as usize;
        let mut lines = vec![
            Line::from(Span::styled(
                fit(&listing.summary(), width),
                self.theme.header,
            )),
            Line::default(),
        ];
        if listing.entries.is_empty() {
            lines.push(Line::from(Span::styled("(no entries)", self.theme.meta)));
            return Text::from(lines);
        }

        let layout = Layout::for_width(width);
        for entry in &listing.entries {
            lines.push(self.row(entry, &layout));
        }
        Text::from(lines)
    }

    /// One listing row: name, item count, size, and (when it fits) date.
    fn row(&self, entry: &ZipEntry, layout: &Layout) -> Line<'static> {
        let name_style = if entry.is_dir {
            self.theme.directory
        } else {
            self.theme.file
        };
        let count = if entry.is_dir {
            let unit = if entry.entries == 1 { "item" } else { "items" };
            format!("{} {unit}", entry.entries)
        } else if entry.encrypted {
            "encrypted".to_owned()
        } else {
            String::new()
        };

        // Narrow viewports drop columns rather than overflow; a width of `0`
        // means the column did not fit.
        let mut spans = vec![Span::styled(fit(&entry.name, layout.name), name_style)];
        if layout.count > 0 {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                pad_left(&count, layout.count),
                self.theme.meta,
            ));
        }
        if layout.size > 0 {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                pad_left(&human_size(entry.size), layout.size),
                self.theme.size,
            ));
        }
        if layout.date > 0 {
            let date = entry.modified.clone().unwrap_or_default();
            spans.push(Span::raw("  "));
            spans.push(Span::styled(fit(&date, layout.date), self.theme.meta));
        }
        Line::from(spans)
    }

    /// Banner shown when the bytes are not a readable archive.
    fn error_text(&self, err: ZipError, width: u16) -> Text<'static> {
        Text::from(Line::from(Span::styled(
            fit(&format!("Cannot list archive: {err}"), width as usize),
            self.theme.error,
        )))
    }
}

impl FormatView for ZipView {
    fn name(&self) -> &'static str {
        "Zip"
    }

    fn extensions(&self) -> &[&str] {
        &[
            "zip", "jar", "war", "ear", "apk", "whl", "ipa", "xpi", "nupkg",
        ]
    }

    fn render(&self, content: &str, width: u16) -> Text<'static> {
        self.render_bytes(content.as_bytes(), width)
    }

    fn render_bytes(&self, bytes: &[u8], width: u16) -> Text<'static> {
        match ZipListing::read(bytes) {
            Ok(listing) => self.listing_text(&listing, width),
            Err(err) => self.error_text(err, width),
        }
    }

    /// Claims content that starts with a ZIP signature and carries a readable
    /// central directory, whatever the file is named.
    fn matches_content(&self, bytes: &[u8]) -> bool {
        looks_like_zip(bytes) && ZipListing::read(bytes).is_ok()
    }
}

/// The first level of an archive, plus totals over all of its entries.
#[derive(Debug, Clone)]
pub struct ZipListing {
    /// Entries directly under the archive root, directories first, then files,
    /// each group sorted case-insensitively by name.
    pub entries: Vec<ZipEntry>,
    /// Files anywhere in the archive.
    pub files: usize,
    /// Directories anywhere in the archive.
    pub directories: usize,
    /// Total uncompressed size of every file.
    pub size: u64,
    /// Total compressed size of every file.
    pub compressed: u64,
}

impl ZipListing {
    /// Read the central directory of `bytes` and collapse it to one level.
    ///
    /// Nothing is decompressed: only entry metadata is parsed, so this is
    /// cheap even for large archives. Zip64 archives are supported, as are
    /// archives with data prepended (self-extracting stubs).
    ///
    /// # Errors
    ///
    /// Returns [`ZipError`] when `bytes` carry no end-of-central-directory
    /// record, or when the central directory it points at is unreadable.
    pub fn read(bytes: &[u8]) -> Result<Self, ZipError> {
        let raw = read_central_directory(bytes)?;
        Ok(Self::from_raw(&raw))
    }

    /// Group raw central-directory entries by their first path segment.
    fn from_raw(raw: &[RawEntry]) -> Self {
        let mut files = 0;
        let mut directories = 0;
        let mut size = 0u64;
        let mut compressed = 0u64;
        // Keyed by first path segment; the value carries the newest DOS
        // timestamp seen for that segment so directories date from their
        // freshest child.
        let mut top: HashMap<String, (u32, ZipEntry)> = HashMap::new();

        for entry in raw {
            let name = entry.name.trim_start_matches("./");
            let Some(segment) = name.split('/').next().filter(|s| !s.is_empty()) else {
                continue;
            };
            if entry.is_dir {
                directories += 1;
            } else {
                files += 1;
                size += entry.size;
                compressed += entry.compressed;
            }

            // A directory when the entry sits below this segment, or is the
            // segment's own directory entry.
            let rest = &name[segment.len()..];
            let nested = !rest.is_empty() && rest != "/";
            let is_dir = nested || entry.is_dir;
            let slot = top.entry(segment.to_owned()).or_insert_with(|| {
                (
                    0,
                    ZipEntry {
                        name: segment.to_owned(),
                        is_dir,
                        size: 0,
                        compressed: 0,
                        entries: 0,
                        encrypted: false,
                        modified: None,
                    },
                )
            });
            let (dos, top_entry) = slot;
            if is_dir && !top_entry.is_dir {
                top_entry.is_dir = true;
            }
            top_entry.size += entry.size;
            top_entry.compressed += entry.compressed;
            top_entry.encrypted |= entry.encrypted;
            // The directory's own entry is the container, not an item in it.
            if nested {
                top_entry.entries += 1;
            }
            *dos = (*dos).max(entry.dos);
        }

        let mut entries: Vec<ZipEntry> = top
            .into_values()
            .map(|(dos, mut entry)| {
                if entry.is_dir {
                    entry.name.push('/');
                }
                entry.modified = dos_datetime(dos);
                entry
            })
            .collect();
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });

        Self {
            entries,
            files,
            directories,
            size,
            compressed,
        }
    }

    /// The one-line header: counts, total size, and compression ratio.
    #[must_use]
    pub fn summary(&self) -> String {
        let ratio = (self.compressed * 100)
            .checked_div(self.size)
            .unwrap_or(100);
        format!(
            "{} file{} in {} director{} \u{b7} {} stored as {} ({ratio}%)",
            self.files,
            if self.files == 1 { "" } else { "s" },
            self.directories,
            if self.directories == 1 { "y" } else { "ies" },
            human_size(self.size),
            human_size(self.compressed),
        )
    }
}

/// One first-level entry: a file, or a directory with its contents folded in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    /// Entry name, with a trailing `/` for directories.
    pub name: String,
    /// Whether this entry is a directory.
    pub is_dir: bool,
    /// Uncompressed size — for a directory, the total over its contents.
    pub size: u64,
    /// Compressed size — for a directory, the total over its contents.
    pub compressed: u64,
    /// Entries held below a directory, at any depth. `0` for a file.
    pub entries: usize,
    /// Whether the entry (or, for a directory, anything under it) is encrypted.
    pub encrypted: bool,
    /// Last-modified stamp as `YYYY-MM-DD HH:MM`, when the archive records one.
    /// A directory takes the newest stamp of its contents.
    pub modified: Option<String>,
}

/// Why an archive could not be listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ZipError {
    /// No end-of-central-directory record: not a ZIP archive, or truncated.
    NotAnArchive,
    /// The central directory is missing, truncated, or out of bounds.
    BadCentralDirectory,
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NotAnArchive => "no end-of-central-directory record",
            Self::BadCentralDirectory => "unreadable central directory",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ZipError {}

/// Styling for the [`ZipView`]. Adjust individual fields to reskin.
#[derive(Debug, Clone)]
pub struct ZipTheme {
    /// The summary line above the listing.
    pub header: Style,
    /// Directory names.
    pub directory: Style,
    /// File names.
    pub file: Style,
    /// The size column.
    pub size: Style,
    /// Item counts, dates, and other secondary text.
    pub meta: Style,
    /// Banner shown when the archive cannot be listed.
    pub error: Style,
}

impl Default for ZipTheme {
    fn default() -> Self {
        Self {
            header: Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            directory: Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
            file: Style::new().fg(Color::Gray),
            size: Style::new().fg(Color::Cyan),
            meta: Style::new().fg(Color::DarkGray),
            error: Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        }
    }
}

/// Column widths for one viewport width.
struct Layout {
    name: usize,
    /// Item count / status column, `0` when it does not fit.
    count: usize,
    /// Size column, `0` when it does not fit.
    size: usize,
    /// Date column, `0` when it does not fit.
    date: usize,
}

impl Layout {
    const COUNT: usize = 9;
    const SIZE: usize = 9;
    const DATE: usize = 16;
    /// Narrowest name column worth keeping a further column for.
    const MIN_NAME: usize = 12;

    /// Widest layout that fits `width`, dropping columns right to left.
    fn for_width(width: usize) -> Self {
        let with_size = Self::SIZE + 2;
        let with_count = with_size + Self::COUNT + 2;
        let with_date = with_count + Self::DATE + 2;
        if width >= with_date + Self::MIN_NAME {
            Self {
                name: width - with_date,
                count: Self::COUNT,
                size: Self::SIZE,
                date: Self::DATE,
            }
        } else if width >= with_count + Self::MIN_NAME {
            Self {
                name: width - with_count,
                count: Self::COUNT,
                size: Self::SIZE,
                date: 0,
            }
        } else if width >= with_size + Self::MIN_NAME {
            Self {
                name: width - with_size,
                count: 0,
                size: Self::SIZE,
                date: 0,
            }
        } else {
            Self {
                name: width,
                count: 0,
                size: 0,
                date: 0,
            }
        }
    }
}

/// A central-directory entry, before first-level grouping.
struct RawEntry {
    name: String,
    is_dir: bool,
    size: u64,
    compressed: u64,
    encrypted: bool,
    /// Packed DOS date and time, `date << 16 | time`, so stamps compare.
    dos: u32,
}

const EOCD_SIG: u32 = 0x0605_4b50;
const EOCD64_LOCATOR_SIG: u32 = 0x0706_4b50;
const EOCD64_SIG: u32 = 0x0606_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
/// Fixed part of a central-directory file header, before the variable fields.
const CENTRAL_HEADER_LEN: usize = 46;
/// Fixed part of an end-of-central-directory record, before its comment.
const EOCD_LEN: usize = 22;
/// A 32-bit field set to this defers to the Zip64 extra field.
const ZIP64_MARKER_32: u32 = 0xffff_ffff;
const ZIP64_MARKER_16: u16 = 0xffff;

/// Whether `bytes` open with any ZIP record signature.
fn looks_like_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06")
}

fn u16le(bytes: &[u8], at: usize) -> Option<u16> {
    bytes
        .get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32le(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64le(bytes: &[u8], at: usize) -> Option<u64> {
    bytes
        .get(at..at + 8)
        .map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

/// Offset of the end-of-central-directory record, searching from the end.
///
/// The record ends the file except for its own comment, so the scan only has
/// to cover the largest comment a `u16` length can describe.
fn find_eocd(bytes: &[u8]) -> Option<usize> {
    let last = bytes.len().checked_sub(EOCD_LEN)?;
    let first = last.saturating_sub(u16::MAX as usize);
    (first..=last).rev().find(|&at| {
        u32le(bytes, at) == Some(EOCD_SIG)
            && u16le(bytes, at + 20)
                .is_some_and(|comment| bytes.len() - at - EOCD_LEN == comment as usize)
    })
}

/// Entry count and byte range of the central directory.
fn locate_central_directory(bytes: &[u8], eocd: usize) -> Result<(usize, usize, usize), ZipError> {
    let bad = ZipError::BadCentralDirectory;
    let mut count = u16le(bytes, eocd + 10).ok_or(bad)? as usize;
    let mut size = u32le(bytes, eocd + 12).ok_or(bad)? as usize;
    let mut offset = u32le(bytes, eocd + 16).ok_or(bad)? as usize;

    // Zip64: the 32-bit fields saturate and the real values live in the Zip64
    // end-of-central-directory record the locator just before the EOCD names.
    let saturated = count == ZIP64_MARKER_16 as usize
        || size == ZIP64_MARKER_32 as usize
        || offset == ZIP64_MARKER_32 as usize;
    if saturated {
        let locator = eocd.checked_sub(20).ok_or(bad)?;
        if u32le(bytes, locator) == Some(EOCD64_LOCATOR_SIG) {
            let at = usize::try_from(u64le(bytes, locator + 8).ok_or(bad)?).map_err(|_| bad)?;
            if u32le(bytes, at) == Some(EOCD64_SIG) {
                count = usize::try_from(u64le(bytes, at + 32).ok_or(bad)?).map_err(|_| bad)?;
                size = usize::try_from(u64le(bytes, at + 40).ok_or(bad)?).map_err(|_| bad)?;
                offset = usize::try_from(u64le(bytes, at + 48).ok_or(bad)?).map_err(|_| bad)?;
            }
        }
    }

    if count == 0 {
        return Ok((0, offset, size));
    }
    // The recorded offset is relative to the start of the archive, which is
    // not the start of the file when a stub is prepended (self-extracting
    // archives). Fall back to placing the directory by its size.
    if u32le(bytes, offset) != Some(CENTRAL_SIG) {
        offset = eocd.checked_sub(size).ok_or(bad)?;
        if u32le(bytes, offset) != Some(CENTRAL_SIG) {
            return Err(bad);
        }
    }
    Ok((count, offset, size))
}

/// Parse every central-directory file header into a [`RawEntry`].
fn read_central_directory(bytes: &[u8]) -> Result<Vec<RawEntry>, ZipError> {
    let eocd = find_eocd(bytes).ok_or(ZipError::NotAnArchive)?;
    let (count, offset, _size) = locate_central_directory(bytes, eocd)?;
    if count == 0 {
        return Ok(Vec::new());
    }

    let mut entries = Vec::with_capacity(count.min(1024));
    let mut at = offset;
    while entries.len() < count {
        if u32le(bytes, at) != Some(CENTRAL_SIG) {
            break;
        }
        let bad = ZipError::BadCentralDirectory;
        let flags = u16le(bytes, at + 8).ok_or(bad)?;
        let time = u16le(bytes, at + 12).ok_or(bad)?;
        let date = u16le(bytes, at + 14).ok_or(bad)?;
        let compressed = u32le(bytes, at + 20).ok_or(bad)?;
        let size = u32le(bytes, at + 24).ok_or(bad)?;
        let name_len = u16le(bytes, at + 28).ok_or(bad)? as usize;
        let extra_len = u16le(bytes, at + 30).ok_or(bad)? as usize;
        let comment_len = u16le(bytes, at + 32).ok_or(bad)? as usize;

        let name_at = at + CENTRAL_HEADER_LEN;
        let name_bytes = bytes.get(name_at..name_at + name_len).ok_or(bad)?;
        let extra = bytes
            .get(name_at + name_len..name_at + name_len + extra_len)
            .ok_or(bad)?;
        // Names are UTF-8 when flag bit 11 is set and CP437 otherwise; both
        // agree over ASCII, so decoding lossily keeps every readable name.
        let name = String::from_utf8_lossy(name_bytes).into_owned();

        let (size, compressed) = zip64_sizes(extra, size, compressed);
        entries.push(RawEntry {
            is_dir: name.ends_with('/'),
            name,
            size,
            compressed,
            encrypted: flags & 1 != 0,
            dos: u32::from(date) << 16 | u32::from(time),
        });
        at = name_at + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// Resolve saturated 32-bit sizes from the Zip64 extra field (header id 1),
/// whose `u64` values appear in the fixed order uncompressed, compressed.
fn zip64_sizes(extra: &[u8], size: u32, compressed: u32) -> (u64, u64) {
    let mut size = u64::from(size);
    let mut compressed = u64::from(compressed);
    if size != u64::from(ZIP64_MARKER_32) && compressed != u64::from(ZIP64_MARKER_32) {
        return (size, compressed);
    }
    let mut at = 0;
    while let (Some(id), Some(len)) = (u16le(extra, at), u16le(extra, at + 2)) {
        let body = at + 4;
        let len = len as usize;
        if id == 1 {
            let mut field = body;
            if size == u64::from(ZIP64_MARKER_32) {
                if let Some(v) = u64le(extra, field) {
                    size = v;
                }
                field += 8;
            }
            if compressed == u64::from(ZIP64_MARKER_32) {
                if let Some(v) = u64le(extra, field) {
                    compressed = v;
                }
            }
            break;
        }
        at = body + len;
    }
    (size, compressed)
}

/// Format a packed DOS date/time, or `None` when the archive left it unset.
fn dos_datetime(dos: u32) -> Option<String> {
    let date = (dos >> 16) as u16;
    let time = (dos & 0xffff) as u16;
    if date == 0 {
        return None;
    }
    let year = 1980 + (date >> 9);
    let month = (date >> 5) & 0xf;
    let day = date & 0x1f;
    let hour = time >> 11;
    let minute = (time >> 5) & 0x3f;
    Some(format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}"
    ))
}

/// Byte count in binary units, one decimal above a kibibyte.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut whole = bytes;
    let mut remainder = 0;
    let mut unit = 0;
    while whole >= 1024 && unit + 1 < UNITS.len() {
        remainder = whole % 1024;
        whole /= 1024;
        unit += 1;
    }
    if unit == 0 {
        format!("{whole} B")
    } else {
        format!("{whole}.{} {}", remainder * 10 / 1024, UNITS[unit])
    }
}

/// Pad `s` to `width` columns, or truncate it with an ellipsis.
fn fit(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len <= width {
        format!("{s:<width$}")
    } else if width == 0 {
        String::new()
    } else {
        let mut out: String = s.chars().take(width - 1).collect();
        out.push('\u{2026}');
        out
    }
}

/// Right-align `s` in `width` columns, truncating from the left if it is wider.
fn pad_left(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len <= width {
        format!("{s:>width$}")
    } else {
        s.chars().skip(len - width).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal stored (uncompressed) archive from `(name, body)`
    /// pairs. Enough of the format for the central-directory reader: local
    /// headers, then a central directory, then an EOCD record.
    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        // 2024-03-11 09:42 in DOS date/time.
        const DATE: u16 = (44 << 9) | (3 << 5) | 0x0b;
        const TIME: u16 = (9 << 11) | (42 << 5);
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, body) in files {
            let offset = u32::try_from(out.len()).unwrap();
            let size = u32::try_from(body.len()).unwrap();
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&[10, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&TIME.to_le_bytes());
            out.extend_from_slice(&DATE.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // crc, unchecked here
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(body);

            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&[20, 0, 10, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&TIME.to_le_bytes());
            central.extend_from_slice(&DATE.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
            central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = u32::try_from(out.len()).unwrap();
        let cd_size = u32::try_from(central.len()).unwrap();
        let count = u16::try_from(files.len()).unwrap();
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn sample() -> Vec<u8> {
        archive(&[
            ("Cargo.toml", b"[package]"),
            ("src/", b""),
            ("src/lib.rs", b"fn main() {}"),
            ("src/plugins/zip.rs", b"mod zip;"),
            ("README.md", b"# hi"),
        ])
    }

    fn plain(text: &Text) -> Vec<String> {
        text.lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn lists_only_the_first_level() {
        let listing = ZipListing::read(&sample()).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["src/", "Cargo.toml", "README.md"]);
    }

    #[test]
    fn folds_nested_entries_into_their_directory() {
        let listing = ZipListing::read(&sample()).unwrap();
        let src = &listing.entries[0];
        assert!(src.is_dir);
        // `src/lib.rs` and `src/plugins/zip.rs`; the `src/` entry is the
        // container, not an item in it.
        assert_eq!(src.entries, 2);
        assert_eq!(
            src.size,
            "fn main() {}".len() as u64 + "mod zip;".len() as u64
        );
        assert_eq!(src.modified.as_deref(), Some("2024-03-11 09:42"));
    }

    #[test]
    fn counts_every_entry_in_the_summary() {
        let listing = ZipListing::read(&sample()).unwrap();
        assert_eq!(listing.files, 4);
        assert_eq!(listing.directories, 1);
        assert_eq!(listing.size, 33);
        assert!(listing.summary().starts_with("4 files in 1 directory"));
    }

    #[test]
    fn directory_without_its_own_entry_is_still_a_directory() {
        let listing = ZipListing::read(&archive(&[("docs/guide.md", b"x")])).unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert!(listing.entries[0].is_dir);
        assert_eq!(listing.entries[0].name, "docs/");
        assert_eq!(listing.directories, 0);
    }

    #[test]
    fn reads_an_archive_behind_a_prepended_stub() {
        let mut bytes = b"#!/bin/sh\nself-extracting stub\n".to_vec();
        bytes.extend_from_slice(&sample());
        assert_eq!(ZipListing::read(&bytes).unwrap().files, 4);
    }

    #[test]
    fn reads_an_archive_with_a_trailing_comment() {
        let mut bytes = sample();
        let comment = b"archive comment";
        let len = u16::try_from(comment.len()).unwrap();
        let at = bytes.len() - 2;
        bytes[at..].copy_from_slice(&len.to_le_bytes());
        bytes.extend_from_slice(comment);
        assert_eq!(ZipListing::read(&bytes).unwrap().files, 4);
    }

    #[test]
    fn empty_archive_lists_nothing() {
        let listing = ZipListing::read(&archive(&[])).unwrap();
        assert!(listing.entries.is_empty());
        assert_eq!(
            plain(&ZipView::new().render_bytes(&archive(&[]), 60))[2],
            "(no entries)"
        );
    }

    #[test]
    fn non_archives_report_an_error() {
        assert_eq!(
            ZipListing::read(b"not a zip").unwrap_err(),
            ZipError::NotAnArchive
        );
        let text = ZipView::new().render_bytes(b"not a zip", 60);
        assert!(plain(&text)[0].starts_with("Cannot list archive:"));
    }

    #[test]
    fn claims_zip_content_only() {
        let view = ZipView::new();
        assert!(view.matches_content(&sample()));
        assert!(!view.matches_content(b"plain text\n"));
        // A ZIP signature with nothing behind it is not listable.
        assert!(!view.matches_content(b"PK\x03\x04"));
    }

    #[test]
    fn matches_archive_extensions() {
        assert!(ZipView::new().matches(std::path::Path::new("a.ZIP")));
        assert!(ZipView::new().matches(std::path::Path::new("lib.jar")));
        assert!(!ZipView::new().matches(std::path::Path::new("a.md")));
    }

    #[test]
    fn rows_fit_the_viewport_width() {
        for width in [24u16, 40, 60, 100] {
            for line in plain(&ZipView::new().render_bytes(&sample(), width)) {
                assert!(
                    line.chars().count() <= width as usize,
                    "row wider than {width}: {line:?}"
                );
            }
        }
    }

    #[test]
    fn renders_counts_and_sizes() {
        let rows = plain(&ZipView::new().render_bytes(&sample(), 50));
        assert!(rows[2].starts_with("src/"), "{:?}", rows[2]);
        assert!(rows[2].contains("2 items"), "{:?}", rows[2]);
        let one = ZipView::new().render_bytes(&archive(&[("docs/guide.md", b"x")]), 50);
        assert!(plain(&one)[2].contains("1 item "), "{:?}", plain(&one)[2]);
        assert!(rows[2].ends_with("20 B"), "{:?}", rows[2]);
        assert!(rows[3].starts_with("Cargo.toml"), "{:?}", rows[3]);
    }

    #[test]
    fn wide_viewports_gain_a_date_column() {
        let rows = plain(&ZipView::new().render_bytes(&sample(), 80));
        assert!(rows[2].ends_with("2024-03-11 09:42"), "{:?}", rows[2]);
    }

    #[test]
    fn sizes_use_binary_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(1024 * 1024 * 3 / 2), "1.5 MiB");
    }

    #[test]
    fn names_wider_than_their_column_are_truncated() {
        assert_eq!(fit("abcdef", 4), "abc\u{2026}");
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(pad_left("7 B", 5), "  7 B");
    }
}
