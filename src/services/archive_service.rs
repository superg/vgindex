use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::db::models::*;
use crate::error::{AppError, AppResult};

const ARCHIVE_CACHE_VERSION: &str = "v2";

pub struct ArchiveResult {
    pub data: Vec<u8>,
    pub filename: String,
}

#[derive(Clone, Default)]
pub struct ArchiveVersionsCache {
    versions: Arc<RwLock<HashMap<String, String>>>,
}

impl ArchiveVersionsCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get(&self, system: &str) -> Option<String> {
        self.versions.read().await.get(system).cloned()
    }

    pub async fn replace_all(&self, versions: HashMap<String, String>) {
        *self.versions.write().await = versions;
    }

    pub async fn set(&self, system: String, version: String) {
        self.versions.write().await.insert(system, version);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveMetadata {
    author: String,
    homepage: String,
    url: String,
}

impl ArchiveMetadata {
    pub fn from_site_url(site_url: &str) -> Self {
        let trimmed = site_url.trim().trim_end_matches('/');
        let url = if trimmed.is_empty() {
            "http://localhost/".to_string()
        } else {
            format!("{trimmed}/")
        };
        let host = crate::config::host_from_url(trimmed);
        let site_host = if host.is_empty() {
            "localhost".to_string()
        } else {
            host
        };

        Self {
            author: site_host.clone(),
            homepage: site_host,
            url,
        }
    }

    pub fn source_url(&self) -> &str {
        &self.url
    }
}

// ---------------------------------------------------------------------------
// Storage helpers
// ---------------------------------------------------------------------------

fn archive_subdir(system: &str, archive_type: &str) -> String {
    format!(
        "{}/archives/{}-{}-{}",
        crate::config::DATA_DIR,
        system,
        archive_type,
        ARCHIVE_CACHE_VERSION
    )
}

fn find_cached_archive(system: &str, archive_type: &str) -> Option<ArchiveResult> {
    let dir = archive_subdir(system, archive_type);
    find_cached_archive_in_dir(Path::new(&dir))
}

fn find_cached_archive_in_dir(dir: &Path) -> Option<ArchiveResult> {
    newest_zip_path(dir).and_then(|path| {
        let filename = path.file_name()?.to_str()?.to_string();
        let data = std::fs::read(&path).ok()?;
        Some(ArchiveResult { data, filename })
    })
}

fn newest_zip_path(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("zip"))
        .max_by_key(|path| {
            path.metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
        })
}

fn store_archive(system: &str, archive_type: &str, result: &ArchiveResult) -> std::io::Result<()> {
    let dir = archive_subdir(system, archive_type);
    store_archive_in_dir(Path::new(&dir), result)
}

fn store_archive_in_dir(dir: &Path, result: &ArchiveResult) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let final_path = dir.join(&result.filename);
    let tmp_path = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));

    match std::fs::write(&tmp_path, &result.data)
        .and_then(|_| std::fs::rename(&tmp_path, &final_path))
    {
        Ok(()) => {}
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("zip")
                && path.file_name().and_then(|n| n.to_str()) != Some(result.filename.as_str())
            {
                std::fs::remove_file(&path).ok();
            }
        }
    }
    Ok(())
}

pub fn clear_archives_cache() -> std::io::Result<bool> {
    clear_archives_cache_at(crate::config::DATA_DIR)
}

pub(crate) fn clear_archives_cache_at(data_dir: impl AsRef<Path>) -> std::io::Result<bool> {
    let archives_dir = data_dir.as_ref().join("archives");
    match std::fs::remove_dir_all(&archives_dir) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

pub async fn get_cached_archive(
    pool: &PgPool,
    system: &str,
    archive_type: &str,
) -> AppResult<ArchiveResult> {
    if !archive_type_is_available(pool, system, archive_type).await? {
        return Err(AppError::NotFound);
    }

    if let Some(result) = find_cached_archive(system, archive_type) {
        return Ok(result);
    }

    Err(AppError::NotFound)
}

pub async fn mark_system_archives_dirty(pool: &PgPool, system: &str) -> AppResult<()> {
    sqlx::query("UPDATE systems SET archives_dirty = TRUE WHERE code = $1")
        .bind(system)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn mark_system_archives_dirty_on(conn: &mut PgConnection, system: &str) -> AppResult<()> {
    sqlx::query("UPDATE systems SET archives_dirty = TRUE WHERE code = $1")
        .bind(system)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn mark_all_system_archives_dirty(pool: &PgPool) -> AppResult<u64> {
    let result = sqlx::query("UPDATE systems SET archives_dirty = TRUE")
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

pub async fn claim_dirty_archive_systems(pool: &PgPool) -> AppResult<Vec<String>> {
    sqlx::query_scalar(
        "WITH dirty AS (
             SELECT code FROM systems WHERE archives_dirty = TRUE ORDER BY code
         )
         UPDATE systems s
         SET archives_dirty = FALSE
         FROM dirty
         WHERE s.code = dirty.code
         RETURNING s.code",
    )
    .fetch_all(pool)
    .await
    .map_err(AppError::from)
}

pub async fn regenerate_system_archives(
    pool: &PgPool,
    metadata: &ArchiveMetadata,
    system: &str,
) -> AppResult<Option<String>> {
    let sys: Option<System> = sqlx::query_as("SELECT * FROM systems WHERE code = $1")
        .bind(system)
        .fetch_optional(pool)
        .await?;
    let Some(sys) = sys else { return Ok(None) };

    let ts = timestamp_now();
    let has_bin_media = system_has_bin_media(pool, &sys.media_types).await;
    let has_ss_media = system_has_ss_media(pool, &sys.media_types).await?;
    let datfile = generate_datfile_archive(pool, metadata, &sys, &ts, false, false).await?;
    store_archive(&sys.code, "dat", &datfile)
        .map_err(|e| AppError::Internal(e.to_string()))?;

    if archive_type_supported_by_system(&sys, "extras", has_bin_media, has_ss_media)
        .unwrap_or(false)
    {
        let result = generate_datfile_archive(pool, metadata, &sys, &ts, true, false).await?;
        store_archive(&sys.code, "extras", &result)
            .map_err(|e| AppError::Internal(e.to_string()))?;
    }

    if archive_type_supported_by_system(&sys, "decrypted", has_bin_media, has_ss_media)
        .unwrap_or(false)
    {
        let result = generate_datfile_archive(pool, metadata, &sys, &ts, false, true).await?;
        store_archive(&sys.code, "decrypted", &result)
            .map_err(|e| AppError::Internal(e.to_string()))?;
    }

    if archive_type_supported_by_system(&sys, "cue", has_bin_media, has_ss_media).unwrap_or(false) {
        let result = generate_cuesheet_archive(pool, &sys.code, &ts).await?;
        store_archive(&sys.code, "cue", &result).map_err(|e| AppError::Internal(e.to_string()))?;
    }

    if archive_type_supported_by_system(&sys, "sbi", has_bin_media, has_ss_media).unwrap_or(false) {
        let result = generate_sbi_archive(pool, &sys.code, &ts).await?;
        store_archive(&sys.code, "sbi", &result).map_err(|e| AppError::Internal(e.to_string()))?;
    }

    Ok(Some(normalize_timestamp(&ts)))
}

pub async fn process_dirty_archive_systems(
    pool: PgPool,
    metadata: ArchiveMetadata,
    versions_cache: &ArchiveVersionsCache,
) -> AppResult<Vec<String>> {
    let systems = claim_dirty_archive_systems(&pool).await?;

    for code in &systems {
        tracing::info!("Regenerating archives for system {code}");
        match regenerate_system_archives(&pool, &metadata, code).await {
            Ok(Some(version)) => versions_cache.set(code.clone(), version).await,
            Ok(None) => {}
            Err(err) => {
                tracing::error!("Failed to regenerate archives for system {code}: {err}");
                let _ = mark_system_archives_dirty(&pool, code).await;
            }
        }
    }

    Ok(systems)
}

const PACK_SYSTEM: &str = "redump";
const PACK_TYPE: &str = "pack";

pub fn download_pack_version() -> Option<String> {
    let path = newest_zip_path(Path::new(&archive_subdir(PACK_SYSTEM, PACK_TYPE)))?;
    let stem = path.file_stem()?.to_str()?;
    let date = stem.strip_suffix(')')?.rsplit_once('(')?.1;
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .map(|date| date.to_string())
}

pub fn cached_download_pack_path() -> AppResult<PathBuf> {
    newest_zip_path(Path::new(&archive_subdir(PACK_SYSTEM, PACK_TYPE))).ok_or(AppError::NotFound)
}

fn download_pack_is_due(now: chrono::DateTime<chrono::Utc>, version: Option<&str>) -> bool {
    let Some(built) = version.and_then(|v| chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").ok())
    else {
        return true;
    };
    built < now.date_naive()
}

async fn generate_download_pack(pool: &PgPool) -> AppResult<ArchiveResult> {
    let systems: Vec<String> = sqlx::query_scalar(
        "SELECT s.code FROM systems s
         WHERE EXISTS (SELECT 1 FROM discs d WHERE d.system_code = s.code)
         ORDER BY LOWER(CONCAT_WS(' ', NULLIF(s.manufacturer, ''), s.name))",
    )
    .fetch_all(pool)
    .await?;

    let err = |e: &dyn std::fmt::Display| AppError::Internal(e.to_string());
    let mut buf = Vec::new();
    let mut zip = ZipWriter::new(std::io::Cursor::new(&mut buf));
    // input already compressed
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .large_file(true);

    for code in &systems {
        for (archive_type, folder) in [
            ("dat", "Datfiles"),
            ("cue", "Cuesheets"),
            ("sbi", "SBI"),
            ("extras", "Extras Datfiles"),
            ("decrypted", "Decrypted Datfiles"),
        ] {
            let archive = match get_cached_archive(pool, code, archive_type).await {
                Ok(archive) => archive,
                Err(AppError::NotFound) => continue,
                Err(e) => return Err(e),
            };
            zip.start_file(format!("{folder}/{}", archive.filename), options)
                .map_err(|e| err(&e))?;
            zip.write_all(&archive.data).map_err(|e| err(&e))?;
        }
    }

    for bios in crate::routes::downloads::BIOS_DOWNLOADS {
        let path = Path::new(bios.path);
        let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        zip.start_file(format!("BIOS/{filename}"), options)
            .map_err(|e| err(&e))?;
        zip.write_all(&std::fs::read(path).map_err(|e| err(&e))?)
            .map_err(|e| err(&e))?;
    }

    zip.finish().map_err(|e| err(&e))?;
    Ok(ArchiveResult {
        data: buf,
        filename: format!(
            "Redump Daily Pack ({}).zip",
            chrono::Utc::now().format("%Y-%m-%d")
        ),
    })
}

pub async fn regenerate_download_pack_if_due(
    pool: &PgPool,
    now: chrono::DateTime<chrono::Utc>,
) -> AppResult<()> {
    if !download_pack_is_due(now, download_pack_version().as_deref()) {
        return Ok(());
    }
    tracing::info!("Generating download pack");
    let pack = generate_download_pack(pool).await?;
    store_archive(PACK_SYSTEM, PACK_TYPE, &pack).map_err(|e| AppError::Internal(e.to_string()))
}

pub async fn run_archive_worker(
    pool: PgPool,
    metadata: ArchiveMetadata,
    versions_cache: ArchiveVersionsCache,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(10 * 60));
    loop {
        interval.tick().await;
        if let Err(err) = process_dirty_archive_systems(pool.clone(), metadata.clone(), &versions_cache).await
        {
            tracing::error!("Failed to process dirty archive systems: {err}");
        }
        if let Err(err) = crate::services::database_export_service::regenerate_if_due(
            &pool,
            metadata.source_url(),
            chrono::Utc::now(),
        )
        .await
        {
            tracing::error!("Failed to generate disc database export: {err}");
        }
        if let Err(err) = regenerate_download_pack_if_due(&pool, chrono::Utc::now()).await {
            tracing::error!("Failed to generate download pack: {err}");
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn archive_type_supported_by_system(
    sys: &System,
    archive_type: &str,
    has_bin_media: bool,
    has_ss_media: bool,
) -> AppResult<bool> {
    match archive_type {
        "dat" => Ok(true),
        "cue" => Ok(has_bin_media),
        "sbi" => Ok(sys.has_sbi && has_bin_media),
        "extras" => Ok((sys.has_extras && has_bin_media) || has_ss_media),
        "decrypted" => Ok(sys.has_dec_iso),
        _ => Err(AppError::NotFound),
    }
}

async fn archive_type_is_available(
    pool: &PgPool,
    system: &str,
    archive_type: &str,
) -> AppResult<bool> {
    if !matches!(archive_type, "dat" | "cue" | "sbi" | "extras" | "decrypted") {
        return Err(AppError::NotFound);
    }

    let sys: System = sqlx::query_as("SELECT * FROM systems WHERE code = $1")
        .bind(system)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)?;

    let has_bin_media = if matches!(archive_type, "cue" | "sbi" | "extras") {
        system_has_bin_media(pool, &sys.media_types).await
    } else {
        false
    };
    let has_ss_media = if archive_type == "extras" {
        system_has_ss_media(pool, &sys.media_types).await?
    } else {
        false
    };

    archive_type_supported_by_system(&sys, archive_type, has_bin_media, has_ss_media)
}

async fn system_has_bin_media(pool: &PgPool, media_type_codes: &[String]) -> bool {
    if media_type_codes.is_empty() {
        return false;
    }
    let extensions: Vec<String> =
        sqlx::query_scalar("SELECT rom_extension FROM media_types WHERE code = ANY($1)")
            .bind(media_type_codes)
            .fetch_all(pool)
            .await
            .unwrap_or_default();
    extensions.iter().any(|ext| is_cd_rom_extension(ext))
}

async fn system_has_ss_media(pool: &PgPool, media_type_codes: &[String]) -> AppResult<bool> {
    if media_type_codes.is_empty() {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM media_types
             WHERE code = ANY($1) AND has_ss
         )",
    )
    .bind(media_type_codes)
    .fetch_one(pool)
    .await
    .map_err(AppError::from)
}

pub fn timestamp_now() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H-%M-%S").to_string()
}

fn normalize_timestamp(ts: &str) -> String {
    match ts.split_once(' ') {
        Some((date, time)) => format!("{date} {}", time.replace('-', ":")),
        None => ts.to_string(),
    }
}

fn parse_archive_version(filename: &str) -> Option<String> {
    let stem = filename.strip_suffix(".zip").unwrap_or(filename);
    let inner = stem.trim_end().strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let raw = inner[open + 1..].trim();

    let (date, time) = raw.split_once(' ')?;
    if date.len() != 10 || time.is_empty() {
        return None;
    }
    Some(normalize_timestamp(raw))
}

fn system_archive_version(system: &str) -> Option<String> {
    let dir = archive_subdir(system, "dat");
    let path = newest_zip_path(Path::new(&dir))?;
    let filename = path.file_name()?.to_str()?;
    parse_archive_version(filename)
}

pub fn archive_versions() -> std::collections::HashMap<String, String> {
    let mut versions = std::collections::HashMap::new();
    let archives_dir = Path::new(crate::config::DATA_DIR).join("archives");
    let Ok(entries) = std::fs::read_dir(&archives_dir) else {
        return versions;
    };
    let suffix = format!("-dat-{ARCHIVE_CACHE_VERSION}");
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(system) = name.strip_suffix(&suffix) else {
            continue;
        };
        if let Some(version) = system_archive_version(system) {
            versions.insert(system.to_string(), version);
        }
    }
    versions
}

#[cfg(test)]
mod version_tests {
    use super::parse_archive_version;

    #[test]
    fn parses_timestamp_from_dat_filename() {
        assert_eq!(
            parse_archive_version("Sony - PlayStation - Datfile (123) (2026-10-14 09-30-00).zip"),
            Some("2026-10-14 09:30:00".to_string())
        );
    }

    #[test]
    fn parses_timestamp_from_cuesheet_filename() {
        assert_eq!(
            parse_archive_version("Sony - PlayStation - Cuesheets (45) (2026-11-02 03-04-05).zip"),
            Some("2026-11-02 03:04:05".to_string())
        );
    }

    #[test]
    fn rejects_filename_without_timestamp() {
        assert_eq!(parse_archive_version("not-an-archive.zip"), None);
        assert_eq!(parse_archive_version("Datfile (123).zip"), None);
    }
}

// ---------------------------------------------------------------------------
// DAT generation
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct DatfileDisc {
    id: i32,
    title: String,
    filename_suffix: Option<String>,
    disc_number: Option<String>,
    disc_title: Option<String>,
    serial: Vec<String>,
    internal_serial: Option<String>,
    version: Option<String>,
    category_name: String,
    media_type_code: String,
    rom_extension: String,
    has_ss: bool,
    region_names: Vec<String>,
    language_codes: Vec<String>,
    dmi: Option<Vec<u8>>,
}

async fn generate_datfile_archive(
    pool: &PgPool,
    metadata: &ArchiveMetadata,
    sys: &System,
    ts: &str,
    extras: bool,
    decrypted: bool,
) -> AppResult<ArchiveResult> {
    let discs: Vec<DatfileDisc> = sqlx::query_as(
        "SELECT d.id, d.title,
                d.filename_suffix, d.disc_number, d.disc_title,
                d.serial, d.internal_serial, d.version,
                COALESCE((
                    SELECT t.name
                    FROM disc_tags dt
                    JOIN tags t ON t.id = dt.tag_id
                    WHERE dt.disc_id = d.id
                      AND t.sort_order IS NOT NULL
                    ORDER BY t.sort_order, t.id
                    LIMIT 1
                ), c.name) AS category_name,
                d.media_type_code,
                mt.rom_extension, mt.has_ss,
                ARRAY(SELECT r.name::TEXT FROM disc_regions dr JOIN regions r ON r.code = dr.region_code
                      WHERE dr.disc_id = d.id ORDER BY r.sort_order) AS region_names,
                ARRAY(SELECT l.code::TEXT FROM disc_languages dl JOIN languages l ON l.code = dl.language_code
                      WHERE dl.disc_id = d.id ORDER BY l.sort_order) AS language_codes,
                CASE WHEN $2 AND s.has_primary_dmi AND NOT d.dmi_no_primary THEN d.dmi END AS dmi
         FROM discs d
         JOIN systems s ON s.code = d.system_code
         JOIN categories c ON c.id = d.category_id
         JOIN media_types mt ON mt.code = d.media_type_code
         WHERE d.system_code = $1 AND d.status NOT IN ('Disabled', 'Questionable')
           AND (NOT $2 OR EXISTS (SELECT 1 FROM disc_extras e WHERE e.disc_id = d.id))
           AND (NOT $3 OR EXISTS (SELECT 1 FROM disc_extras e WHERE e.disc_id = d.id AND e.file_type = 'dec.iso'))
         ORDER BY d.title",
    )
    .bind(&sys.code)
    .bind(extras)
    .bind(decrypted)
    .fetch_all(pool)
    .await?;

    let disc_count = discs.len();
    let suffix = if extras {
        " - Extras"
    } else if decrypted {
        " - Decrypted"
    } else {
        ""
    };
    let dat_name = format!("{}{}", sys.dat_system_name(), suffix);
    let games = build_datfile_games(pool, sys, &discs, extras, decrypted).await?;

    let description = format!("{} - Datfile ({}) ({})", dat_name, disc_count, ts);
    let xml = render_datfile_xml(metadata, &dat_name, &description, &ts, &games);
    zip_datfile_xml(&description, &xml)
}

#[derive(sqlx::FromRow)]
struct UserDatfileDisc {
    #[sqlx(flatten)]
    disc: DatfileDisc,
    system_code: String,
}

pub async fn generate_user_datfile(
    pool: &PgPool,
    metadata: &ArchiveMetadata,
    user_id: i32,
    username: &str,
    system_code: Option<&str>,
) -> AppResult<ArchiveResult> {
    let discs: Vec<UserDatfileDisc> = sqlx::query_as(
        "SELECT d.id, d.title,
                d.filename_suffix, d.disc_number, d.disc_title,
                d.serial, d.internal_serial, d.version,
                COALESCE((
                    SELECT t.name
                    FROM disc_tags dt
                    JOIN tags t ON t.id = dt.tag_id
                    WHERE dt.disc_id = d.id
                      AND t.sort_order IS NOT NULL
                    ORDER BY t.sort_order, t.id
                    LIMIT 1
                ), c.name) AS category_name,
                d.media_type_code,
                mt.rom_extension, mt.has_ss,
                ARRAY(SELECT r.name::TEXT FROM disc_regions dr JOIN regions r ON r.code = dr.region_code
                      WHERE dr.disc_id = d.id ORDER BY r.sort_order) AS region_names,
                ARRAY(SELECT l.code::TEXT FROM disc_languages dl JOIN languages l ON l.code = dl.language_code
                      WHERE dl.disc_id = d.id ORDER BY l.sort_order) AS language_codes,
                NULL::BYTEA AS dmi,
                d.system_code
         FROM discs d
         JOIN categories c ON c.id = d.category_id
         JOIN media_types mt ON mt.code = d.media_type_code
         WHERE d.status NOT IN ('Disabled', 'Questionable')
           AND EXISTS (SELECT 1 FROM disc_dumpers dd WHERE dd.disc_id = d.id AND dd.user_id = $1)
           AND ($2::TEXT IS NULL OR d.system_code = $2)",
    )
    .bind(user_id)
    .bind(system_code)
    .fetch_all(pool)
    .await?;
    if discs.is_empty() {
        return Err(AppError::NotFound);
    }

    let systems = crate::services::disc_service::get_all_systems(pool).await?;
    let disc_ids: Vec<i32> = discs.iter().map(|d| d.disc.id).collect();
    let mut files_by_disc: HashMap<i32, Vec<File>> = HashMap::new();
    let all_files: Vec<File> = sqlx::query_as("SELECT * FROM files WHERE disc_id = ANY($1)")
        .bind(&disc_ids)
        .fetch_all(pool)
        .await?;
    for file in all_files {
        files_by_disc.entry(file.disc_id).or_default().push(file);
    }

    let mut games: Vec<GameEntry> = Vec::with_capacity(discs.len());
    for row in &discs {
        let disc = &row.disc;
        let files = files_by_disc.remove(&disc.id).unwrap_or_default();
        let cue_active = systems
            .iter()
            .any(|sys| sys.code == row.system_code && dat_disc_has_active_cue(disc, sys));
        games.push(build_game_entry(
            disc,
            &files,
            &[],
            None,
            &disc.region_names,
            &disc.language_codes,
            cue_active,
        ));
    }
    sort_games_by_name(&mut games);

    let username = sanitize_filename(username);
    let dat_name = match system_code.and_then(|code| systems.iter().find(|sys| sys.code == code)) {
        Some(sys) => format!("{username} - {}", sys.dat_system_name()),
        None => username,
    };
    let ts = timestamp_now();
    let description = format!("{dat_name} - Datfile ({}) ({ts})", discs.len());
    let metadata = metadata.clone();
    tokio::task::spawn_blocking(move || {
        let xml = render_datfile_xml(&metadata, &dat_name, &description, &ts, &games);
        zip_datfile_xml(&description, &xml)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

async fn build_datfile_games(
    pool: &PgPool,
    sys: &System,
    discs: &[DatfileDisc],
    extras: bool,
    decrypted: bool,
) -> AppResult<Vec<GameEntry>> {
    let mut games: Vec<GameEntry> = Vec::with_capacity(discs.len());
    for disc in discs {
        let (files, mut disc_extras): (Vec<File>, Vec<DiscExtra>) = if extras {
            let disc_extras = sqlx::query_as(
                "SELECT file_type, size, crc32, md5, sha1 FROM disc_extras WHERE disc_id = $1",
            )
            .bind(disc.id)
            .fetch_all(pool)
            .await?;
            (Vec::new(), disc_extras)
        } else {
            let files = sqlx::query_as(if decrypted {
                "SELECT 0 AS id, disc_id, '0' AS track_number, size, crc32, md5, sha1
                 FROM disc_extras WHERE disc_id = $1 AND file_type = 'dec.iso'"
            } else {
                "SELECT * FROM files WHERE disc_id = $1"
            })
            .bind(disc.id)
            .fetch_all(pool)
            .await?;
            (files, Vec::new())
        };

        let dmi_extra = disc
            .dmi
            .as_deref()
            .map(|dmi| crate::services::disc_service::add_dmi_extra(&mut disc_extras, dmi));

        let cue_active = dat_disc_has_active_cue(disc, sys);
        games.push(build_game_entry(
            disc,
            &files,
            &disc_extras,
            dmi_extra.as_ref(),
            &disc.region_names,
            &disc.language_codes,
            cue_active,
        ));
    }
    sort_games_by_name(&mut games);
    Ok(games)
}

fn sort_games_by_name(games: &mut [GameEntry]) {
    games.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
}

fn build_game_entry(
    disc: &DatfileDisc,
    files: &[File],
    extras: &[DiscExtra],
    dmi_extra: Option<&DiscExtra>,
    region_names: &[String],
    language_codes: &[String],
    cue_active: bool,
) -> GameEntry {
    let game_name = build_rom_base_name(
        &disc.title,
        region_names,
        language_codes,
        disc.disc_number.as_deref(),
        disc.disc_title.as_deref(),
        disc.filename_suffix.as_deref(),
    );
    let game_description = build_rom_base_description(
        &disc.title,
        region_names,
        language_codes,
        disc.disc_number.as_deref(),
        disc.disc_title.as_deref(),
        disc.filename_suffix.as_deref(),
    );

    let total_tracks = files.iter().filter(|f| f.track_number.is_some()).count();
    let mut roms: Vec<RomEntry> = files
        .iter()
        .filter(|file| dat_file_is_active(file, cue_active))
        .map(|file| {
            let is_cue = file.track_number.is_none();
            let ext = if is_cue {
                "cue"
            } else {
                disc.rom_extension.as_str()
            };
            RomEntry {
                name: build_rom_name(
                    &game_name,
                    file.track_number.as_deref(),
                    total_tracks,
                    ext,
                ),
                size: file.size,
                crc: file.crc32.clone(),
                md5: file.md5.clone(),
                sha1: file.sha1.clone(),
                is_cue,
            }
        })
        .collect();
    roms.extend(
        crate::services::disc_service::name_extras(extras, &game_name, dmi_extra)
            .into_iter()
            .map(|(name, extra)| RomEntry {
                name,
                size: extra.size,
                crc: extra.crc32.clone(),
                md5: extra.md5.clone(),
                sha1: extra.sha1.clone(),
                is_cue: false,
            }),
    );
    sort_dat_rom_entries(&mut roms);

    GameEntry {
        id: disc.id,
        name: game_name,
        description: game_description,
        category: disc.category_name.clone(),
        serials: if disc.has_ss {
            clean_dat_optional(disc.internal_serial.as_deref())
                .into_iter()
                .collect()
        } else {
            clean_dat_strings(&disc.serial)
        },
        version: clean_dat_optional(disc.version.as_deref()),
        roms,
    }
}

fn render_datfile_xml(
    metadata: &ArchiveMetadata,
    dat_name: &str,
    description: &str,
    ts: &str,
    games: &[GameEntry],
) -> String {
    let mut xml = format!(
        r#"<?xml version="1.0"?>
<!DOCTYPE datafile PUBLIC "-//Logiqx//DTD ROM Management Datafile//EN" "http://www.logiqx.com/Dats/datafile.dtd">
<datafile>
	<header>
		<name>{name}</name>
		<description>{desc}</description>
		<version>{ts}</version>
		<date>{ts}</date>
		<author>{author}</author>
		<homepage>{homepage}</homepage>
		<url>{url}</url>
	</header>
"#,
        name = html_escape(&dat_name),
        desc = html_escape(&description),
        ts = html_escape(&ts),
        author = html_escape(&metadata.author),
        homepage = html_escape(&metadata.homepage),
        url = html_escape(&metadata.url),
    );

    for game in games {
        xml.push_str(&format!(
            "\t<game name=\"{name}\" id=\"{id}\">\n\t\t<category>{cat}</category>\n",
            name = html_escape(&game.name),
            id = game.id,
            cat = html_escape(&game.category),
        ));

        if let Some(serial) = dat_serial_text(&game.serials) {
            xml.push_str(&format!("\t\t<serial>{}</serial>\n", html_escape(&serial)));
        }
        if let Some(version) = dat_version_text(game.version.as_deref()) {
            xml.push_str(&format!(
                "\t\t<version>{}</version>\n",
                html_escape(version)
            ));
        }

        xml.push_str(&format!(
            "\t\t<description>{desc}</description>\n",
            desc = html_escape(&game.description),
        ));

        for rom in &game.roms {
            xml.push_str(&format!(
                "\t\t<rom name=\"{name}\" size=\"{size}\" crc=\"{crc}\" md5=\"{md5}\" sha1=\"{sha1}\"/>\n",
                name = html_escape(&rom.name),
                size = rom.size,
                crc = rom.crc,
                md5 = rom.md5,
                sha1 = rom.sha1,
            ));
        }

        xml.push_str("\t</game>\n");
    }

    xml.push_str("</datafile>\n");
    xml
}

fn zip_datfile_xml(description: &str, xml: &str) -> AppResult<ArchiveResult> {
    let inner_filename = format!("{}.dat", description);
    let mut buf = Vec::new();
    {
        let mut zip = ZipWriter::new(std::io::Cursor::new(&mut buf));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(&inner_filename, options)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        zip.write_all(xml.as_bytes())
            .map_err(|e| AppError::Internal(e.to_string()))?;
        zip.finish()
            .map_err(|e| AppError::Internal(e.to_string()))?;
    }

    let zip_filename = format!("{}.zip", description);
    Ok(ArchiveResult {
        data: buf,
        filename: zip_filename,
    })
}

fn clean_dat_strings(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn clean_dat_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn dat_serial_text(serials: &[String]) -> Option<String> {
    let serials = clean_dat_strings(serials);
    (!serials.is_empty()).then(|| serials.join(", "))
}

fn dat_version_text(version: Option<&str>) -> Option<&str> {
    version.map(str::trim).filter(|value| !value.is_empty())
}

struct GameEntry {
    id: i32,
    name: String,
    description: String,
    category: String,
    serials: Vec<String>,
    version: Option<String>,
    roms: Vec<RomEntry>,
}

struct RomEntry {
    name: String,
    size: i64,
    crc: String,
    md5: String,
    sha1: String,
    is_cue: bool,
}

fn sort_dat_rom_entries(roms: &mut [RomEntry]) {
    roms.sort_by(|a, b| {
        b.is_cue
            .cmp(&a.is_cue)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

fn dat_disc_has_active_cue(disc: &DatfileDisc, sys: &System) -> bool {
    is_cd_rom_extension(&disc.rom_extension)
        && sys
            .media_types
            .iter()
            .any(|code| code.eq_ignore_ascii_case(&disc.media_type_code))
}

fn dat_file_is_active(file: &File, cue_active: bool) -> bool {
    file.track_number.is_some() || cue_active
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(has_sbi: bool) -> System {
        System {
            code: "SYS".to_string(),
            system_type: "Console".to_string(),
            manufacturer: "Example".to_string(),
            name: "System".to_string(),
            short_name: String::new(),
            media_types: vec!["cd".to_string(), "gdrom".to_string(), "dvd5".to_string()],
            has_extras: false,
            has_exe_date: false,
            has_main_exe: false,
            has_sbi,
            has_pvd: false,
            has_edc: false,
            has_error_count: false,
            has_universal_hash: false,
            has_title_foreign: false,
            has_disc_title: false,
            has_disc_title_foreign: false,
            has_disc_number: false,
            has_serial: false,
            has_barcode: false,
            has_version: false,
            has_edition: false,
            has_protection: false,
            has_sector_ranges: false,
            has_header: false,
            has_bca: false,
            has_dmi: false,
            has_sample_start: false,
            has_offset_extra: false,
            has_primary_dmi: false,
            has_internal_serial: false,
            has_volume_label: false,
            has_dec_iso: false,
            archives_dirty: false,
            dmi_lengths: Default::default(),
        }
    }

    fn dat_disc(media_type_code: &str, rom_extension: &str) -> DatfileDisc {
        DatfileDisc {
            id: 1,
            title: "Game".to_string(),
            filename_suffix: None,
            disc_number: None,
            disc_title: None,
            serial: vec![],
            internal_serial: None,
            version: None,
            category_name: "Games".to_string(),
            media_type_code: media_type_code.to_string(),
            rom_extension: rom_extension.to_string(),
            has_ss: false,
            region_names: vec![],
            language_codes: vec![],
            dmi: None,
        }
    }

    fn file(track_number: Option<&str>) -> File {
        File {
            id: 1,
            disc_id: 1,
            track_number: track_number.map(str::to_string),
            size: 0,
            crc32: String::new(),
            md5: String::new(),
            sha1: String::new(),
        }
    }

    fn game_entry(serials: Vec<&str>, version: Option<&str>) -> GameEntry {
        GameEntry {
            id: 7,
            name: "Game & Title".to_string(),
            description: "Game & Title".to_string(),
            category: "Games & Apps".to_string(),
            serials: serials.into_iter().map(str::to_string).collect(),
            version: version.map(str::to_string),
            roms: vec![rom_entry("Game & Title.iso", false)],
        }
    }

    fn render_test_datfile(games: &[GameEntry]) -> String {
        let metadata = ArchiveMetadata::from_site_url("https://redump.info");
        render_datfile_xml(
            &metadata,
            "Console - Example - System",
            "Console - Example - System - Datfile (1) (2026-06-21 00-00-00)",
            "2026-06-21 00-00-00",
            games,
        )
    }

    #[test]
    fn archive_metadata_uses_site_host_and_url() {
        let metadata = ArchiveMetadata::from_site_url("https://redump.info");

        assert_eq!(metadata.author, "redump.info");
        assert_eq!(metadata.homepage, "redump.info");
        assert_eq!(metadata.url, "https://redump.info/");
    }

    #[test]
    fn archive_metadata_strips_www_host_prefix() {
        let metadata = ArchiveMetadata::from_site_url("https://www.redump.info/");

        assert_eq!(metadata.author, "redump.info");
        assert_eq!(metadata.homepage, "redump.info");
        assert_eq!(metadata.url, "https://www.redump.info/");
    }

    #[test]
    fn datfile_renders_serial_version_nodes_before_description() {
        let xml = render_test_datfile(
            &[game_entry(vec!["ABC-001", "DEF & 002"], Some("1 < 2"))],
        );

        let category = xml
            .find("\t\t<category>Games &amp; Apps</category>")
            .unwrap();
        let serial = xml
            .find("\t\t<serial>ABC-001, DEF &amp; 002</serial>")
            .unwrap();
        let version = xml.find("\t\t<version>1 &lt; 2</version>").unwrap();
        let description = xml
            .find("\t\t<description>Game &amp; Title</description>")
            .unwrap();

        assert!(category < serial);
        assert!(serial < version);
        assert!(version < description);
    }

    #[test]
    fn datfile_omits_blank_serial_version_nodes() {
        let xml = render_test_datfile(
            &[game_entry(vec!["", "  "], Some("  "))],
        );
        let game_xml = &xml[xml.find("\t<game").unwrap()..];

        assert!(!game_xml.contains("\t\t<serial>"));
        assert!(!game_xml.contains("\t\t<version>"));
    }

    #[test]
    fn has_ss_dat_serials_use_internal_serial() {
        let mut has_ss_disc = dat_disc("xgd", "iso");
        has_ss_disc.has_ss = true;
        has_ss_disc.serial = vec!["OLD-DISC-SERIAL".to_string()];
        has_ss_disc.internal_serial = Some("AB-123".to_string());
        let has_ss_game = build_game_entry(
            &has_ss_disc,
            &[],
            &[],
            None,
            &[],
            &[],
            false,
        );
        assert_eq!(has_ss_game.serials, vec!["AB-123"]);

        let mut regular_disc = dat_disc("dvd5", "iso");
        regular_disc.serial = vec!["DISC-SERIAL".to_string()];
        regular_disc.internal_serial = Some("AB-123".to_string());
        let regular_game =
            build_game_entry(&regular_disc, &[], &[], None, &[], &[], false);
        assert_eq!(regular_game.serials, vec!["DISC-SERIAL"]);
    }

    #[test]
    fn dat_rom_entries_put_cue_first_then_sort_alphabetically() {
        let mut roms = vec![
            rom_entry("Game (Track 2).bin", false),
            rom_entry("Game (Track 1).bin", false),
            rom_entry("Game.cue", true),
        ];

        sort_dat_rom_entries(&mut roms);

        let names: Vec<&str> = roms.iter().map(|rom| rom.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Game.cue", "Game (Track 1).bin", "Game (Track 2).bin"]
        );
    }

    #[test]
    fn dat_cue_entries_are_active_only_for_supported_bin_media() {
        let sys = system(false);

        assert!(dat_disc_has_active_cue(&dat_disc("cd", "bin"), &sys));
        assert!(dat_disc_has_active_cue(&dat_disc("gdrom", "BIN"), &sys));
        assert!(!dat_disc_has_active_cue(&dat_disc("dvd5", "iso"), &sys));
        assert!(!dat_disc_has_active_cue(&dat_disc("other", "bin"), &sys));
    }

    #[test]
    fn dat_file_filter_keeps_non_cue_rows_and_gates_cue_rows() {
        let cue_file = file(None);
        let track_file = file(Some("1"));

        assert!(dat_file_is_active(&track_file, false));
        assert!(!dat_file_is_active(&cue_file, false));
        assert!(dat_file_is_active(&cue_file, true));
    }

    #[test]
    fn archive_availability_uses_system_flags_for_sbi() {
        let sbi_system = system(true);
        let plain_system = system(false);

        assert!(archive_type_supported_by_system(&plain_system, "dat", false, false).unwrap());
        assert!(archive_type_supported_by_system(&sbi_system, "sbi", true, false).unwrap());
        assert!(!archive_type_supported_by_system(&sbi_system, "sbi", false, false).unwrap());
        assert!(!archive_type_supported_by_system(&plain_system, "sbi", false, false).unwrap());
    }

    #[test]
    fn archive_availability_uses_bin_media_for_cues() {
        let sys = system(false);

        assert!(archive_type_supported_by_system(&sys, "cue", true, false).unwrap());
        assert!(!archive_type_supported_by_system(&sys, "cue", false, false).unwrap());
    }

    #[test]
    fn store_archive_replaces_old_zip_only_after_new_zip_is_published() {
        let root = std::env::temp_dir().join(format!(
            "vgindex-archive-store-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("old.zip"), b"old").unwrap();

        let result = ArchiveResult {
            filename: "new.zip".to_string(),
            data: b"new".to_vec(),
        };

        store_archive_in_dir(&root, &result).unwrap();

        assert_eq!(std::fs::read(root.join("new.zip")).unwrap(), b"new");
        assert!(!root.join("old.zip").exists());

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn store_archive_keeps_old_zip_when_publish_fails() {
        let root = std::env::temp_dir().join(format!(
            "vgindex-archive-store-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("old.zip"), b"old").unwrap();
        std::fs::create_dir(root.join("new.zip")).unwrap();

        let result = ArchiveResult {
            filename: "new.zip".to_string(),
            data: b"new".to_vec(),
        };

        store_archive_in_dir(&root, &result).unwrap_err();

        assert_eq!(std::fs::read(root.join("old.zip")).unwrap(), b"old");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn clear_archives_cache_removes_only_archives_directory() {
        let root = std::env::temp_dir().join(format!(
            "vgindex-archive-cache-test-{}",
            uuid::Uuid::new_v4()
        ));
        let archives = root.join("archives").join("SYS-dat-v2");
        std::fs::create_dir_all(&archives).unwrap();
        std::fs::write(archives.join("cached.zip"), b"zip").unwrap();
        std::fs::write(root.join("keep.txt"), b"keep").unwrap();

        let removed = clear_archives_cache_at(&root).unwrap();

        assert!(removed);
        assert!(!root.join("archives").exists());
        assert_eq!(std::fs::read(root.join("keep.txt")).unwrap(), b"keep");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn clear_archives_cache_is_ok_when_cache_is_absent() {
        let root = std::env::temp_dir().join(format!(
            "vgindex-archive-cache-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let removed = clear_archives_cache_at(&root).unwrap();

        assert!(!removed);

        std::fs::remove_dir_all(&root).unwrap();
    }

    fn rom_entry(name: &str, is_cue: bool) -> RomEntry {
        RomEntry {
            name: name.to_string(),
            size: 0,
            crc: String::new(),
            md5: String::new(),
            sha1: String::new(),
            is_cue,
        }
    }
}

// ---------------------------------------------------------------------------
// Cuesheet generation
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct CueDisc {
    id: i32,
    title: String,
    disc_number: Option<String>,
    disc_title: Option<String>,
    filename_suffix: Option<String>,
    cue: String,
    region_names: Vec<String>,
    language_codes: Vec<String>,
}

pub fn zip_text_files(files: &[(String, String)]) -> AppResult<Vec<u8>> {
    let err = |e: &dyn std::fmt::Display| AppError::Internal(e.to_string());
    let mut buf = Vec::new();
    let mut zip = ZipWriter::new(std::io::Cursor::new(&mut buf));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, text) in files {
        zip.start_file(name, options).map_err(|e| err(&e))?;
        zip.write_all(text.as_bytes()).map_err(|e| err(&e))?;
    }
    zip.finish().map_err(|e| err(&e))?;
    Ok(buf)
}

async fn generate_cuesheet_archive(pool: &PgPool, system: &str, ts: &str) -> AppResult<ArchiveResult> {
    let sys: System = sqlx::query_as("SELECT * FROM systems WHERE code = $1")
        .bind(system)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)?;

    if !system_has_bin_media(pool, &sys.media_types).await {
        return Err(AppError::NotFound);
    }

    let discs: Vec<CueDisc> = sqlx::query_as(
        "SELECT d.id, d.title, d.disc_number, d.disc_title, d.filename_suffix, d.cue,
                ARRAY(SELECT r.name::TEXT FROM disc_regions dr JOIN regions r ON r.code = dr.region_code
                      WHERE dr.disc_id = d.id ORDER BY r.sort_order) AS region_names,
                ARRAY(SELECT l.code::TEXT FROM disc_languages dl JOIN languages l ON l.code = dl.language_code
                      WHERE dl.disc_id = d.id ORDER BY l.sort_order) AS language_codes
         FROM discs d
         JOIN media_types mt ON mt.code = d.media_type_code
         WHERE d.system_code = $1 AND d.status NOT IN ('Disabled', 'Questionable')
               AND d.media_type_code = ANY($2)
               AND LOWER(mt.rom_extension) = 'bin'
               AND d.cue IS NOT NULL AND d.cue != ''
         ORDER BY d.title",
    )
    .bind(&sys.code)
    .bind(&sys.media_types)
    .fetch_all(pool)
    .await?;

    let cue_count = discs.len();

    let mut files = Vec::with_capacity(cue_count);
    for disc in discs {
        let base_name = build_rom_base_name(
            &disc.title,
            &disc.region_names,
            &disc.language_codes,
            disc.disc_number.as_deref(),
            disc.disc_title.as_deref(),
            disc.filename_suffix.as_deref(),
        );
        files.push((format!("{base_name}.cue"), disc.cue));
    }

    let zip_filename = format!(
        "{} - Cuesheets ({}) ({}).zip",
        sys.dat_system_name(),
        cue_count,
        ts
    );
    Ok(ArchiveResult {
        data: zip_text_files(&files)?,
        filename: zip_filename,
    })
}

// ---------------------------------------------------------------------------
// SBI generation
// ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct SbiArchiveDisc {
    id: i32,
    title: String,
    disc_number: Option<String>,
    disc_title: Option<String>,
    filename_suffix: Option<String>,
    sbi: String,
    region_names: Vec<String>,
    language_codes: Vec<String>,
}

async fn generate_sbi_archive(pool: &PgPool, system: &str, ts: &str) -> AppResult<ArchiveResult> {
    let sys: System = sqlx::query_as("SELECT * FROM systems WHERE code = $1")
        .bind(system)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)?;

    if !sys.has_sbi || !system_has_bin_media(pool, &sys.media_types).await {
        return Err(AppError::NotFound);
    }

    let discs: Vec<SbiArchiveDisc> = sqlx::query_as(
        "SELECT d.id, d.title, d.disc_number, d.disc_title, d.filename_suffix, d.sbi,
                ARRAY(SELECT r.name::TEXT FROM disc_regions dr JOIN regions r ON r.code = dr.region_code
                      WHERE dr.disc_id = d.id ORDER BY r.sort_order) AS region_names,
                ARRAY(SELECT l.code::TEXT FROM disc_languages dl JOIN languages l ON l.code = dl.language_code
                      WHERE dl.disc_id = d.id ORDER BY l.sort_order) AS language_codes
         FROM discs d
         JOIN media_types mt ON mt.code = d.media_type_code
         WHERE d.system_code = $1 AND d.sbi IS NOT NULL AND d.sbi != ''
               AND LOWER(mt.rom_extension) = 'bin'
               AND d.status NOT IN ('Disabled', 'Questionable')
         ORDER BY d.title",
    )
    .bind(&sys.code)
    .fetch_all(pool)
    .await?;

    let sbi_count = discs.len();

    let mut buf = Vec::new();
    {
        let mut zip = ZipWriter::new(std::io::Cursor::new(&mut buf));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        for disc in &discs {
            let base_name = build_rom_base_name(
                &disc.title,
                &disc.region_names,
                &disc.language_codes,
                disc.disc_number.as_deref(),
                disc.disc_title.as_deref(),
                disc.filename_suffix.as_deref(),
            );
            let filename = format!("{base_name}.sbi");
            let sbi_binary = build_sbi_binary(&disc.sbi);
            zip.start_file(&filename, options)
                .map_err(|e| AppError::Internal(e.to_string()))?;
            zip.write_all(&sbi_binary)
                .map_err(|e| AppError::Internal(e.to_string()))?;
        }

        zip.finish()
            .map_err(|e| AppError::Internal(e.to_string()))?;
    }

    let zip_filename = format!(
        "{} - SBI Subchannels ({}) ({}).zip",
        sys.dat_system_name(),
        sbi_count,
        ts
    );
    Ok(ArchiveResult {
        data: buf,
        filename: zip_filename,
    })
}
