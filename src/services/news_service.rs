use chrono::{DateTime, Utc};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const NEWS_ITEM_LIMIT: usize = 5;
pub const NEWS_FEED_TTL_SECONDS: u64 = 300;
const FEED_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsItem {
    pub title: String,
    pub author: String,
    pub url: String,
    pub published_date: String,
    pub published_at: Option<DateTime<Utc>>,
    pub content_html: String,
}

#[derive(Debug, thiserror::Error)]
pub enum NewsError {
    #[error("news feed request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("news feed returned HTTP {0}")]
    HttpStatus(reqwest::StatusCode),
    #[error("news feed XML is invalid: {0}")]
    Xml(#[from] roxmltree::Error),
    #[error("{0}")]
    Message(String),
}

#[derive(Clone)]
pub struct NewsCache {
    inner: Arc<RwLock<CachedNews>>,
    ttl: Duration,
}

#[derive(Default)]
struct CachedNews {
    loaded_at: Option<Instant>,
    items: Vec<NewsItem>,
}

impl NewsCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            inner: Arc::new(RwLock::new(CachedNews::default())),
            ttl,
        }
    }

    pub async fn get(
        &self,
        http: &reqwest::Client,
        feed_url: &str,
    ) -> Result<Vec<NewsItem>, NewsError> {
        self.get_with_loader(|| fetch_news_feed(http, feed_url))
            .await
    }

    async fn get_with_loader<F, Fut>(&self, loader: F) -> Result<Vec<NewsItem>, NewsError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<NewsItem>, NewsError>>,
    {
        let now = Instant::now();
        {
            let cached = self.inner.read().await;
            if cached.is_fresh(now, self.ttl) {
                return Ok(cached.items.clone());
            }
        }

        let stale = {
            let cached = self.inner.read().await;
            cached.loaded_at.map(|_| cached.items.clone())
        };

        match loader().await {
            Ok(items) => {
                let mut cached = self.inner.write().await;
                cached.loaded_at = Some(Instant::now());
                cached.items = items.clone();
                Ok(items)
            }
            Err(err) => {
                if let Some(items) = stale {
                    tracing::warn!("Failed to refresh news feed; using stale cache: {err}");
                    // Back off for one TTL so a failing upstream is not re-fetched
                    // (and each request stalled by the timeout) on every page view.
                    self.inner.write().await.loaded_at = Some(Instant::now());
                    Ok(items)
                } else {
                    Err(err)
                }
            }
        }
    }
}

impl CachedNews {
    fn is_fresh(&self, now: Instant, ttl: Duration) -> bool {
        self.loaded_at
            .map(|loaded_at| now.duration_since(loaded_at) < ttl)
            .unwrap_or(false)
    }
}

async fn fetch_news_feed(
    http: &reqwest::Client,
    feed_url: &str,
) -> Result<Vec<NewsItem>, NewsError> {
    let response = http
        .get(feed_url)
        .timeout(FEED_REQUEST_TIMEOUT)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        return Err(NewsError::HttpStatus(status));
    }

    let xml = response.text().await?;
    parse_news_feed(&xml)
}

pub(crate) fn parse_news_feed(xml: &str) -> Result<Vec<NewsItem>, NewsError> {
    let doc = roxmltree::Document::parse(xml)?;
    let mut items = Vec::new();

    for entry in doc
        .descendants()
        .filter(|node| node.is_element() && is_tag(*node, "entry"))
    {
        let title = child_text(entry, "title").unwrap_or_default();
        let url = entry_link(entry)
            .as_deref()
            .and_then(sanitize_news_url)
            .unwrap_or_default();
        if title.is_empty() || url.is_empty() {
            continue;
        }

        let published_at = child_text(entry, "published")
            .or_else(|| child_text(entry, "updated"))
            .as_deref()
            .and_then(parse_atom_date);
        let published_date = published_at
            .map(|date| date.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        let author = entry
            .children()
            .find(|node| node.is_element() && is_tag(*node, "author"))
            .and_then(|author| child_text(author, "name"))
            .unwrap_or_default();
        let content_html = child_text(entry, "content")
            .or_else(|| child_text(entry, "summary"))
            .map(|content| clean_phpbb_feed_content(&content, &url))
            .unwrap_or_default();

        items.push(NewsItem {
            title,
            author,
            url,
            published_date,
            published_at,
            content_html,
        });
    }

    items.sort_by(|a, b| {
        b.published_at
            .cmp(&a.published_at)
            .then_with(|| b.url.cmp(&a.url))
            .then_with(|| a.title.cmp(&b.title))
    });
    items.truncate(NEWS_ITEM_LIMIT);
    Ok(items)
}

fn is_tag(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.tag_name().name() == name
}

fn child_text(node: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    node.children()
        .find(|child| child.is_element() && is_tag(*child, name))
        .and_then(|child| child.text())
        .map(|text| text.trim().to_string())
}

fn entry_link(entry: roxmltree::Node<'_, '_>) -> Option<String> {
    entry
        .children()
        .filter(|node| node.is_element() && is_tag(*node, "link"))
        .find_map(|link| link.attribute("href").map(str::trim))
        .filter(|href| !href.is_empty())
        .map(str::to_string)
        .or_else(|| child_text(entry, "id"))
}

fn parse_atom_date(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.trim())
        .ok()
        .map(|date| date.with_timezone(&Utc))
}

fn clean_phpbb_feed_content(raw: &str, base_url: &str) -> String {
    let without_separator = strip_trailing_hr(raw.trim());
    let without_statistics = strip_trailing_statistics(without_separator).trim();
    sanitize_news_html(without_statistics, base_url)
}

fn sanitize_news_url(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    match parsed.scheme() {
        "http" | "https" => Some(parsed.to_string()),
        _ => None,
    }
}

fn sanitize_resolved_url(base: Option<&reqwest::Url>, value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed.starts_with('#') {
        return Some(trimmed.to_string());
    }
    let parsed = match reqwest::Url::parse(trimmed) {
        Ok(url) => url,
        Err(_) => base?.join(trimmed).ok()?,
    };
    match parsed.scheme() {
        "http" | "https" => Some(parsed.to_string()),
        _ => None,
    }
}

// `&` is left alone: the values come from HTML, so entities are already encoded.
fn escape_html_attr(value: &str) -> String {
    value
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn is_drop_content_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "iframe" | "object" | "embed" | "svg" | "math" | "noscript" | "template"
    )
}

fn is_allowed_news_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "br"
            | "b"
            | "strong"
            | "i"
            | "em"
            | "u"
            | "s"
            | "del"
            | "ins"
            | "code"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "a"
            | "img"
            | "span"
            | "div"
            | "hr"
            | "sub"
            | "sup"
            | "small"
    )
}

fn is_void_tag(tag: &str) -> bool {
    matches!(tag, "br" | "hr" | "img")
}

fn parse_html_attributes(raw: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }
        let name = raw[name_start..i].to_ascii_lowercase();

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = raw[val_start..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
                val
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                raw[val_start..i].to_string()
            }
        } else {
            String::new()
        };

        attrs.push((name, value));
    }

    attrs
}

fn sanitize_news_html(html: &str, base_url: &str) -> String {
    let base = reqwest::Url::parse(base_url).ok();
    let mut output = String::with_capacity(html.len());
    let mut drop_stack: Vec<String> = Vec::new();
    let mut remaining = html;

    while let Some(lt) = remaining.find('<') {
        if drop_stack.is_empty() {
            let text = &remaining[..lt];
            for ch in text.chars() {
                match ch {
                    '>' => output.push_str("&gt;"),
                    _ => output.push(ch),
                }
            }
        }

        let after_lt = &remaining[lt..];
        if after_lt.starts_with("<!--") {
            if let Some(end) = after_lt[4..].find("-->") {
                remaining = &after_lt[4 + end + 3..];
                continue;
            }
            // Browsers treat an unterminated comment as running to the end.
            remaining = "";
            break;
        }

        // A `<` that does not start a tag is plain text, e.g. "1 < 2".
        if !after_lt[1..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?')) {
            if drop_stack.is_empty() {
                output.push_str("&lt;");
            }
            remaining = &after_lt[1..];
            continue;
        }

        let Some(gt) = after_lt.find('>') else {
            if drop_stack.is_empty() {
                output.push_str("&lt;");
                output.push_str(&after_lt[1..].replace('<', "&lt;").replace('>', "&gt;"));
            }
            break;
        };

        let inner = after_lt[1..gt].trim();
        remaining = &after_lt[gt + 1..];

        if inner.is_empty() {
            continue;
        }

        let (is_closing, tag_body) = if let Some(rest) = inner.strip_prefix('/') {
            (true, rest.trim())
        } else {
            (false, inner)
        };

        let self_closing = !is_closing && tag_body.ends_with('/');
        let tag_body = tag_body.strip_suffix('/').unwrap_or(tag_body).trim();
        let name_end = tag_body
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(tag_body.len());
        let tag_name = tag_body[..name_end].to_ascii_lowercase();

        if tag_name.is_empty() || !tag_name.chars().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }

        if is_drop_content_tag(&tag_name) {
            if is_closing {
                if let Some(pos) = drop_stack.iter().rposition(|open| open == &tag_name) {
                    drop_stack.truncate(pos);
                }
            } else if matches!(tag_name.as_str(), "script" | "style") {
                // Raw text: a `<` inside is not markup, so skip to the end tag.
                let close = format!("</{tag_name}");
                let end = remaining.to_ascii_lowercase().find(&close);
                remaining = end.map_or("", |end| &remaining[end..]);
            } else if !self_closing {
                drop_stack.push(tag_name);
            }
            continue;
        }

        if !drop_stack.is_empty() || !is_allowed_news_tag(&tag_name) {
            continue;
        }

        if is_closing {
            if !is_void_tag(&tag_name) {
                output.push_str(&format!("</{tag_name}>"));
            }
            continue;
        }

        let attr_str = &tag_body[name_end..];
        let attrs = parse_html_attributes(attr_str);

        output.push('<');
        output.push_str(&tag_name);
        match tag_name.as_str() {
            "a" => {
                if let Some((_, href)) = attrs.iter().find(|(k, _)| k == "href") {
                    if let Some(safe) = sanitize_resolved_url(base.as_ref(), href) {
                        output.push_str(&format!(" href=\"{}\"", escape_html_attr(&safe)));
                    }
                }
                if let Some((_, title)) = attrs.iter().find(|(k, _)| k == "title") {
                    output.push_str(&format!(" title=\"{}\"", escape_html_attr(title)));
                }
                output.push_str(" rel=\"noopener noreferrer\"");
            }
            "img" => {
                if let Some((_, src)) = attrs.iter().find(|(k, _)| k == "src") {
                    if let Some(safe) = sanitize_resolved_url(base.as_ref(), src) {
                        output.push_str(&format!(" src=\"{}\"", escape_html_attr(&safe)));
                    }
                }
                if let Some((_, alt)) = attrs.iter().find(|(k, _)| k == "alt") {
                    output.push_str(&format!(" alt=\"{}\"", escape_html_attr(alt)));
                }
                if let Some((_, title)) = attrs.iter().find(|(k, _)| k == "title") {
                    output.push_str(&format!(" title=\"{}\"", escape_html_attr(title)));
                }
            }
            _ => {}
        }
        if self_closing && is_void_tag(&tag_name) {
            output.push_str(" />");
        } else {
            output.push('>');
        }
    }

    if drop_stack.is_empty() {
        for ch in remaining.chars() {
            match ch {
                '>' => output.push_str("&gt;"),
                _ => output.push(ch),
            }
        }
    }

    output
}

fn strip_trailing_hr(value: &str) -> &str {
    for suffix in ["<hr />", "<hr/>", "<hr>"] {
        if let Some(stripped) = strip_suffix_ignore_ascii_case(value, suffix) {
            return stripped.trim_end();
        }
    }
    value
}

fn strip_trailing_statistics(value: &str) -> &str {
    let lower = value.to_ascii_lowercase();
    if !lower.ends_with("</p>") {
        return value;
    }

    let Some(start) = lower.rfind("<p>") else {
        return value;
    };
    let paragraph = value[start..].trim_start();
    if paragraph
        .get(3..)
        .is_some_and(|text| text.trim_start().starts_with("Statistics:"))
    {
        value[..start].trim_end()
    } else {
        value
    }
}

fn strip_suffix_ignore_ascii_case<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    let start = value.len().checked_sub(suffix.len())?;
    // `get` returns None when `start` falls inside a multi-byte character,
    // instead of panicking on the slice.
    let tail = value.get(start..)?;
    tail.eq_ignore_ascii_case(suffix).then_some(&value[..start])
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_item(title: &str) -> NewsItem {
        NewsItem {
            title: title.to_string(),
            author: "Alice".to_string(),
            url: format!("https://forum.example/viewtopic.php?t={title}"),
            published_date: "2026-01-01".to_string(),
            published_at: Some(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()),
            content_html: "<p>Hello</p>".to_string(),
        }
    }

    #[test]
    fn parses_atom_news_entries_and_limits_to_five() {
        let mut entries = String::new();
        for day in 1..=6 {
            entries.push_str(&format!(
                r#"
                <entry>
                    <author><name><![CDATA[Author {day}]]></name></author>
                    <published>2026-05-{day:02}T12:00:00+00:00</published>
                    <updated>2026-05-{day:02}T12:30:00+00:00</updated>
                    <id>https://forum.example/viewtopic.php?p={day}#p{day}</id>
                    <link href="https://forum.example/viewtopic.php?p={day}#p{day}" />
                    <title type="html"><![CDATA[News {day}]]></title>
                    <content type="html"><![CDATA[
                        <p>Body {day}</p><a href="/viewtopic.php?t={day}">Thread</a><p>Statistics: Posted by Author</p><hr />
                    ]]></content>
                </entry>
                "#
            ));
        }
        let xml = format!(r#"<feed xmlns="http://www.w3.org/2005/Atom">{entries}</feed>"#);

        let items = parse_news_feed(&xml).unwrap();

        assert_eq!(items.len(), 5);
        assert_eq!(items[0].title, "News 6");
        assert_eq!(items[0].author, "Author 6");
        assert_eq!(items[0].published_date, "2026-05-06");
        assert_eq!(items[0].url, "https://forum.example/viewtopic.php?p=6#p6");
        assert_eq!(
            items[0].content_html,
            r#"<p>Body 6</p><a href="https://forum.example/viewtopic.php?t=6" rel="noopener noreferrer">Thread</a>"#
        );
        assert_eq!(items[4].title, "News 2");
    }

    #[test]
    fn sanitizes_dangerous_html_and_urls_in_news_feed() {
        let xml = r#"
            <feed xmlns="http://www.w3.org/2005/Atom">
                <entry>
                    <author><name>Alice</name></author>
                    <updated>2026-03-04T05:06:07+00:00</updated>
                    <link href="https://forum.example/viewtopic.php?p=1#p1" />
                    <title>XSS check</title>
                    <content><![CDATA[<p onclick="alert(1)">Hi</p><script>alert(1)</script><style>body{display:none}</style><a href="javascript:alert(1)">bad</a><img src="/a.png" onerror="alert(1)" alt="pic">]]></content>
                </entry>
                <entry>
                    <author><name>Bob</name></author>
                    <updated>2026-03-04T05:06:08+00:00</updated>
                    <link href="javascript:alert(1)" />
                    <title>Bad link</title>
                    <content><![CDATA[<p>Ignored</p>]]></content>
                </entry>
            </feed>
        "#;

        let items = parse_news_feed(xml).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].content_html,
            r#"<p>Hi</p><a rel="noopener noreferrer">bad</a><img src="https://forum.example/a.png" alt="pic">"#
        );
    }

    #[test]
    fn sanitizer_preserves_entities_and_surrounding_text() {
        let clean = |html| sanitize_news_html(html, "https://forum.example/");
        assert_eq!(
            clean(r#"<a href="/v.php?f=1&amp;t=2" title="A &amp; B">x</a>"#),
            r#"<a href="https://forum.example/v.php?f=1&amp;t=2" title="A &amp; B" rel="noopener noreferrer">x</a>"#
        );
        assert_eq!(clean("<p>1 < 2 and 3 > 2</p>"), "<p>1 &lt; 2 and 3 &gt; 2</p>");
        assert_eq!(clean("<script>if(a<b)x()</script><p>after</p>"), "<p>after</p>");
        assert_eq!(clean("<p>a</p><!-- open <p>b</p>"), "<p>a</p>");
        assert_eq!(
            clean(r#"<a href="&#106;avascript:alert(1)">x</a>"#),
            r#"<a href="https://forum.example/&#106;avascript:alert(1)" rel="noopener noreferrer">x</a>"#
        );
    }

    #[test]
    fn falls_back_to_updated_when_published_is_missing() {
        let xml = r#"
            <feed xmlns="http://www.w3.org/2005/Atom">
                <entry>
                    <author><name>Alice</name></author>
                    <updated>2026-03-04T05:06:07+00:00</updated>
                    <link href="https://forum.example/viewtopic.php?p=1#p1" />
                    <title>Updated only</title>
                    <content><![CDATA[<p>Body</p>]]></content>
                </entry>
            </feed>
        "#;

        let items = parse_news_feed(xml).unwrap();

        assert_eq!(items[0].published_date, "2026-03-04");
    }

    #[tokio::test]
    async fn cache_returns_fresh_items_without_refreshing() {
        let cache = NewsCache::new(Duration::from_secs(60));
        let calls = AtomicUsize::new(0);

        let first = cache
            .get_with_loader(|| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![sample_item("first")])
            })
            .await
            .unwrap();
        let second = cache
            .get_with_loader(|| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![sample_item("second")])
            })
            .await
            .unwrap();

        assert_eq!(first[0].title, "first");
        assert_eq!(second[0].title, "first");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cache_serves_stale_items_when_refresh_fails() {
        let cache = NewsCache::new(Duration::ZERO);
        cache
            .get_with_loader(|| async { Ok(vec![sample_item("stale")]) })
            .await
            .unwrap();

        let items = cache
            .get_with_loader(|| async { Err(NewsError::Message("refresh failed".into())) })
            .await
            .unwrap();

        assert_eq!(items[0].title, "stale");
    }

    #[tokio::test]
    async fn cache_backs_off_after_failed_refresh() {
        let cache = NewsCache::new(Duration::from_secs(60));
        cache
            .get_with_loader(|| async { Ok(vec![sample_item("stale")]) })
            .await
            .unwrap();
        // Force the entry to look expired so the next call tries to refresh.
        cache.inner.write().await.loaded_at = Some(Instant::now() - Duration::from_secs(120));

        let calls = AtomicUsize::new(0);
        let first = cache
            .get_with_loader(|| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(NewsError::Message("refresh failed".into()))
            })
            .await
            .unwrap();
        let second = cache
            .get_with_loader(|| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(NewsError::Message("refresh failed".into()))
            })
            .await
            .unwrap();

        assert_eq!(first[0].title, "stale");
        assert_eq!(second[0].title, "stale");
        // Only the first call reaches the loader; the second is within the back-off.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn strips_trailing_hr_after_multibyte_text_without_panicking() {
        assert_eq!(strip_trailing_hr("€€"), "€€");
        assert_eq!(strip_trailing_hr("Preis: 5€<hr />"), "Preis: 5€");
        assert_eq!(
            clean_phpbb_feed_content("日本語のニュース", "https://forum.example/"),
            "日本語のニュース"
        );
    }

    #[tokio::test]
    async fn cache_returns_error_without_stale_items() {
        let cache = NewsCache::new(Duration::ZERO);

        let err = cache
            .get_with_loader(|| async { Err(NewsError::Message("no feed".into())) })
            .await
            .unwrap_err();

        assert_eq!(err.to_string(), "no feed");
    }
}
