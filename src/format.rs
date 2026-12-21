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

/// One line of a comment for a list: its first line, without the Markdown
/// that would only show as punctuation there.
pub fn preview(text: &str, max: usize) -> String {
    truncate(&plain(first_line(text)), max)
}

/// The same for text with nowhere else to be read in full: all of its lines
/// run together.
pub fn preview_all(text: &str, max: usize) -> String {
    let lines: Vec<&str> = text.split_whitespace().collect();
    truncate(&plain(&lines.join(" ")), max)
}

/// A line of Markdown as plain text: no emphasis or code marks, no heading
/// or list marker, and a link as only its text.
fn plain(line: &str) -> String {
    let line = line.trim_start_matches('#').trim_start();
    let line = ["- ", "* ", "+ "]
        .iter()
        .find_map(|marker| line.strip_prefix(marker))
        .unwrap_or(line);
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("**").or_else(|| rest.strip_prefix('`')) {
            rest = after;
        } else if c == '['
            && let Some((text, after)) = rest[1..].split_once("](")
            && !text.contains(['[', ']'])
            && let Some((_, after)) = after.split_once(')')
        {
            out.push_str(text);
            rest = after;
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((directory, name)) => (directory, name),
        None => ("", path),
    }
}

/// The suffix that makes a regular noun agree with `n`.
pub fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// `n` things, as in "1 file" or "3 files".
pub fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", plural(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_split_into_directory_and_name() {
        assert_eq!(split_path("src/app/mod.rs"), ("src/app", "mod.rs"));
        assert_eq!(split_path("Cargo.toml"), ("", "Cargo.toml"));
    }

    #[test]
    fn first_line_skips_blank_and_quoted_lines() {
        assert_eq!(first_line("\n> quoted\n  reply  \nmore"), "reply");
        assert_eq!(first_line("> only a quote"), "> only a quote");
        assert_eq!(first_line(""), "");
    }

    #[test]
    fn previews_drop_markdown() {
        assert_eq!(
            preview("**Apo**: `skip_expectations`: what?\nmore", 80),
            "Apo: skip_expectations: what?"
        );
        assert_eq!(
            preview("## See [the docs](https://x.y/z) *now*", 80),
            "See the docs *now*"
        );
        assert_eq!(preview("- [ ] a[0] * b", 80), "[ ] a[0] * b");
        assert_eq!(
            preview_all("**Apo**:\n\nQuery:  fine", 80),
            "Apo: Query: fine"
        );
        assert_eq!(preview_all("one two three", 8), "one two…");
    }

    #[test]
    fn shas_and_text_are_shortened() {
        assert_eq!(short_sha("0123456789"), "0123456");
        assert_eq!(short_sha("abc"), "abc");
        assert_eq!(truncate("more than ten", 10), "more than…");
        assert_eq!(truncate("short", 10), "short");
    }

    #[test]
    fn counts_agree_with_their_noun() {
        assert_eq!(count(0, "file"), "0 files");
        assert_eq!(count(1, "file"), "1 file");
        assert_eq!(count(2, "pending comment"), "2 pending comments");
        assert_eq!(plural(1), "");
        assert_eq!(plural(11), "s");
    }

    #[test]
    fn relative_times_pick_the_largest_unit() {
        let ago = |seconds: i64| Timestamp::now() - jiff::SignedDuration::from_secs(seconds);
        assert_eq!(relative(ago(5)), "now");
        assert_eq!(relative(ago(90)), "1m");
        assert_eq!(relative(ago(3 * 3600 + 5)), "3h");
        assert_eq!(relative(ago(2 * 86_400 + 5)), "2d");
        assert_eq!(relative(ago(65 * 86_400)), "2mo");
        assert_eq!(relative(ago(800 * 86_400)), "2y");
    }

    #[test]
    fn relative_and_absolute_times() {
        let hour_ago = Timestamp::now() - jiff::SignedDuration::from_secs(3700);
        assert_eq!(relative(hour_ago), "1h");
        assert_eq!(relative(Timestamp::now()), "now");
        let text = absolute(Timestamp::UNIX_EPOCH);
        assert_eq!(text.len(), "1970-01-01 00:00".len());
        assert!(text.starts_with("19"));
    }
}
