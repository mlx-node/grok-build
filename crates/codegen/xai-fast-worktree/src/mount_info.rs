//! Shared `/proc/self/mountinfo` parser.
//!
//! Parses mountinfo into structured `MountEntry` values for btrfs detection
//! and metadata cleanup.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// Parsed `/proc/self/mountinfo` line:
/// `ID PARENT MAJOR:MINOR ROOT MOUNTPOINT OPTIONS - FSTYPE SOURCE SUPER_OPTIONS`.
#[derive(Debug, Clone)]
pub struct MountEntry {
    /// Mount ID.
    #[allow(dead_code)]
    pub mount_id: u32,
    /// Parent mount ID.
    #[allow(dead_code)]
    pub parent_id: u32,
    /// Root of the mount within the filesystem.
    #[allow(dead_code)]
    pub root: String,
    /// Mount point (where it's visible in the VFS).
    pub mount_point: PathBuf,
    /// Filesystem type (e.g., "ext4", "btrfs").
    pub fs_type: String,
    /// Mount source (device or special).
    #[allow(dead_code)]
    pub source: String,
    /// Super-block options.
    #[allow(dead_code)]
    pub super_options: String,
}

/// Read and parse `/proc/self/mountinfo`.
pub fn parse_mountinfo() -> Result<Vec<MountEntry>> {
    let content =
        std::fs::read("/proc/self/mountinfo").context("read /proc/self/mountinfo")?;
    Ok(parse_mountinfo_bytes(&content))
}

/// Parse mountinfo from a string (testable without /proc).
pub fn parse_mountinfo_from(content: &str) -> Vec<MountEntry> {
    parse_mountinfo_bytes(content.as_bytes())
}

/// Parse mountinfo from raw bytes, preserving non-ASCII and non-UTF-8 paths.
pub fn parse_mountinfo_bytes(content: &[u8]) -> Vec<MountEntry> {
    content
        .split(|&b| b == b'\n')
        .filter_map(parse_line_bytes)
        .collect()
}

/// Return the first mount entry located at or underneath `path`.
///
/// Ancestor mounts containing `path` (such as `/` or `/home`) do not match;
/// mounts rooted at `path` itself or any descendant directory do.
pub fn active_mount_at_or_under<'a>(
    entries: &'a [MountEntry],
    path: &std::path::Path,
) -> Option<&'a MountEntry> {
    entries
        .iter()
        .find(|entry| entry.mount_point.starts_with(path))
}

// ── Internal helpers ─────────────────────────────────────────────────────

/// Parse a single mountinfo line from raw bytes.
/// Linux `show_mountinfo` separates fields with literal ASCII spaces (`' '`)
/// and octal-escapes space, tab, newline, and backslash; other bytes (such as
/// `\r` or UTF-8) are emitted verbatim inside path fields.
fn parse_line_bytes(line: &[u8]) -> Option<MountEntry> {
    if line.is_empty() {
        return None;
    }
    let parts: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
    if parts.len() < 10 {
        return None;
    }

    let mount_id = std::str::from_utf8(parts.first()?).ok()?.parse::<u32>().ok()?;
    let parent_id = std::str::from_utf8(parts.get(1)?).ok()?.parse::<u32>().ok()?;
    let root = String::from_utf8_lossy(parts.get(3)?).into_owned();
    let mount_point = bytes_to_pathbuf(unescape_mountinfo_bytes(parts.get(4).copied()?));

    // Find the `-` separator.
    let sep_idx = parts.iter().position(|&p| p == b"-")?;
    let fs_type = String::from_utf8_lossy(parts.get(sep_idx + 1)?).into_owned();
    let source = parts
        .get(sep_idx + 2)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .unwrap_or_default();
    let super_options = parts
        .get(sep_idx + 3)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .unwrap_or_default();

    Some(MountEntry {
        mount_id,
        parent_id,
        root,
        mount_point,
        fs_type,
        source,
        super_options,
    })
}

/// Unescape octal escapes in mountinfo byte fields (e.g., `\040` → space),
/// preserving all non-ASCII UTF-8 or arbitrary Unix path bytes verbatim.
fn unescape_mountinfo_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes.get(i).copied() == Some(b'\\')
            && let Some(&[o1, o2, o3]) = bytes.get(i + 1..i + 4)
            && (b'0'..=b'3').contains(&o1)
            && (b'0'..=b'7').contains(&o2)
            && (b'0'..=b'7').contains(&o3)
        {
            let val = (o1 - b'0') * 64 + (o2 - b'0') * 8 + (o3 - b'0');
            result.push(val);
            i += 4;
            continue;
        }
        if let Some(&b) = bytes.get(i) {
            result.push(b);
        }
        i += 1;
    }

    result
}

#[cfg(unix)]
fn bytes_to_pathbuf(bytes: Vec<u8>) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

#[cfg(not(unix))]
fn bytes_to_pathbuf(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SAMPLE_MOUNTINFO: &str = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw,errors=continue
55 22 259:1 /btrfs-img /mnt/btrfs rw,relatime - btrfs /dev/loop0 rw,space_cache=v2,subvolid=256
";

    #[test]
    fn test_parse_mountinfo_entry_count() {
        let entries = parse_mountinfo_from(SAMPLE_MOUNTINFO);
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn test_parse_mountinfo_btrfs_entry() {
        let entries = parse_mountinfo_from(SAMPLE_MOUNTINFO);
        let btrfs = entries.iter().find(|e| e.fs_type == "btrfs").unwrap();
        assert_eq!(btrfs.mount_point, PathBuf::from("/mnt/btrfs"));
        assert_eq!(btrfs.source, "/dev/loop0");
        assert!(btrfs.super_options.contains("subvolid=256"));
    }

    #[test]
    fn test_unescape_mountinfo_space() {
        assert_eq!(unescape_mountinfo_bytes(b"/a\\040b/c"), b"/a b/c");
    }

    #[test]
    fn test_unescape_mountinfo_backslash() {
        // \134 is ASCII backslash
        assert_eq!(unescape_mountinfo_bytes(b"/a\\134b"), b"/a\\b");
    }

    #[test]
    fn test_parse_mountinfo_preserves_utf8_and_raw_bytes() {
        let line = b"99 22 0:42 / /home/Andr\xc3\xa9/wt\\040\rdir rw - overlay overlay rw\n";
        let entries = parse_mountinfo_bytes(line);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.first().unwrap().mount_point,
            PathBuf::from("/home/Andr\u{00e9}/wt \rdir")
        );
    }

    #[test]
    fn test_parse_mountinfo_ids() {
        let entries = parse_mountinfo_from(SAMPLE_MOUNTINFO);
        let root = entries
            .iter()
            .find(|e| e.mount_point == Path::new("/"))
            .unwrap();
        assert_eq!(root.mount_id, 22);
        assert_eq!(root.parent_id, 1);
    }

    #[test]
    fn test_parse_empty_mountinfo() {
        let entries = parse_mountinfo_from("");
        assert!(entries.is_empty());
    }

    #[test]
    fn test_parse_malformed_line() {
        let entries = parse_mountinfo_from("garbage data");
        assert!(entries.is_empty());
    }
}
