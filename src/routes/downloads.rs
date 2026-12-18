use askama::Template;
use axum::{
    extract::{Path, Request, State},
    http::{header, HeaderValue},
    response::{Html, IntoResponse, Response},
    routing::get,
    Router,
};
use std::collections::{HashMap, HashSet};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::auth::middleware::{AuthenticatedUser, CurrentUser, RequireAuth};
use crate::config::SiteConfig;
use crate::error::AppError;
use crate::services::{archive_service, database_export_service};
use crate::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/downloads", get(downloads_page))
        .route("/bios/{system}", get(download_bios_dat))
        .route("/datfile/{system}", get(download_dat))
        .route("/datfile/{system}/{features}", get(download_dat_variant))
        .route("/cues/{system}", get(download_cue))
        .route("/sbi/{system}", get(download_sbi))
        .route("/extras/{system}", get(download_extras))
        .route("/decrypted/{system}", get(download_decrypted))
        .route("/downloads/database", get(download_database))
        .route("/downloads/pack", get(download_pack))
}

#[derive(Template)]
#[template(path = "downloads.html")]
struct DownloadsTemplate {
    current_user: Option<AuthenticatedUser>,
    can_download_database: bool,
    database_export: Option<DatabaseDownload>,
    download_pack_version: Option<String>,
    systems: Vec<SystemDownload>,
    bios_systems: Vec<BiosDownload>,
}
impl SiteConfig for DownloadsTemplate {}

struct SystemDownload {
    code: String,
    name: String,
    has_dat: bool,
    has_cue: bool,
    has_sbi: bool,
    has_extras: bool,
    has_decrypted: bool,
    version: Option<String>,
}

struct BiosDownload {
    name: String,
    href: String,
    version: String,
}

struct DatabaseDownload {
    date: String,
    datetime: String,
}

pub(crate) struct BiosDownloadSpec {
    code: &'static str,
    fallback_name: &'static str,
    pub(crate) path: &'static str,
}

pub(crate) const BIOS_DOWNLOADS: &[BiosDownloadSpec] = &[
    BiosDownloadSpec {
        code: "XBOX",
        fallback_name: "Microsoft Xbox",
        path: "static/bios/Microsoft - Xbox - BIOS Images (9) (2026-06-16).dat",
    },
    BiosDownloadSpec {
        code: "GC",
        fallback_name: "Nintendo GameCube",
        path: "static/bios/Nintendo - GameCube - BIOS Images (17) (2026-06-16).dat",
    },
    BiosDownloadSpec {
        code: "PSX",
        fallback_name: "Sony PlayStation",
        path: "static/bios/Sony - PlayStation - BIOS Images (24) (2026-06-16).dat",
    },
    BiosDownloadSpec {
        code: "PS2",
        fallback_name: "Sony PlayStation 2",
        path: "static/bios/Sony - PlayStation 2 - BIOS Datfile (180) (2026-11-27).dat",
    },
];

fn bios_version_from_path(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    stem.rfind('(')
        .and_then(|i| stem[i + 1..].strip_suffix(')'))
        .unwrap_or(&stem)
        .to_string()
}

fn bios_downloads(system_names: &HashMap<String, String>) -> Vec<BiosDownload> {
    BIOS_DOWNLOADS
        .iter()
        .map(|spec| BiosDownload {
            name: system_names
                .get(spec.code)
                .cloned()
                .unwrap_or_else(|| spec.fallback_name.to_string()),
            href: format!("/bios/{}", spec.code),
            version: bios_version_from_path(spec.path),
        })
        .collect()
}

async fn download_bios_dat(Path(system): Path<String>, request: Request) -> Response {
    let system = normalize_archive_system_code(&system);
    let Some(spec) = BIOS_DOWNLOADS.iter().find(|s| s.code == system) else {
        return AppError::NotFound.into_response();
    };
    let filename = std::path::Path::new(spec.path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut response = ServeFile::new(spec.path)
        .oneshot(request)
        .await
        .expect("ServeFile is infallible")
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", filename))
            .expect("validated bios filename is a valid header value"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    response
}

async fn downloads_page(State(state): State<AppState>, user: CurrentUser) -> Html<String> {
    let authenticated = user.is_logged_in();
    let media_types: Vec<MediaTypeRow> =
        sqlx::query_as("SELECT code, rom_extension, has_ss FROM media_types")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    let cd_media_codes: HashSet<String> = media_types
        .iter()
        .filter(|mt| crate::db::models::is_cd_rom_extension(&mt.rom_extension))
        .map(|mt| mt.code.clone())
        .collect();
    let ss_media_codes: HashSet<String> = media_types
        .iter()
        .filter(|mt| mt.has_ss)
        .map(|mt| mt.code.clone())
        .collect();

    let rows: Vec<SystemDownloadRow> = sqlx::query_as(
        "SELECT s.code, s.manufacturer, s.name, s.has_sbi, s.has_extras, s.has_dec_iso, s.media_types
         FROM systems s
         WHERE EXISTS (SELECT 1 FROM discs d WHERE d.system_code = s.code)
         ORDER BY LOWER(CONCAT_WS(' ', NULLIF(s.manufacturer, ''), s.name))",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();

    let system_names: HashMap<String, String> = rows
        .iter()
        .map(|r| {
            (
                r.code.clone(),
                crate::db::models::build_system_name(&r.manufacturer, &r.name),
            )
        })
        .collect();

    let mut systems: Vec<SystemDownload> = Vec::with_capacity(rows.len());
    for r in &rows {
        systems.push(SystemDownload {
            name: system_names.get(&r.code).cloned().unwrap_or_else(|| {
                crate::db::models::build_system_name(&r.manufacturer, &r.name)
            }),
            version: state.archive_versions_cache.get(&r.code).await,
            code: r.code.clone(),
            has_dat: true,
            has_cue: r
                .media_types
                .iter()
                .any(|code| cd_media_codes.contains(code)),
            has_sbi: r.has_sbi
                && r.media_types
                    .iter()
                    .any(|code| cd_media_codes.contains(code)),
            has_extras: r.media_types.iter().any(|code| {
                (r.has_extras && cd_media_codes.contains(code))
                    || ss_media_codes.contains(code)
            }),
            has_decrypted: r.has_dec_iso,
        });
    }

    Html(
        DownloadsTemplate {
            current_user: user.user().cloned(),
            can_download_database: authenticated,
            database_export: database_export_download(),
            download_pack_version: archive_service::download_pack_version(),
            systems,
            bios_systems: bios_downloads(&system_names),
        }
        .render()
        .unwrap(),
    )
}

fn database_export_download() -> Option<DatabaseDownload> {
    database_export_service::latest_export().map(|export| DatabaseDownload {
        date: export
            .created_at
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string(),
        datetime: export.created_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
    })
}

#[derive(sqlx::FromRow)]
struct SystemDownloadRow {
    code: String,
    manufacturer: String,
    name: String,
    has_sbi: bool,
    has_extras: bool,
    has_dec_iso: bool,
    media_types: Vec<String>,
}

#[derive(sqlx::FromRow)]
struct MediaTypeRow {
    code: String,
    rom_extension: String,
    has_ss: bool,
}

fn normalize_archive_system_code(system: &str) -> String {
    system.trim().to_ascii_uppercase()
}

fn dat_archive_type_for_features(features: &str) -> bool {
    matches!(
        features.trim().to_ascii_lowercase().as_str(),
        "serial" | "version" | "serial,version" | "version,serial"
    )
}

async fn serve_archive(state: &AppState, system: &str, archive_type: &str) -> Response {
    let system = normalize_archive_system_code(system);
    match archive_service::get_cached_archive(&state.pool, &system, archive_type).await {
        Ok(result) => archive_response(result),
        Err(e) => e.into_response(),
    }
}

fn archive_response(result: archive_service::ArchiveResult) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", result.filename),
            ),
        ],
        result.data,
    )
        .into_response()
}

async fn download_dat(State(state): State<AppState>, Path(system): Path<String>) -> Response {
    serve_archive(&state, &system, "dat").await
}

// Legacy routes: /datfile/{system}/serial, /datfile/{system}/version, /datfile/{system}/serial,version
async fn download_dat_variant(
    State(state): State<AppState>,
    Path((system, features)): Path<(String, String)>,
) -> Response {
    if dat_archive_type_for_features(&features) {
        serve_archive(&state, &system, "dat").await
    } else {
        AppError::NotFound.into_response()
    }
}

async fn download_cue(State(state): State<AppState>, Path(system): Path<String>) -> Response {
    serve_archive(&state, &system, "cue").await
}

async fn download_sbi(State(state): State<AppState>, Path(system): Path<String>) -> Response {
    serve_archive(&state, &system, "sbi").await
}

async fn download_extras(State(state): State<AppState>, Path(system): Path<String>) -> Response {
    serve_archive(&state, &system, "extras").await
}

async fn download_decrypted(State(state): State<AppState>, Path(system): Path<String>) -> Response {
    serve_archive(&state, &system, "decrypted").await
}

async fn download_database(_user: RequireAuth, request: Request) -> Response {
    let Some(export) = database_export_service::latest_export() else {
        return AppError::NotFound.into_response();
    };

    serve_database_export(export, request).await
}

async fn download_pack(_user: RequireAuth, request: Request) -> Response {
    let path = match archive_service::cached_download_pack_path() {
        Ok(path) => path,
        Err(e) => return e.into_response(),
    };
    let Some(filename) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| HeaderValue::from_str(&format!("attachment; filename=\"{n}\"")).ok())
    else {
        return AppError::NotFound.into_response();
    };

    // ServeFile opens the file asynchronously and streams it in chunks.
    let mut response = ServeFile::new(path)
        .oneshot(request)
        .await
        .expect("ServeFile is infallible")
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    response
        .headers_mut()
        .insert(header::CONTENT_DISPOSITION, filename);
    response
}

async fn serve_database_export(
    export: database_export_service::DatabaseExportInfo,
    request: Request,
) -> Response {
    let mut response = ServeFile::new(export.path)
        .oneshot(request)
        .await
        .expect("ServeFile is infallible")
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zstd"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", export.filename))
            .expect("validated export filename is a valid header value"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::UserRole;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt;

    fn test_system_names() -> HashMap<String, String> {
        [
            ("XBOX", "Microsoft Xbox"),
            ("GC", "Nintendo GameCube"),
            ("PSX", "Sony PlayStation"),
            ("PS2", "Sony PlayStation 2"),
        ]
        .into_iter()
        .map(|(code, name)| (code.to_string(), name.to_string()))
        .collect()
    }

    fn template(authenticated: bool) -> DownloadsTemplate {
        let system_names = test_system_names();

        DownloadsTemplate {
            current_user: authenticated.then(|| AuthenticatedUser {
                id: 1,
                username: "tester".to_string(),
                role: UserRole::User,
                csrf_token: "test-csrf-token".to_string(),
                avatar_url: None,
                draft_count: 0,
            }),
            can_download_database: authenticated,
            database_export: Some(DatabaseDownload {
                date: "2026-07-03 19:25:58 UTC".to_string(),
                datetime: "2026-07-03T19:25:58Z".to_string(),
            }),
            download_pack_version: Some("2026-07-03".to_string()),
            systems: vec![
                SystemDownload {
                    code: "PS3".to_string(),
                    name: "Sony - PlayStation 3".to_string(),
                    has_dat: true,
                    has_cue: false,
                    has_sbi: false,
                    has_extras: true,
                    has_decrypted: true,
                    version: Some("2026-10-14 09:30:00".to_string()),
                },
                SystemDownload {
                    code: "PC".to_string(),
                    name: "IBM - PC compatible".to_string(),
                    has_dat: true,
                    has_cue: true,
                    has_sbi: false,
                    has_extras: false,
                    has_decrypted: false,
                    version: None,
                },
            ],
            bios_systems: bios_downloads(&system_names),
        }
    }

    fn test_state() -> AppState {
        let database_url = "postgres://postgres:postgres@localhost/postgres".to_string();

        AppState {
            pool: sqlx::postgres::PgPoolOptions::new()
                .connect_lazy(&database_url)
                .unwrap(),
            config: Arc::new(crate::config::Config {
                site_name: "localhost".to_string(),
                database_url,
                site_url: "http://localhost".to_string(),
                base_url: "http://localhost".to_string(),
                wiki_url: "#".to_string(),
                forum_url: "#".to_string(),
                news_feed_url: "#".to_string(),
                asset_version: "dev".to_string(),
                port: 0,
                oidc_provider_url: "#".to_string(),
                oidc_client_id: "test".to_string(),
                oidc_client_secret: "test".to_string(),
            }),
            http: reqwest::Client::new(),
            edition_suggestions: crate::services::disc_service::EditionSuggestionsCache::new(
                Duration::from_secs(60),
            ),
            news_cache: crate::services::news_service::NewsCache::new(Duration::from_secs(
                crate::services::news_service::NEWS_FEED_TTL_SECONDS,
            )),
            homepage_cache: crate::routes::main_page::HomepageCache::new(Duration::from_secs(60)),
            statistics_cache: crate::routes::statistics::StatisticsCache::new(std::time::Duration::from_secs(60)),
            discs_cache: crate::routes::discs::DiscsCache::new(
                Duration::from_secs(60),
                Duration::from_secs(60),
                Duration::from_secs(60),
            ),
            archive_versions_cache:
                crate::services::archive_service::ArchiveVersionsCache::new(),
            transliteration: Arc::new(
                crate::transliteration::TransliterationRegistry::new().unwrap(),
            ),
            draft_count_cache: crate::auth::middleware::DraftCountCache::new(
                Duration::from_secs(60),
            ),
        }
    }

    #[test]
    fn downloads_page_hides_database_section_from_guests() {
        let html = template(false).render().unwrap();

        assert!(!html.contains(r#"/keys/PS3"#));
        assert!(!html.contains(r#"href="/downloads/database""#));
        assert!(!html.contains(">Database</h4>"));
        assert!(html.contains(r#"/datfile/PS3"#));
        assert!(html.contains(r#"/cues/PC"#));
    }

    #[test]
    fn downloads_page_shows_archive_versions() {
        let html = template(false).render().unwrap();

        assert!(html.contains(r#"<time datetime="2026-10-14 09:30:00">2026-10-14 09:30:00</time>"#));
        assert!(html.contains("<th>Version</th>"));
    }

    #[test]
    fn downloads_page_shows_database_section_to_authenticated_users() {
        let html = template(true).render().unwrap();

        assert!(html.contains(r#"href="/downloads/database""#));
        assert!(html
            .contains(r#"<time datetime="2026-07-03T19:25:58Z">2026-07-03 19:25:58 UTC</time>"#));
        assert!(html.contains(">SQLite</a>"));
        assert!(!html.contains("unzstd"));
    }

    #[tokio::test]
    async fn database_download_rejects_guests() {
        let response = routes()
            .with_state(test_state())
            .oneshot(
                Request::builder()
                    .uri("/downloads/database")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn pack_download_rejects_guests() {
        let response = routes()
            .with_state(test_state())
            .oneshot(
                Request::builder()
                    .uri("/downloads/pack")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn database_download_streams_private_attachment() {
        let directory =
            std::env::temp_dir().join(format!("database-download-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let filename = "redump-discs-20260703T070000Z.sqlite.zst";
        let path = directory.join(filename);
        std::fs::write(&path, b"compressed database").unwrap();

        let response = serve_database_export(
            database_export_service::DatabaseExportInfo {
                path,
                filename: filename.to_string(),
                created_at: "2026-07-03T07:00:00Z".parse().unwrap(),
                size: 19,
            },
            Request::builder().body(Body::empty()).unwrap(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/zstd");
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            format!("attachment; filename=\"{filename}\"")
        );
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&body[..], b"compressed database");

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn bios_download_serves_file_with_attachment_headers() {
        let response = routes()
            .with_state(test_state())
            .oneshot(
                Request::builder()
                    .uri("/bios/PSX")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert!(
            response.headers()[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("attachment; filename=\"Sony - PlayStation - BIOS Images")
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
    }

    #[tokio::test]
    async fn bios_download_returns_not_found_for_unknown_code() {
        let response = routes()
            .with_state(test_state())
            .oneshot(
                Request::builder()
                    .uri("/bios/UNKNOWN")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn downloads_page_shows_bios_dat_links() {
        let html = template(false).render().unwrap();

        assert!(html.contains(">BIOS<"));
        assert!(html.contains("Microsoft Xbox"));
        assert!(html.contains(r#"/bios/XBOX"#));
        assert!(html.contains("Nintendo GameCube"));
        assert!(html.contains(r#"/bios/GC"#));
        assert!(html.contains("Sony PlayStation"));
        assert!(html.contains(r#"/bios/PSX"#));
        assert!(html.contains("Sony PlayStation 2"));
        assert!(html.contains(r#"/bios/PS2"#));
    }

    #[test]
    fn archive_download_system_path_is_case_insensitive() {
        assert_eq!(normalize_archive_system_code("ps3"), "PS3");
        assert_eq!(normalize_archive_system_code("Pc-98"), "PC-98");
    }

    #[test]
    fn dat_feature_aliases_redirect_to_dat() {
        for features in ["serial", "version", "serial,version", "version,serial", "Serial,Version"] {
            assert!(dat_archive_type_for_features(features));
        }
    }

    #[test]
    fn invalid_dat_feature_aliases_are_rejected() {
        assert!(!dat_archive_type_for_features("serials"));
        assert!(!dat_archive_type_for_features("serial/version"));
        assert!(!dat_archive_type_for_features("serial,version,extra"));
    }

    #[tokio::test]
    async fn dat_variant_route_rejects_unknown_features() {
        let app = routes().with_state(test_state());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/datfile/PS3/serials")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
