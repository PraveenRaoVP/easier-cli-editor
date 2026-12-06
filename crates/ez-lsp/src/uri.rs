//! `file://` URI conversion.

use std::path::{Path, PathBuf};

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/')
}

fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        let s = path.to_string_lossy().replace('\\', "/");
        if s.starts_with('/') { s.into_bytes() } else { format!("/{s}").into_bytes() }
    }
}

/// Convert a path into a percent-encoded `file:///` URI. Relative paths are resolved against the current directory.
pub fn path_to_uri(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = String::from("file://");
    for b in path_bytes(&abs) {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Convert a `file://` URI into a path. Returns `None` for other schemes.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://").or_else(|| uri.strip_prefix("FILE://"))?;
    // Skip the authority ("" or "localhost").
    let path_part = &rest[rest.find('/')?..];
    let path_part = path_part.split(['?', '#']).next().unwrap_or(path_part);
    let raw = path_part.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let (Some(h), Some(l)) = (hex(raw[i + 1]), hex(raw[i + 2]))
        {
            bytes.push(h * 16 + l);
            i += 3;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let s = String::from_utf8_lossy(&bytes).into_owned();
        // "/C:/x" -> "C:/x"
        let s = if s.len() > 2 && s.as_bytes()[2] == b':' { s[1..].to_string() } else { s };
        Some(PathBuf::from(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_spaces_and_unicode() {
        let p = Path::new("/tmp/my dir/héllo 𝄞/a#b%c.rs");
        let uri = path_to_uri(p);
        assert_eq!(uri, "file:///tmp/my%20dir/h%C3%A9llo%20%F0%9D%84%9E/a%23b%25c.rs");
        assert_eq!(uri_to_path(&uri).unwrap(), p);
    }

    #[test]
    fn decode_variants() {
        assert_eq!(uri_to_path("file:///a/b%20c").unwrap(), Path::new("/a/b c"));
        assert_eq!(uri_to_path("file://localhost/a/b").unwrap(), Path::new("/a/b"));
        assert_eq!(uri_to_path("file:///a/%e2%82%ac").unwrap(), Path::new("/a/€"));
        assert_eq!(uri_to_path("file:///a/100%").unwrap(), Path::new("/a/100%"));
        assert!(uri_to_path("https://example.com/x").is_none());
    }
}
