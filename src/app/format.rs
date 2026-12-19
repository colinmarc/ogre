use jiff::Timestamp;

pub fn relative(at: Timestamp) -> String {
    let seconds = Timestamp::now().duration_since(at).as_secs();
    let (value, unit) = if seconds < 60 {
        return "now".into();
    } else if seconds < 3600 {
        (seconds / 60, "m")
    } else if seconds < 86_400 {
        (seconds / 3600, "h")
    } else if seconds < 86_400 * 30 {
        (seconds / 86_400, "d")
    } else if seconds < 86_400 * 365 {
        (seconds / (86_400 * 30), "mo")
    } else {
        (seconds / (86_400 * 365), "y")
    };
    format!("{value}{unit}")
}

pub fn absolute(at: Timestamp) -> String {
    let zoned = at.to_zoned(jiff::tz::TimeZone::system());
    zoned.strftime("%Y-%m-%d %H:%M").to_string()
}

pub fn short_sha(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('>'))
        .or_else(|| text.lines().next())
        .unwrap_or("")
}

pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((directory, name)) => (directory, name),
        None => ("", path),
    }
}
