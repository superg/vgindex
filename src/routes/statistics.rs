use askama::Template;
use axum::{
    extract::{rejection::QueryRejection, Query, State},
    response::Html,
    routing::get,
    Router,
};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

use crate::auth::middleware::{AuthenticatedUser, RequireAuth};
use crate::config::SiteConfig;
use crate::db::models::{build_system_name, DiscStatus};
use crate::error::{AppError, AppResult};
use crate::routes::compact_query_url;
use crate::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/statistics", get(statistics_page))
}

pub const STATISTICS_CACHE_TTL_SECONDS: u64 = 60 * 60;

const MAIN_TOP_DUMPERS: i64 = 20;
const FILTERED_TOP_DUMPERS: i64 = 10;

#[derive(serde::Deserialize)]
struct StatisticsQuery {
    system: Option<String>,
    region: Option<String>,
}

struct PageData {
    heading: String,
    heading_url: Option<String>,
    document_title: String,
    systems: Option<StatsTable>,
    regions: Option<StatsTable>,
    dumpers: Vec<TopDumper>,
    more_dumpers: bool,
    total_size: TotalSize,
}

struct TotalSize {
    discs: i64,
    human: String,
    bytes: i64,
}

impl TotalSize {
    fn new(discs: i64, bytes: i64) -> Self {
        Self {
            discs,
            human: format_size(bytes),
            bytes,
        }
    }
}

fn format_size(bytes: i64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

struct StatsTable {
    title: &'static str,
    label: &'static str,
    rows: Vec<StatsRow>,
    totals: Option<StatsRow>,
}

struct StatsRow {
    name: String,
    flag: Option<String>,
    url: String,
    blue: i64,
    green: i64,
    total: i64,
    verified_pct: String,
    share_pct: String,
}

fn percent(part: i64, whole: i64) -> String {
    if whole <= 0 {
        return "-".to_string();
    }
    format!("{:.1}%", part as f64 * 100.0 / whole as f64)
}

struct TopDumper {
    username: String,
    url: String,
    disc_count: i64,
}

#[derive(Clone)]
pub struct StatisticsCache {
    pages: Arc<Mutex<HashMap<(String, String), (Instant, Arc<PageData>)>>>,
    ttl: Duration,
}

impl StatisticsCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            pages: Arc::new(Mutex::new(HashMap::new())),
            ttl,
        }
    }

    async fn get(
        &self,
        pool: &PgPool,
        system: Option<&str>,
        region: Option<&str>,
    ) -> Result<Option<Arc<PageData>>, sqlx::Error> {
        let key = (
            system.unwrap_or_default().to_string(),
            region.unwrap_or_default().to_string(),
        );
        let stale = {
            let cached = self.pages.lock().await;
            match cached.get(&key) {
                Some((loaded_at, data)) if loaded_at.elapsed() < self.ttl => {
                    return Ok(Some(data.clone()));
                }
                Some((_, data)) => Some(data.clone()),
                None => None,
            }
        };

        match load_page(pool, system, region).await {
            Ok(Some(data)) => {
                let data = Arc::new(data);
                self.pages
                    .lock()
                    .await
                    .insert(key, (Instant::now(), data.clone()));
                Ok(Some(data))
            }
            Ok(None) => Ok(None),
            Err(err) => match stale {
                Some(stale) => {
                    tracing::warn!("Failed to refresh statistics; using stale cache: {err}");
                    Ok(Some(stale))
                }
                None => Err(err),
            },
        }
    }
}

#[derive(Template)]
#[template(path = "statistics.html")]
struct StatisticsTemplate {
    current_user: Option<AuthenticatedUser>,
    data: Arc<PageData>,
    blue_emoji: &'static str,
    green_emoji: &'static str,
}
impl SiteConfig for StatisticsTemplate {}

async fn statistics_page(
    State(state): State<AppState>,
    RequireAuth(user): RequireAuth,
    query: Result<Query<StatisticsQuery>, QueryRejection>,
) -> AppResult<Html<String>> {
    let Query(query) =
        query.map_err(|_| AppError::BadRequest("Invalid query parameters".into()))?;
    fn non_empty(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim).filter(|v| !v.is_empty())
    }

    let data = state
        .statistics_cache
        .get(&state.pool, non_empty(&query.system), non_empty(&query.region))
        .await?
        .ok_or(AppError::NotFound)?;

    Ok(Html(
        StatisticsTemplate {
            current_user: Some(user),
            data,
            blue_emoji: DiscStatus::Unverified.emoji(),
            green_emoji: DiscStatus::Verified.emoji(),
        }
        .render()
        .map_err(|e| AppError::Internal(format!("Failed to render statistics: {e}")))?,
    ))
}

#[derive(sqlx::FromRow)]
struct SystemStatsRow {
    code: String,
    manufacturer: String,
    name: String,
    blue: i64,
    green: i64,
}

#[derive(sqlx::FromRow)]
struct RegionStatsRow {
    code: String,
    name: String,
    flag_code: String,
    blue: i64,
    green: i64,
}

#[derive(sqlx::FromRow)]
struct DumperRow {
    username: String,
    disc_count: i64,
}

async fn load_page(
    pool: &PgPool,
    system: Option<&str>,
    region: Option<&str>,
) -> Result<Option<PageData>, sqlx::Error> {
    let system_name = match system {
        Some(code) => {
            let Some((manufacturer, name)) = sqlx::query_as::<_, (String, String)>(
                "SELECT manufacturer, name FROM systems WHERE code = $1",
            )
            .bind(code)
            .fetch_optional(pool)
            .await?
            else {
                return Ok(None);
            };
            Some(build_system_name(&manufacturer, &name))
        }
        None => None,
    };
    let region_name = match region {
        Some(code) => {
            let Some((name,)) = sqlx::query_as::<_, (String,)>(
                "SELECT name::text FROM regions WHERE code = $1",
            )
            .bind(code)
            .fetch_optional(pool)
            .await?
            else {
                return Ok(None);
            };
            Some(name)
        }
        None => None,
    };

    let heading = match (system_name, region_name) {
        (Some(s), Some(r)) => format!("{s} - {r}"),
        (Some(s), None) => s,
        (None, Some(r)) => r,
        (None, None) => return load_main_page(pool).await.map(Some),
    };

    let systems = match (system, region) {
        (None, Some(region)) => Some(load_systems_table(pool, Some(region)).await?),
        _ => None,
    };
    let regions = match (system, region) {
        (Some(system), None) => Some(load_regions_table(pool, Some(system)).await?),
        _ => None,
    };

    let (dumpers, more_dumpers) = load_top_dumpers(pool, system, region, FILTERED_TOP_DUMPERS).await?;
    let total_size = load_total_size(pool, system, region).await?;

    Ok(Some(PageData {
        total_size,
        document_title: format!("Statistics - {heading}"),
        heading,
        heading_url: Some(compact_query_url(
            "/discs",
            &[
                ("system", system.unwrap_or_default()),
                ("region", region.unwrap_or_default()),
                ("status", "Trusted"),
            ],
        )),
        systems,
        regions,
        dumpers,
        more_dumpers,
    }))
}

async fn load_main_page(pool: &PgPool) -> Result<PageData, sqlx::Error> {
    let systems = load_systems_table(pool, None).await?;
    let regions = load_regions_table(pool, None).await?;
    let (dumpers, more_dumpers) = load_top_dumpers(pool, None, None, MAIN_TOP_DUMPERS).await?;
    let total_size = load_total_size(pool, None, None).await?;
    Ok(PageData {
        total_size,
        heading: "Statistics".to_string(),
        heading_url: None,
        document_title: "Statistics".to_string(),
        systems: Some(systems),
        regions: Some(regions),
        dumpers,
        more_dumpers,
    })
}

async fn load_total_size(
    pool: &PgPool,
    system_code: Option<&str>,
    region_code: Option<&str>,
) -> Result<TotalSize, sqlx::Error> {
    let (discs, bytes) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT COUNT(*), COALESCE(SUM(s.size), 0)::bigint
         FROM discs d
         LEFT JOIN LATERAL (
             SELECT SUM(f.size) AS size FROM files f WHERE f.disc_id = d.id
         ) s ON true
         WHERE d.status IN ('Unverified', 'Verified')
           AND ($1::text IS NULL OR d.system_code = $1)
           AND ($2::text IS NULL OR EXISTS (
                 SELECT 1 FROM disc_regions dr
                 WHERE dr.disc_id = d.id AND dr.region_code = $2))",
    )
    .bind(system_code)
    .bind(region_code)
    .fetch_one(pool)
    .await?;

    Ok(TotalSize::new(discs, bytes))
}

async fn load_systems_table(
    pool: &PgPool,
    region_code: Option<&str>,
) -> Result<StatsTable, sqlx::Error> {
    let rows = sqlx::query_as::<_, SystemStatsRow>(
        "SELECT s.code, s.manufacturer, s.name,
                COUNT(*) FILTER (WHERE d.status = 'Unverified') AS blue,
                COUNT(*) FILTER (WHERE d.status = 'Verified') AS green
         FROM systems s
         JOIN discs d ON d.system_code = s.code
         WHERE d.status IN ('Unverified', 'Verified')
           AND ($1::text IS NULL OR EXISTS (
                 SELECT 1 FROM disc_regions dr
                 WHERE dr.disc_id = d.id AND dr.region_code = $1))
         GROUP BY s.code, s.manufacturer, s.name
         ORDER BY COUNT(*) DESC, LOWER(CONCAT_WS(' ', NULLIF(s.manufacturer, ''), s.name))",
    )
    .bind(region_code)
    .fetch_all(pool)
    .await?;

    let mut totals = StatsRow {
        name: "Total".to_string(),
        flag: None,
        url: compact_query_url("/discs", &[("region", region_code.unwrap_or_default())]),
        blue: 0,
        green: 0,
        total: 0,
        verified_pct: String::new(),
        share_pct: String::new(),
    };
    let all_discs: i64 = rows.iter().map(|r| r.blue + r.green).sum();
    let rows = rows
        .into_iter()
        .map(|r| {
            totals.blue += r.blue;
            totals.green += r.green;
            totals.total += r.blue + r.green;
            StatsRow {
                url: compact_query_url(
                    "/statistics",
                    &[
                        ("system", r.code.trim()),
                        ("region", region_code.unwrap_or_default()),
                    ],
                ),
                flag: None,
                name: build_system_name(&r.manufacturer, &r.name),
                blue: r.blue,
                green: r.green,
                total: r.blue + r.green,
                verified_pct: percent(r.green, r.blue + r.green),
                share_pct: percent(r.blue + r.green, all_discs),
            }
        })
        .collect();
    totals.verified_pct = percent(totals.green, totals.total);
    totals.share_pct = percent(totals.total, all_discs);

    Ok(StatsTable {
        title: "Systems",
        label: "System",
        rows,
        totals: Some(totals),
    })
}

async fn load_regions_table(
    pool: &PgPool,
    system_code: Option<&str>,
) -> Result<StatsTable, sqlx::Error> {
    let rows = sqlx::query_as::<_, RegionStatsRow>(
        "SELECT r.code::text AS code, r.name::text AS name, r.flag_code::text AS flag_code,
                COUNT(*) FILTER (WHERE d.status = 'Unverified') AS blue,
                COUNT(*) FILTER (WHERE d.status = 'Verified') AS green
         FROM disc_regions dr
         JOIN discs d ON d.id = dr.disc_id
         JOIN regions r ON r.code = dr.region_code
         WHERE d.status IN ('Unverified', 'Verified')
           AND ($1::text IS NULL OR d.system_code = $1)
         GROUP BY r.code, r.name, r.flag_code, r.sort_order
         ORDER BY COUNT(*) DESC, r.sort_order, r.name",
    )
    .bind(system_code)
    .fetch_all(pool)
    .await?;

    let (blue, green) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT COUNT(*) FILTER (WHERE status = 'Unverified'),
                COUNT(*) FILTER (WHERE status = 'Verified')
         FROM discs
         WHERE status IN ('Unverified', 'Verified')
           AND ($1::text IS NULL OR system_code = $1)",
    )
    .bind(system_code)
    .fetch_one(pool)
    .await?;
    let all_discs = blue + green;

    let totals = system_code.map(|system| StatsRow {
        name: "Total".to_string(),
        flag: None,
        url: compact_query_url("/discs", &[("system", system)]),
        blue,
        green,
        total: all_discs,
        verified_pct: percent(green, all_discs),
        share_pct: percent(all_discs, all_discs),
    });

    let rows = rows
        .into_iter()
        .map(|r| StatsRow {
            url: compact_query_url(
                "/statistics",
                &[
                    ("system", system_code.unwrap_or_default()),
                    ("region", r.code.trim()),
                ],
            ),
            flag: Some(r.flag_code.trim().to_lowercase()).filter(|f| !f.is_empty()),
            name: r.name,
            blue: r.blue,
            green: r.green,
            total: r.blue + r.green,
            verified_pct: percent(r.green, r.blue + r.green),
            share_pct: percent(r.blue + r.green, all_discs),
        })
        .collect();

    Ok(StatsTable {
        title: "Regions",
        label: "Region",
        rows,
        totals,
    })
}

async fn load_top_dumpers(
    pool: &PgPool,
    system_code: Option<&str>,
    region_code: Option<&str>,
    limit: i64,
) -> Result<(Vec<TopDumper>, bool), sqlx::Error> {
    let rows = sqlx::query_as::<_, DumperRow>(
        "SELECT u.username, COUNT(*) AS disc_count
         FROM disc_dumpers dd
         JOIN discs d ON d.id = dd.disc_id
         JOIN users u ON u.id = dd.user_id
         WHERE d.status IN ('Unverified', 'Verified')
           AND ($1::text IS NULL OR d.system_code = $1)
           AND ($2::text IS NULL OR EXISTS (
                 SELECT 1 FROM disc_regions dr
                 WHERE dr.disc_id = d.id AND dr.region_code = $2))
         GROUP BY u.id, u.username
         ORDER BY disc_count DESC, LOWER(u.username), u.username
         LIMIT $3",
    )
    .bind(system_code)
    .bind(region_code)
    .bind(limit + 1)
    .fetch_all(pool)
    .await?;

    let has_more = rows.len() as i64 > limit;
    let dumpers = rows
        .into_iter()
        .take(limit as usize)
        .map(|d| TopDumper {
            url: compact_query_url(
                "/discs",
                &[
                    ("system", system_code.unwrap_or_default()),
                    ("region", region_code.unwrap_or_default()),
                    ("dumper", &d.username),
                    ("status", "Trusted"),
                ],
            ),
            username: d.username,
            disc_count: d.disc_count,
        })
        .collect();

    Ok((dumpers, has_more))
}
