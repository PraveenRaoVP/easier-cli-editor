//! Small dependency-free helpers: time formatting, randomness, base64, URL encoding.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch (may be negative before 1970).
pub fn now_millis() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    }
}

/// Broken-down UTC time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
    /// 0 = Sunday.
    pub weekday: u32,
}

/// Convert Unix milliseconds to a UTC civil time (Howard Hinnant's algorithm).
pub fn civil_from_millis(ms: i64) -> Civil {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000) as u32;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    Civil {
        year,
        month,
        day,
        hour: (sod / 3600) as u32,
        minute: (sod % 3600 / 60) as u32,
        second: (sod % 60) as u32,
        millis,
        weekday: (days + 4).rem_euclid(7) as u32,
    }
}

/// Days since the epoch for a civil date.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `2024-01-31T12:34:56.789Z`
pub fn iso8601(ms: i64) -> String {
    let c = civil_from_millis(ms);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", c.year, c.month, c.day, c.hour, c.minute, c.second, c.millis)
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `Wed, 31 Jan 2024 12:34:56 GMT`
pub fn rfc1123(ms: i64) -> String {
    let c = civil_from_millis(ms);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[c.weekday as usize],
        c.day,
        MONTHS[(c.month - 1) as usize],
        c.year,
        c.hour,
        c.minute,
        c.second
    )
}

/// `20240131-123456` (used in saved-response file names).
pub fn compact_timestamp(ms: i64) -> String {
    let c = civil_from_millis(ms);
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", c.year, c.month, c.day, c.hour, c.minute, c.second)
}

/// Format with Day.js / Moment-style tokens: `YYYY YY MM M DD D HH H hh mm m ss s SSS A a ddd MMM`.
/// Text in `[brackets]` is copied literally.
pub fn custom_format(ms: i64, fmt: &str) -> String {
    let c = civil_from_millis(ms);
    let tokens: [(&str, String); 19] = [
        ("YYYY", format!("{:04}", c.year)),
        ("YY", format!("{:02}", c.year.rem_euclid(100))),
        ("MMM", MONTHS[(c.month - 1) as usize].to_string()),
        ("MM", format!("{:02}", c.month)),
        ("M", c.month.to_string()),
        ("DD", format!("{:02}", c.day)),
        ("D", c.day.to_string()),
        ("ddd", WEEKDAYS[c.weekday as usize].to_string()),
        ("HH", format!("{:02}", c.hour)),
        ("H", c.hour.to_string()),
        ("hh", format!("{:02}", (c.hour + 11) % 12 + 1)),
        ("h", ((c.hour + 11) % 12 + 1).to_string()),
        ("mm", format!("{:02}", c.minute)),
        ("m", c.minute.to_string()),
        ("ss", format!("{:02}", c.second)),
        ("s", c.second.to_string()),
        ("SSS", format!("{:03}", c.millis)),
        ("A", if c.hour < 12 { "AM" } else { "PM" }.to_string()),
        ("a", if c.hour < 12 { "am" } else { "pm" }.to_string()),
    ];
    let mut out = String::new();
    let mut rest = fmt;
    'outer: while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix('[')
            && let Some(end) = stripped.find(']')
        {
            out.push_str(&stripped[..end]);
            rest = &stripped[end + 1..];
            continue;
        }
        for (tok, val) in &tokens {
            if let Some(r) = rest.strip_prefix(tok) {
                out.push_str(val);
                rest = r;
                continue 'outer;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// Apply an offset such as `-1 d` / `2 h` to a timestamp. Units: `y M w d h m s ms`.
pub fn apply_offset(ms: i64, amount: i64, unit: &str) -> Option<i64> {
    let c = civil_from_millis(ms);
    let step: i64 = match unit {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        "w" => 7 * 86_400_000,
        "M" | "y" => {
            let months = if unit == "y" { amount * 12 } else { amount };
            let total = c.year * 12 + i64::from(c.month - 1) + months;
            let (year, month) = (total.div_euclid(12), (total.rem_euclid(12) + 1) as u32);
            let dim = days_in_month(year, month);
            let day = c.day.min(dim);
            let days = days_from_civil(year, month, day);
            let sod = ms.rem_euclid(86_400_000);
            return Some(days * 86_400_000 + sod);
        }
        _ => return None,
    };
    Some(ms + amount * step)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A non-cryptographic random `u64` (std `RandomState` + time + counter, run through splitmix).
pub fn random_u64() -> u64 {
    let mut h = RandomState::new().build_hasher();
    h.write_i64(now_millis());
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    let mut z = h.finish().wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Random integer in `min..max` (max exclusive, like the VS Code REST Client).
pub fn random_range(min: i64, max: i64) -> i64 {
    if max <= min {
        return min;
    }
    let span = (max - min) as u64;
    min + (random_u64() % span) as i64
}

/// Random RFC 4122 version-4 UUID.
pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&random_u64().to_le_bytes());
    b[8..].copy_from_slice(&random_u64().to_le_bytes());
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// `application/x-www-form-urlencoded`-style percent encoding (space as `%20`).
pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Quote a string for a POSIX shell using single quotes.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=@,+%".contains(&b)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}
