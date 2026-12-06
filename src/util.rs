use std::time::{SystemTime, UNIX_EPOCH};

pub fn size(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    match i {
        0 => format!("{b} B"),
        _ if v < 10.0 => format!("{v:.2} {}", UNITS[i]),
        _ => format!("{v:.1} {}", UNITS[i]),
    }
}

pub fn opt_size(b: Option<u64>) -> String {
    b.map(size).unwrap_or_else(|| "—".into())
}

pub fn num(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// yyyy-mm-dd in UTC, without pulling in a date crate.
pub fn date(t: Option<SystemTime>) -> String {
    let Some(secs) = t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64) else {
        return String::new();
    };
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1536), "1.50 KB");
        assert_eq!(size(17_179_869_184), "16.0 GB");
        assert_eq!(num(1_455_737), "1,455,737");
        assert_eq!(date(Some(UNIX_EPOCH + Duration::from_secs(1_765_000_000))), "2025-12-06");
    }
}
