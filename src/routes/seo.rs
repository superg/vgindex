//! Discovery files for search engines and AI crawlers.

use crate::error::{AppError, AppResult};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::header,
    response::IntoResponse,
    routing::get,
    Router,
};

/// Stays well under the 50,000 URL limit of the sitemap protocol.
const DISCS_PER_SITEMAP: i64 = 10_000;
const STATIC_PAGES: [&str; 4] = ["/", "/discs", "/downloads", "/about"];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/sitemap.xml", get(sitemap_index))
        .route("/sitemaps/{page}", get(sitemap_page))
        .route("/llms.txt", get(llms_txt))
}

fn xml(body: String) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        body,
    )
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_index(base_url: &str, disc_count: i64) -> String {
    let base = escape_xml(base_url);
    let pages = (disc_count + DISCS_PER_SITEMAP - 1) / DISCS_PER_SITEMAP;
    let entries: String = (0..=pages)
        .map(|page| format!("<sitemap><loc>{base}/sitemaps/{page}</loc></sitemap>"))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">{entries}</sitemapindex>"
    )
}

fn render_urlset(base_url: &str, paths: impl Iterator<Item = String>) -> String {
    let base = escape_xml(base_url);
    let entries: String = paths
        .map(|path| format!("<url><loc>{base}{path}</loc></url>"))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">{entries}</urlset>"
    )
}

async fn sitemap_index(State(state): State<AppState>) -> AppResult<impl IntoResponse> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM discs WHERE status <> 'Disabled'")
        .fetch_one(&state.pool)
        .await?;
    Ok(xml(render_index(&state.config.base_url, count)))
}

/// Page 0 lists the fixed pages; pages 1 and up list public discs.
async fn sitemap_page(
    State(state): State<AppState>,
    Path(page): Path<String>,
) -> AppResult<impl IntoResponse> {
    let page: u32 = page.parse().map_err(|_| AppError::NotFound)?;
    let base = &state.config.base_url;
    if page == 0 {
        let paths = STATIC_PAGES.iter().map(|path| path.to_string());
        return Ok(xml(render_urlset(base, paths)));
    }

    let ids: Vec<i32> = sqlx::query_scalar(
        "SELECT id FROM discs WHERE status <> 'Disabled' ORDER BY id LIMIT $1 OFFSET $2",
    )
    .bind(DISCS_PER_SITEMAP)
    .bind(i64::from(page - 1) * DISCS_PER_SITEMAP)
    .fetch_all(&state.pool)
    .await?;
    if ids.is_empty() {
        return Err(AppError::NotFound);
    }
    let paths = ids.into_iter().map(|id| format!("/disc/{id}"));
    Ok(xml(render_urlset(base, paths)))
}

fn render_llms_txt(site_name: &str, base_url: &str, wiki_url: &str) -> String {
    format!(
        "# {site_name}

> A disc preservation database: verified checksums, serials and metadata for video games and other software released on optical discs. It stores metadata only and offers no game downloads.

## Pages

- [Disc database]({base_url}/discs): every dumped disc, filterable by system, region and language
- Disc records: one disc per page at {base_url}/disc/{{id}}, with file sizes, CRC32, MD5 and SHA-1
- [Downloads]({base_url}/downloads): DAT files, cuesheets and SBI files per system
- [About]({base_url}/about): what the project is and how to contribute

## More

- [Wiki]({wiki_url}): dumping guides and supported drives
- [Sitemap]({base_url}/sitemap.xml): all public pages
- [Recent dumps (RSS)]({base_url}/rss/recent-dumps)
"
    )
}

async fn llms_txt(State(state): State<AppState>) -> impl IntoResponse {
    let config = &state.config;
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        render_llms_txt(&config.site_name, &config.base_url, &config.wiki_url),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sitemap_index_covers_fixed_pages_and_every_disc_chunk() {
        for (discs, pages) in [(0, 1), (1, 2), (10_000, 2), (10_001, 3)] {
            let index = render_index("https://example.test", discs);
            assert_eq!(index.matches("<sitemap>").count(), pages, "{discs}");
        }
    }

    #[test]
    fn urlset_escapes_the_base_url() {
        let out = render_urlset("https://a.test/?x&y", ["/about".to_string()].into_iter());
        assert!(out.contains("<loc>https://a.test/?x&amp;y/about</loc>"));
    }
}
