use chrono::{DateTime, Utc};

pub type Ts = DateTime<Utc>;

pub fn now() -> Ts {
    Utc::now()
}

pub fn ts(s: &str) -> Option<Ts> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

pub fn fmt_ts(t: Ts) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// "now", "5m", "3h", "2d", "6w".
pub fn ago(t: Ts, now: Ts) -> String {
    let s = (now - t).num_seconds().max(0);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        86400..1209600 => format!("{}d", s / 86400),
        _ => format!("{}w", s / 604800),
    }
}

/// "just now", "5m ago".
pub fn ago_phrase(t: Ts, now: Ts) -> String {
    match ago(t, now).as_str() {
        "now" => "just now".into(),
        a => format!("{a} ago"),
    }
}

/// Cuts to `width` characters, ending in "…" when something was cut.
pub fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(width - 1).collect();
    out.push('…');
    out
}

/// Pads or cuts to exactly `width` characters.
pub fn fit(s: &str, width: usize) -> String {
    let t = truncate(s, width);
    let pad = width.saturating_sub(t.chars().count());
    format!("{t}{}", " ".repeat(pad))
}

pub fn first_line(s: &str) -> &str {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_marks_cuts() {
        assert_eq!(truncate("abcdef", 6), "abcdef");
        assert_eq!(truncate("abcdefg", 6), "abcde…");
        assert_eq!(truncate("héllo wörld", 5), "héll…");
        assert_eq!(fit("ab", 4), "ab  ");
    }

    #[test]
    fn ago_buckets() {
        let now = ts("2026-01-10T12:00:00Z").unwrap();
        assert_eq!(ago(ts("2026-01-10T11:59:30Z").unwrap(), now), "now");
        assert_eq!(ago(ts("2026-01-10T11:00:00Z").unwrap(), now), "1h");
        assert_eq!(ago(ts("2026-01-08T12:00:00Z").unwrap(), now), "2d");
        assert_eq!(ago(ts("2025-12-01T12:00:00Z").unwrap(), now), "5w");
    }
}
