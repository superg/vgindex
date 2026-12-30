#![allow(dead_code)]

mod auth;
mod config;
mod db;
mod error;
mod filters;
mod hex_case;
mod routes;
mod services;
mod transliteration;

use axum::{middleware, Router};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::config::Config;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub http: reqwest::Client,
    pub edition_suggestions: services::disc_service::EditionSuggestionsCache,
    pub news_cache: services::news_service::NewsCache,
    pub homepage_cache: routes::main_page::HomepageCache,
    pub discs_cache: routes::discs::DiscsCache,
    pub statistics_cache: routes::statistics::StatisticsCache,
    pub archive_versions_cache: services::archive_service::ArchiveVersionsCache,
    pub transliteration: Arc<transliteration::TransliterationRegistry>,
    pub draft_count_cache: auth::middleware::DraftCountCache,
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "vgindex=debug,tower_http=debug".into()),
        )
        .init();

    let config = Config::from_env();
    config::init_site_config(&config);
    let pool = db::create_pool(&config.database_url)
        .await
        .expect("Failed to connect to database");

    db::run_migrations(&pool)
        .await
        .expect("Failed to run migrations");

    std::fs::create_dir_all(config::DATA_DIR).ok();

    let transliteration = Arc::new(
        transliteration::TransliterationRegistry::new()
            .expect("Failed to initialize transliteration registry"),
    );

    let archive_metadata =
        services::archive_service::ArchiveMetadata::from_site_url(&config.site_url);

    let archive_versions_cache = services::archive_service::ArchiveVersionsCache::new();
    archive_versions_cache
        .replace_all(services::archive_service::archive_versions())
        .await;

    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config.clone()),
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .expect("Failed to build HTTP client"),
        edition_suggestions: services::disc_service::EditionSuggestionsCache::new(
            Duration::from_secs(60 * 60 * 24),
        ),
        news_cache: services::news_service::NewsCache::new(Duration::from_secs(
            services::news_service::NEWS_FEED_TTL_SECONDS,
        )),
        homepage_cache: routes::main_page::HomepageCache::new(Duration::from_secs(
            routes::main_page::HOMEPAGE_CACHE_TTL_SECONDS,
        )),
        discs_cache: routes::discs::DiscsCache::production(),
        statistics_cache: routes::statistics::StatisticsCache::new(Duration::from_secs(
            routes::statistics::STATISTICS_CACHE_TTL_SECONDS,
        )),
        archive_versions_cache: archive_versions_cache.clone(),
        transliteration,
        draft_count_cache: auth::middleware::DraftCountCache::new(Duration::from_secs(60 * 60 * 24)),
    };

    tokio::spawn(run_session_cleanup(pool.clone()));

    tokio::spawn(services::archive_service::run_archive_worker(
        pool,
        archive_metadata,
        archive_versions_cache,
    ));

    let dynamic_routes = routes::build_router().layer(middleware::from_fn_with_state(
        state.clone(),
        auth::middleware::session_auth_middleware,
    ));

    let app = Router::new()
        .merge(dynamic_routes)
        .merge(routes::seo::routes())
        .route_service("/favicon.ico", ServeFile::new("static/favicon.ico"))
        .nest_service("/static", ServeDir::new("static"))
        .layer(middleware::from_fn(routes::canonical_url_middleware))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let addr = format!("0.0.0.0:{}", config.port);
    tracing::info!("Listening on {addr}");
    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn run_session_cleanup(pool: PgPool) {
    loop {
        match auth::session::cleanup_abandoned(&pool).await {
            Ok(deleted) if deleted > 0 => {
                tracing::debug!("Cleaned up {deleted} abandoned sessions");
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("Failed to clean up abandoned sessions: {e}");
            }
        }
        match auth::oidc::cleanup_expired_login_states(&pool).await {
            Ok(deleted) if deleted > 0 => {
                tracing::debug!("Cleaned up {deleted} expired OIDC login states");
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("Failed to clean up expired OIDC login states: {e}");
            }
        }

        tokio::time::sleep(std::time::Duration::from_secs(60 * 60)).await;
    }
}
