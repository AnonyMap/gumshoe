//! Small text utilities shared by engines, page fetching and prompts.

use scraper::{ElementRef, Html, Node, Selector};

/// Collapse runs of whitespace to single spaces and trim.
pub fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Remove HTML tags from a fragment (e.g. Brave wraps matches in `<strong>`)
/// and decode entities, returning plain text.
pub fn strip_tags(fragment: &str) -> String {
    let doc = Html::parse_fragment(fragment);
    collapse_ws(&doc.root_element().text().collect::<String>())
}

/// Truncate to at most `max` characters on a char boundary, adding `…`.
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Elements whose text is never article content.
const SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "nav", "header", "footer", "aside", "form", "svg", "iframe", "button", "template",
    "select", "option",
];

/// Very small "reader mode": pull the page title and the visible text of
/// `<main>`/`<article>` (or `<body>` as a fallback), skipping navigation,
/// scripts and other chrome. Block elements become line breaks so the LLM
/// sees paragraphs rather than one wall of text.
///
/// This is intentionally simple and dependency-free; it is good enough for
/// summarisation, which only needs the gist of a page.
pub fn extract_readable(html: &str) -> (String, String) {
    let doc = Html::parse_document(html);
    let title = Selector::parse("title")
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|t| collapse_ws(&t.text().collect::<String>()))
        .unwrap_or_default();

    let root = ["article", "main", "[role=main]", "body"]
        .iter()
        .filter_map(|sel| Selector::parse(sel).ok())
        .find_map(|sel| doc.select(&sel).next());

    let mut out = String::new();
    if let Some(root) = root {
        walk(root, &mut out);
    }
    // Normalise: trim every line, drop empties, cap blank-line runs.
    let text = out.lines().map(collapse_ws).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    (title, text)
}

fn walk(el: ElementRef<'_>, out: &mut String) {
    let name = el.value().name();
    if SKIP_TAGS.contains(&name) {
        return;
    }
    let block = matches!(
        name,
        "p" | "div"
            | "section"
            | "li"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "tr"
            | "br"
            | "pre"
            | "blockquote"
            | "article"
            | "main"
            | "dd"
            | "dt"
    );
    if block {
        out.push('\n');
    }
    for child in el.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t),
            Node::Element(_) => {
                if let Some(child_el) = ElementRef::wrap(child) {
                    walk(child_el, out);
                }
            }
            _ => {}
        }
    }
    if block {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_tags_decodes_entities() {
        assert_eq!(strip_tags("<strong>Rust</strong> &amp; <em>Go</em>"), "Rust & Go");
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate_chars("héllo", 3), "hé…");
        assert_eq!(truncate_chars("hi", 3), "hi");
    }

    #[test]
    fn readable_skips_chrome_and_keeps_paragraphs() {
        let html = r#"<html><head><title> My  Page </title><script>var x=1</script></head>
            <body><nav>Home | About</nav><article><h1>Heading</h1><p>First para.</p>
            <p>Second <b>bold</b> para.</p><script>evil()</script></article>
            <footer>© footer</footer></body></html>"#;
        let (title, text) = extract_readable(html);
        assert_eq!(title, "My Page");
        assert_eq!(text, "Heading\nFirst para.\nSecond bold para.");
    }
}
