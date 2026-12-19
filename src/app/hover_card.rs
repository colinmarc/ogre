use std::ops::Range;

use gpui_kit::component::{ActiveTheme as _, Rope, highlighter::SyntaxHighlighter};
use gpui_kit::{App, HighlightStyle, SharedString};

/// A hover reply taken apart: servers answer with the symbol's declaration in
/// code fences, then its documentation.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HoverParts {
    /// Where the symbol lives, such as its module path.
    pub container: Option<String>,
    /// The declaration: each fence's language and code.
    pub code: Vec<(String, String)>,
    /// The documentation, as Markdown.
    pub docs: Option<String>,
    /// The symbol's page on a documentation site, when the reply ends with
    /// a link to it.
    pub link: Option<String>,
}

fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.len() >= 3
        && ["-", "*", "_"]
            .iter()
            .any(|mark| line.chars().all(|c| c.to_string() == *mark))
}

/// Splits hover Markdown into the code fences it opens with and the prose
/// after them.
pub fn parse(markdown: &str) -> HoverParts {
    let markdown = &markdown.replace("\r\n", "\n");
    let mut parts = HoverParts::default();
    let mut lines = markdown.split('\n');
    let mut consumed = 0;
    let mut rest = None;
    while let Some(line) = lines.next() {
        let start = consumed;
        consumed += line.len() + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || is_rule(trimmed) {
            continue;
        }
        let Some(language) = trimmed.strip_prefix("```") else {
            rest = Some(start);
            break;
        };
        let mut code = Vec::new();
        for line in lines.by_ref() {
            consumed += line.len() + 1;
            if line.trim_start().starts_with("```") {
                break;
            }
            code.push(line);
        }
        let code = code.join("\n");
        if !code.trim().is_empty() {
            parts
                .code
                .push((language.trim().to_string(), code.trim_end().to_string()));
        }
    }
    if let Some(start) = rest {
        let (docs, link) = split_trailing_link(markdown[start.min(markdown.len())..].trim());
        parts.link = link;
        if !docs.is_empty() {
            parts.docs = Some(docs.to_string());
        }
    }
    if parts.code.len() > 1 && !parts.code[0].1.contains('\n') {
        parts.container = Some(parts.code.remove(0).1);
    }
    parts
}

/// Takes a closing paragraph that is nothing but a link to a web page off
/// the documentation, with the rule above it: gopls ends its hovers with the
/// symbol's page on pkg.go.dev that way.
fn split_trailing_link(docs: &str) -> (&str, Option<String>) {
    let (before, last) = match docs.rfind("\n\n") {
        Some(ix) => (&docs[..ix], docs[ix..].trim()),
        None => ("", docs),
    };
    let url = last
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|rest| rest.split_once("]("))
        .map(|(_, url)| url)
        .filter(|url| {
            (url.starts_with("https://") || url.starts_with("http://"))
                && !url.contains(char::is_whitespace)
                && !last.contains('\n')
        });
    let Some(url) = url else {
        return (docs, None);
    };
    let mut before = before.trim_end();
    if let Some(ix) = before.rfind('\n').map_or(Some(0), |ix| Some(ix + 1))
        && is_rule(&before[ix..])
    {
        before = before[..ix].trim_end();
    }
    (before, Some(url.to_string()))
}

pub struct CodeBlock {
    pub text: SharedString,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
}

/// What the hover card shows, ready to paint.
pub struct HoverContent {
    pub container: Option<SharedString>,
    pub code: Vec<CodeBlock>,
    pub docs: Option<SharedString>,
    pub link: Option<String>,
}

impl HoverContent {
    /// `language` highlights fences that name none.
    pub fn new(markdown: &str, language: &str, cx: &App) -> Self {
        let parts = parse(markdown);
        Self {
            container: parts.container.map(SharedString::from),
            code: parts
                .code
                .into_iter()
                .map(|(fence, code)| {
                    let language = if fence.is_empty() { language } else { &fence };
                    let highlights = highlight(language, &code, cx);
                    CodeBlock {
                        text: code.into(),
                        highlights,
                    }
                })
                .collect(),
            docs: parts.docs.map(SharedString::from),
            link: parts.link,
        }
    }
}

fn highlight(language: &str, code: &str, cx: &App) -> Vec<(Range<usize>, HighlightStyle)> {
    if language.is_empty() {
        return Vec::new();
    }
    let mut highlighter = SyntaxHighlighter::new(language);
    highlighter.update(None, &Rope::from(code), None);
    let mut styles = highlighter.styles(&(0..code.len()), cx.theme().highlight_theme.as_ref());
    styles.retain(|(range, _)| {
        range.start < range.end
            && range.end <= code.len()
            && code.is_char_boundary(range.start)
            && code.is_char_boundary(range.end)
    });
    styles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_analyzer_hovers_split_into_path_signature_and_docs() {
        let parts = parse(
            "\n```rust\nlog\n```\n\n```rust\npub struct RecordBuilder<'a> {\n    record: Record<'a>,\n}\n```\n\n---\n\nBuilder for [`Record`].\n\n```rust\nlet x = 1;\n```\n",
        );
        assert_eq!(parts.container.as_deref(), Some("log"));
        assert_eq!(
            parts.code,
            [(
                "rust".to_string(),
                "pub struct RecordBuilder<'a> {\n    record: Record<'a>,\n}".to_string()
            )]
        );
        assert_eq!(
            parts.docs.as_deref(),
            Some("Builder for [`Record`].\n\n```rust\nlet x = 1;\n```")
        );
    }

    #[test]
    fn a_lone_fence_is_the_declaration() {
        let parts =
            parse("```go\nfunc Println(a ...any) (n int, err error)\n```\n\nPrintln formats.");
        assert_eq!(parts.container, None);
        assert_eq!(parts.code.len(), 1);
        assert_eq!(parts.code[0].0, "go");
        assert_eq!(parts.docs.as_deref(), Some("Println formats."));
    }

    #[test]
    fn a_closing_link_is_the_documentation_page() {
        let url = "https://pkg.go.dev/github.com/google/uuid#Time.UnixTime";
        let parts = parse(&format!(
            "```go\nfunc (t Time) UnixTime() (sec int64, nsec int64)\n```\n\n---\n\nUnixTime converts t.\n\n\n---\n\n[`(uuid.Time).UnixTime` on pkg.go.dev]({url})"
        ));
        assert_eq!(parts.docs.as_deref(), Some("UnixTime converts t."));
        assert_eq!(parts.link.as_deref(), Some(url));

        // The link alone leaves no documentation.
        let parts = parse(&format!(
            "```go\nvar x int\n```\n\n---\n\n[x on pkg.go.dev]({url})"
        ));
        assert_eq!((parts.docs, parts.link.as_deref()), (None, Some(url)));

        // A link in a sentence, or to somewhere that isn't the web, stays.
        for docs in [
            "See [the guide](https://example.com/guide) first.",
            "Docs.\n\n[local](file:///tmp/x.html)",
            "Docs.\n\n[a](https://example.com/a) and [b](https://example.com/b)",
        ] {
            let parts = parse(docs);
            assert_eq!(
                (parts.docs.as_deref(), parts.link),
                (Some(docs), None),
                "{docs}"
            );
        }
    }

    #[test]
    fn prose_alone_is_documentation() {
        let parts = parse("Just **words**.\n\n---\n\nMore.");
        assert!(parts.code.is_empty());
        assert_eq!(
            parts.docs.as_deref(),
            Some("Just **words**.\n\n---\n\nMore.")
        );
        assert_eq!(parse(""), HoverParts::default());
        assert_eq!(parse("```rust\n```"), HoverParts::default());
    }

    #[test]
    fn an_unclosed_fence_is_still_code() {
        let parts = parse("```rust\nfn f()");
        assert_eq!(parts.code, [("rust".to_string(), "fn f()".to_string())]);
        assert_eq!(parts.docs, None);
    }
}
