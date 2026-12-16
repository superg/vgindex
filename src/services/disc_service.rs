use sqlx::{PgConnection, PgPool};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

use crate::db::models::*;
use crate::error::{AppError, AppResult};
use crate::hex_case::{canonicalize_disc_snapshot_hex_fields, normalize_sbi_hex_case};

/// SQL fragments shared by every query that exposes a disc's public dates.
/// Submission rows must use the `ds` alias.
pub(crate) const PUBLIC_DISC_HISTORY_PREDICATE: &str = "ds.status IN ('Approved', 'Legacy')";
pub(crate) const DISC_HISTORY_ADDED_AT_SQL: &str = "MIN(ds.reviewed_at)";
pub(crate) const DISC_HISTORY_MODIFIED_AT_SQL: &str = "MAX(ds.reviewed_at)";

pub(crate) struct DiscDateSortSql {
    pub cte: String,
    pub join: &'static str,
    pub expression: &'static str,
}

pub(crate) fn disc_date_sort_sql(sort_column: &str) -> Option<DiscDateSortSql> {
    match sort_column {
        "added" => Some(DiscDateSortSql {
            cte: format!(
                "WITH added_sort AS MATERIALIZED (
                    SELECT ds.target_disc_id AS disc_id,
                           {DISC_HISTORY_ADDED_AT_SQL} AS sort_value
                    FROM disc_submissions ds
                    WHERE ds.target_disc_id IS NOT NULL
                      AND {PUBLIC_DISC_HISTORY_PREDICATE}
                    GROUP BY ds.target_disc_id
                )"
            ),
            join: " LEFT JOIN added_sort ON added_sort.disc_id = d.id",
            expression: "added_sort.sort_value",
        }),
        "modified" => Some(DiscDateSortSql {
            cte: format!(
                "WITH modified_sort AS MATERIALIZED (
                    SELECT ds.target_disc_id AS disc_id,
                           {DISC_HISTORY_MODIFIED_AT_SQL} AS sort_value
                    FROM disc_submissions ds
                    WHERE ds.target_disc_id IS NOT NULL
                      AND {PUBLIC_DISC_HISTORY_PREDICATE}
                    GROUP BY ds.target_disc_id
                )"
            ),
            join: " LEFT JOIN modified_sort ON modified_sort.disc_id = d.id",
            expression: "modified_sort.sort_value",
        }),
        _ => None,
    }
}

pub(crate) fn display_title_sort_sql() -> &'static str {
    "d.display_title_sort_key"
}

pub(crate) fn disc_order_by_sql(
    sort_column: &str,
    sort_expression: &str,
    sort_direction: &str,
) -> String {
    let nulls_clause = match sort_column {
        "added" | "modified" => " NULLS LAST",
        _ => "",
    };
    let secondary_sort = if sort_column == "title" {
        String::new()
    } else {
        format!(", {} {sort_direction}", display_title_sort_sql())
    };

    format!(
        "{sort_expression} {sort_direction}{nulls_clause}{secondary_sort}, d.id {sort_direction}"
    )
}

fn disc_public_date_sql(aggregate: &str) -> String {
    format!(
        "SELECT {aggregate} FROM disc_submissions ds
         WHERE ds.target_disc_id = $1
           AND {PUBLIC_DISC_HISTORY_PREDICATE}"
    )
}

fn disc_added_at_sql() -> String {
    disc_public_date_sql(DISC_HISTORY_ADDED_AT_SQL)
}

fn disc_modified_at_sql() -> String {
    disc_public_date_sql(DISC_HISTORY_MODIFIED_AT_SQL)
}

fn is_horizontal_whitespace(ch: char) -> bool {
    ch.is_whitespace() && ch != '\n' && ch != '\r'
}

pub(crate) fn normalize_ringcode_whitespace(value: &str) -> String {
    let trimmed = value.trim();
    
    let mut out = String::with_capacity(trimmed.len());
    let mut run = String::new();

    for ch in trimmed.chars() {
        if is_horizontal_whitespace(ch) {
            run.push(ch);
            continue;
        }

        if !run.is_empty() {
            if run.chars().count() >= 2 {
                out.push('\t');
            } else {
                out.push_str(&run);
            }
            run.clear();
        }
        out.push(ch);
    }

    if !run.is_empty() {
        if run.chars().count() >= 2 {
            out.push('\t');
        } else {
            out.push_str(&run);
        }
    }

    out
}

const EDITION_USAGE_COUNTS_SQL: &str = "\
SELECT d.system_code,
       btrim(e.edition) AS edition,
       COUNT(DISTINCT d.id)::BIGINT AS edition_count
FROM discs d
CROSS JOIN LATERAL unnest(d.edition) AS e(edition)
WHERE d.status <> 'Disabled'
  AND btrim(e.edition) <> ''
GROUP BY d.system_code, btrim(e.edition)
HAVING COUNT(DISTINCT d.id) >= $1";

const MIN_EDITION_SUGGESTION_USAGE: i64 = 5;

fn to_lf_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn to_crlf_newlines(s: &str) -> String {
    to_lf_newlines(s).replace('\n', "\r\n")
}

fn normalize_newlines(s: &str) -> String {
    to_lf_newlines(s)
}

pub(crate) fn parse_binary_hex_input(text: &str) -> Result<Vec<u8>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }

    let has_offset_prefixes = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .any(|line| line.contains(':'));

    if has_offset_prefixes {
        parse_addressed_hex_dump(text)
    } else {
        parse_raw_hex_input(text)
    }
}

pub(crate) fn parse_dmi_input(
    text: &str,
    required_length: usize,
) -> Result<Option<Vec<u8>>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }

    let mut bytes = parse_binary_hex_input(text).map_err(|error| format!("DMI: {error}"))?;
    if bytes.len() <= 4 {
        return Err("DMI: data beyond the four-byte header is required".into());
    }

    if bytes.len() < required_length {
        return Err(format!("DMI: Requires {required_length} bytes (with 4-byte SCSI header)"));
    }
    bytes.truncate(required_length);

    // Silently ignore zeroed DMI data
    if bytes[4..].iter().all(|byte| *byte == 0) {
        return Ok(None);
    }

    Ok(Some(bytes))
}

pub(crate) fn parse_typed_extras(
    text: &str,
    types: &[crate::services::validation::ExtraFileType],
) -> Result<Vec<DiscExtra>, String> {
    let mut extras: Vec<DiscExtra> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row = index + 1;
        let name = crate::services::validation::validate_rom_line(line, row)?;
        let extension = name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
            .unwrap_or_default();
        let Some(extra_type) = types.iter().find(|t| t.extension == extension) else {
            return Err(format!("line {row}: '{name}' has an unsupported extension"));
        };
        let size: Option<i64> = extract_attr(line, "size").and_then(|s| s.parse().ok());
        if let Some(expected_size) = extra_type.size {
            if size != Some(expected_size) {
                return Err(format!(
                    "line {row}: .{} size must be {}",
                    extra_type.extension, expected_size
                ));
            }
        }
        let size = size.ok_or_else(|| format!("line {row}: size must be a non-negative integer"))?;
        let hash = |attr: &str| extract_attr(line, attr).unwrap_or_default().to_ascii_lowercase();
        let extra = DiscExtra {
            file_type: extra_type.extension.to_string(),
            size,
            crc32: hash("crc"),
            md5: hash("md5"),
            sha1: hash("sha1"),
        };
        if extras.iter().any(|e| {
            e.file_type == extra.file_type
                && e.crc32 == extra.crc32
                && e.md5 == extra.md5
                && e.sha1 == extra.sha1
        }) {
            return Err(format!("line {row}: duplicate entry"));
        }
        extras.push(extra);
    }

    for extra_type in types {
        let count = extras
            .iter()
            .filter(|e| e.file_type == extra_type.extension)
            .count();
        if let Some(max) = extra_type.max_count.filter(|max| count > *max) {
            return Err(format!(
                "at most {max} .{} file(s) allowed",
                extra_type.extension
            ));
        }
    }

    extras.sort_by(|a, b| (&a.file_type, &a.crc32).cmp(&(&b.file_type, &b.crc32)));
    Ok(extras)
}

pub(crate) fn parse_dec_iso_extras(text: &str) -> Result<Vec<DiscExtra>, String> {
    let mut extras = parse_typed_extras(text, crate::services::validation::dec_iso_extra_file_types())?;
    extras.iter_mut().for_each(|extra| extra.file_type = "dec.iso".into());
    Ok(extras)
}

pub(crate) fn format_extras_lines(extras: &[DiscExtra]) -> Vec<String> {
    extras
        .iter()
        .map(|e| {
            let name = if crate::services::validation::is_cd_track_extra_type(&e.file_type) {
                format!("Track {}.bin", e.file_type)
            } else {
                format!("extra.{}", e.file_type)
            };
            format!(
                r#"<rom name="{}" size="{}" crc="{}" md5="{}" sha1="{}" />"#,
                name, e.size, e.crc32, e.md5, e.sha1
            )
        })
        .collect()
}

pub(crate) fn parse_cd_extras(text: &str, normal_track_count: usize) -> Vec<DiscExtra> {
    let mut extras = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let name = extract_attr(line, "name").expect("CD extras were validated");
        let extra_type = crate::services::validation::extract_cd_extra_type(&name)
            .expect("CD extra type was validated");
        let file_type = if crate::services::validation::is_cd_track_extra_type(&extra_type) {
            canonical_cd_extra_type(&extra_type, normal_track_count)
        } else {
            extra_type
        };
        let size = extract_attr(line, "size")
            .and_then(|value| value.parse::<i64>().ok())
            .expect("CD extra size was validated");
        let hash = |attr: &str| {
            extract_attr(line, attr)
                .expect("CD extra hash was validated")
                .to_ascii_lowercase()
        };
        extras.push(DiscExtra {
            file_type,
            size,
            crc32: hash("crc"),
            md5: hash("md5"),
            sha1: hash("sha1"),
        });
    }
    extras.sort_by(|a, b| a.file_type.cmp(&b.file_type));
    extras
}

fn canonical_cd_extra_type(track: &str, normal_track_count: usize) -> String {
    let (marker, session) = track
        .split_once('.')
        .map_or((track, None), |(marker, session)| (marker, Some(session)));
    let marker = match (marker, normal_track_count >= 10) {
        ("0", false) => "0",
        ("0", true) => "00",
        ("A", false) => "A",
        ("A", true) => "AA",
        _ => unreachable!("CD extra track was validated"),
    };

    match session {
        Some(session) => format!(
            "{marker}.{}",
            session
                .parse::<u32>()
                .expect("CD extra session was validated")
        ),
        None => marker.to_string(),
    }
}

pub(crate) fn add_dmi_extra(extras: &mut Vec<DiscExtra>, dmi: &[u8]) -> DiscExtra {
    let mut padded = dmi.get(4..).unwrap_or_default().to_vec();
    padded.resize(2048, 0);
    let (size, crc32, md5, sha1) = compute_file_hashes(&padded);
    let dmi = DiscExtra { file_type: "dmi".into(), size, crc32, md5, sha1 };
    extras.retain(|e| *e != dmi);
    extras.insert(0, dmi.clone());
    dmi
}

pub(crate) fn name_extras<'a>(
    extras: &'a [DiscExtra],
    base_name: &str,
    primary: Option<&DiscExtra>,
) -> Vec<(String, &'a DiscExtra)> {
    extras
        .iter()
        .map(|e| {
            let shared = primary != Some(e)
                && extras.iter().filter(|o| o.file_type == e.file_type).count() > 1;
            let name = if crate::services::validation::is_cd_track_extra_type(&e.file_type) {
                format!("{base_name} (Track {}).bin", e.file_type)
            } else if shared {
                format!("{base_name} ({}).{}", e.crc32, e.file_type)
            } else {
                format!("{base_name}.{}", e.file_type)
            };
            (name, e)
        })
        .collect()
}

fn parse_addressed_hex_dump(text: &str) -> Result<Vec<u8>, String> {
    let mut result = Vec::new();
    for (line_num, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row = line_num + 1;
        let colon_pos = match line.find(':') {
            Some(pos) => pos,
            None => return Err(format!("line {row}: missing offset:colon prefix")),
        };
        let offset_part = line[..colon_pos].trim();
        if offset_part.is_empty() || !offset_part.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("line {row}: invalid hex offset '{offset_part}'"));
        }
        let after_colon = &line[colon_pos + 1..];
        let trimmed = after_colon.trim_start();
        let hex_part = match trimmed.find("   ") {
            Some(pos) => &trimmed[..pos],
            None => trimmed,
        };
        let mut line_bytes = 0usize;
        for token in hex_part.split_whitespace() {
            if token.len() != 2 {
                return Err(format!("line {row}: invalid hex token '{token}'"));
            }
            let byte = u8::from_str_radix(token, 16)
                .map_err(|_| format!("line {row}: invalid hex byte '{token}'"))?;
            result.push(byte);
            line_bytes += 1;
        }
        if line_bytes == 0 {
            return Err(format!("line {row}: no hex bytes found"));
        }
    }
    if result.is_empty() {
        return Err("no hex data found".into());
    }
    Ok(result)
}

fn parse_raw_hex_input(text: &str) -> Result<Vec<u8>, String> {
    let mut hex = String::new();
    for (line_num, line) in text.lines().enumerate() {
        let row = line_num + 1;
        for ch in line.chars() {
            if ch.is_ascii_whitespace() {
                continue;
            }
            if !ch.is_ascii_hexdigit() {
                return Err(format!("line {row}: invalid raw hex character '{ch}'"));
            }
            hex.push(ch);
        }
    }

    if hex.is_empty() {
        return Err("no hex data found".into());
    }
    if hex.len() % 2 != 0 {
        return Err("raw hex data must contain an even number of hexadecimal digits".into());
    }

    let mut result = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks_exact(2) {
        let token = std::str::from_utf8(pair)
            .map_err(|_| "raw hex data contains invalid UTF-8".to_string())?;
        let byte =
            u8::from_str_radix(token, 16).map_err(|_| format!("invalid hex byte '{token}'"))?;
        result.push(byte);
    }
    Ok(result)
}

/// Ring code text as shown on disc view and in the disc edit form: each tab
/// becomes 4 spaces. Saving collapses runs of 2+ spaces back into a tab.
pub(crate) fn ring_display_value(value: &str) -> String {
    value.replace('\t', "    ")
}

/// Size of the PVD/SFSVD hex dump redumper prints and the edit form expects.
pub(crate) const PVD_DISPLAY_SIZE: usize = 96;

#[derive(Clone, Copy)]
pub(crate) struct PvdLayout {
    pub(crate) dump_offset: usize,
    pub(crate) date_offset: usize,
    pub(crate) date_field_size: usize,
}

impl PvdLayout {
    pub(crate) fn is_high_sierra(self) -> bool {
        self.date_field_size == HIGH_SIERRA_PVD_LAYOUT.date_field_size
    }

    pub(crate) fn stored_size(self) -> usize {
        self.date_offset + 4 * self.date_field_size
    }

    /// Stored bytes zero-padded to the 96-byte dump redumper prints for PVD/SFSVD.
    pub(crate) fn display_bytes(self, data: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; PVD_DISPLAY_SIZE];
        let copy_len = data.len().min(self.stored_size());
        buf[..copy_len].copy_from_slice(&data[..copy_len]);
        buf
    }
}

const ISO9660_PVD_LAYOUT: PvdLayout = PvdLayout {
    dump_offset: 0x0320,
    date_offset: 13,
    date_field_size: 17,
};
const HIGH_SIERRA_PVD_LAYOUT: PvdLayout = PvdLayout {
    dump_offset: 0x0310,
    date_offset: 6,
    date_field_size: 16,
};

pub(crate) fn pvd_layout(data: &[u8]) -> PvdLayout {
    if data.len() == HIGH_SIERRA_PVD_LAYOUT.stored_size() {
        HIGH_SIERRA_PVD_LAYOUT
    } else {
        ISO9660_PVD_LAYOUT
    }
}

/// Address of the first row of a hex dump ("0320 : ..."), if it has one.
pub(crate) fn hex_dump_first_offset(text: &str) -> Option<usize> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| line.split_once(':'))
        .and_then(|(offset, _)| usize::from_str_radix(offset.trim(), 16).ok())
}

/// Two PVD hex dumps are equal when the bytes that get stored are equal;
/// padding and bytes outside the stored range are ignored.
pub(crate) fn pvd_values_equal(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    match (a.as_str(), b.as_str()) {
        (Some(a), Some(b)) => {
            matches!((parse_pvd_hex_dump(a), parse_pvd_hex_dump(b)), (Ok(a), Ok(b)) if a == b)
        }
        _ => false,
    }
}

pub(crate) fn pvd_input_layout(text: &str, data: &[u8]) -> (PvdLayout, usize) {
    match hex_dump_first_offset(text) {
        Some(0x0309) => return (HIGH_SIERRA_PVD_LAYOUT, 7),
        Some(0x0310) => return (HIGH_SIERRA_PVD_LAYOUT, 0),
        Some(0x0320) => return (ISO9660_PVD_LAYOUT, 0),
        _ => {}
    }

    let high_sierra_size = HIGH_SIERRA_PVD_LAYOUT.stored_size();
    if data.len() == high_sierra_size {
        return (HIGH_SIERRA_PVD_LAYOUT, 0);
    }

    if data.len() < high_sierra_size || data.len() >= ISO9660_PVD_LAYOUT.stored_size() {
        return (ISO9660_PVD_LAYOUT, 0);
    }

    if data.len() >= high_sierra_size
        && data
            .get(HIGH_SIERRA_PVD_LAYOUT.date_offset..high_sierra_size)
            .is_some_and(|dates| dates.iter().all(|byte| byte.is_ascii_digit()))
    {
        return (HIGH_SIERRA_PVD_LAYOUT, 0);
    }

    if data.len() >= high_sierra_size + 7
        && data
            .get(HIGH_SIERRA_PVD_LAYOUT.date_offset + 7..high_sierra_size + 7)
            .is_some_and(|dates| dates.iter().all(|byte| byte.is_ascii_digit()))
    {
        return (HIGH_SIERRA_PVD_LAYOUT, 7);
    }

    (ISO9660_PVD_LAYOUT, 0)
}

pub(crate) fn parse_pvd_hex_dump(text: &str) -> Result<Vec<u8>, String> {
    let result = parse_binary_hex_input(text)?;
    let (layout, skip) = pvd_input_layout(text, &result);
    let stored_size = layout.stored_size();
    let required_size = skip + stored_size;
    if result.len() < required_size {
        return Err(format!(
            "must be at least {required_size} bytes, got {} bytes",
            result.len()
        ));
    }
    Ok(result[skip..required_size].to_vec())
}

fn parse_text_array(val: &serde_json::Value) -> Vec<String> {
    if let Some(arr) = val.as_array() {
        arr.iter()
            .filter_map(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else if let Some(s) = val.as_str() {
        s.split(',')
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect()
    } else {
        Vec::new()
    }
}

fn parse_hex_text_bytes_for(field_name: &str, val: Option<&str>) -> AppResult<Option<Vec<u8>>> {
    let Some(raw) = val else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::BadRequest(format!(
            "{field_name} must contain only hexadecimal characters"
        )));
    }
    if trimmed.len() % 2 != 0 {
        return Err(AppError::BadRequest(format!(
            "{field_name} must contain an even number of hexadecimal characters"
        )));
    }
    let mut bytes = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().chunks_exact(2) {
        let token = std::str::from_utf8(pair)
            .map_err(|_| AppError::BadRequest(format!("{field_name} contains invalid UTF-8")))?;
        let byte = u8::from_str_radix(token, 16).map_err(|_| {
            AppError::BadRequest(format!("{field_name} contains invalid hex bytes"))
        })?;
        bytes.push(byte);
    }
    Ok(Some(bytes))
}

fn parse_universal_hash_bytes(val: Option<&str>) -> AppResult<Option<Vec<u8>>> {
    let bytes = parse_hex_text_bytes_for("universal_hash", val)?;
    if let Some(bytes) = &bytes {
        if bytes.len() != 20 {
            return Err(AppError::BadRequest(
                "universal_hash must be 40 hexadecimal characters".into(),
            ));
        }
    }
    Ok(bytes)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct EditionUsageCount {
    pub system_code: String,
    pub edition: String,
    pub edition_count: i64,
}

#[derive(Clone)]
pub struct EditionSuggestionsCache {
    inner: Arc<RwLock<CachedEditionSuggestions>>,
    ttl: Duration,
}

#[derive(Default)]
struct CachedEditionSuggestions {
    loaded_at: Option<Instant>,
    suggestions: BTreeMap<String, Vec<String>>,
}

impl EditionSuggestionsCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            inner: Arc::new(RwLock::new(CachedEditionSuggestions::default())),
            ttl,
        }
    }

    pub async fn get(&self, pool: &PgPool) -> AppResult<BTreeMap<String, Vec<String>>> {
        let now = Instant::now();
        {
            let cached = self.inner.read().await;
            if cached.is_fresh(now, self.ttl) {
                return Ok(cached.suggestions.clone());
            }
        }

        let stale = {
            let cached = self.inner.read().await;
            if cached.loaded_at.is_some() {
                Some(cached.suggestions.clone())
            } else {
                None
            }
        };

        let suggestions = match fetch_edition_suggestion_map(pool).await {
            Ok(suggestions) => suggestions,
            Err(err) => {
                if let Some(stale) = stale {
                    tracing::warn!(
                        "Failed to refresh edition suggestions; using stale cache: {err}"
                    );
                    return Ok(stale);
                }
                return Err(err);
            }
        };

        let mut cached = self.inner.write().await;
        cached.loaded_at = Some(Instant::now());
        cached.suggestions = suggestions.clone();
        Ok(suggestions)
    }
}

impl CachedEditionSuggestions {
    fn is_fresh(&self, now: Instant, ttl: Duration) -> bool {
        self.loaded_at
            .map(|loaded_at| now.duration_since(loaded_at) < ttl)
            .unwrap_or(false)
    }
}

pub(crate) async fn fetch_edition_suggestion_map(
    pool: &PgPool,
) -> AppResult<BTreeMap<String, Vec<String>>> {
    let usage_counts: Vec<EditionUsageCount> = sqlx::query_as(EDITION_USAGE_COUNTS_SQL)
        .bind(MIN_EDITION_SUGGESTION_USAGE)
        .fetch_all(pool)
        .await?;

    Ok(build_edition_suggestion_map(&usage_counts))
}

pub(crate) fn build_edition_suggestion_map(
    usage_counts: &[EditionUsageCount],
) -> BTreeMap<String, Vec<String>> {
    let mut grouped: BTreeMap<&str, Vec<&EditionUsageCount>> = BTreeMap::new();

    for usage in usage_counts {
        let edition = usage.edition.trim();
        if edition.is_empty() {
            continue;
        }
        grouped
            .entry(usage.system_code.as_str())
            .or_default()
            .push(usage);
    }

    grouped
        .into_iter()
        .filter_map(|(system_code, mut usages)| {
            usages.sort_by(|a, b| {
                (!a.edition.trim().eq_ignore_ascii_case("Original"))
                    .cmp(&!b.edition.trim().eq_ignore_ascii_case("Original"))
                    .then_with(|| a.edition.to_lowercase().cmp(&b.edition.to_lowercase()))
                    .then_with(|| a.edition.cmp(&b.edition))
            });
            let suggestions: Vec<String> = usages
                .into_iter()
                .map(|usage| usage.edition.trim().to_string())
                .collect();

            if suggestions.is_empty() {
                None
            } else {
                Some((system_code.to_string(), suggestions))
            }
        })
        .collect()
}

pub fn can_view_disc_status(status: DiscStatus, can_view_disabled_discs: bool) -> bool {
    can_view_disabled_discs || status != DiscStatus::Disabled
}

pub fn ensure_disc_status_visible(
    status: DiscStatus,
    can_view_disabled_discs: bool,
) -> AppResult<()> {
    if can_view_disc_status(status, can_view_disabled_discs) {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

pub async fn get_disc_status(pool: &PgPool, disc_id: i32) -> AppResult<DiscStatus> {
    sqlx::query_scalar("SELECT status FROM discs WHERE id = $1")
        .bind(disc_id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)
}

pub async fn ensure_disc_id_visible(
    pool: &PgPool,
    disc_id: i32,
    can_view_disabled_discs: bool,
) -> AppResult<()> {
    let status = get_disc_status(pool, disc_id).await?;
    ensure_disc_status_visible(status, can_view_disabled_discs)
}

fn parse_comma_separated(s: &str) -> Vec<String> {
    let mut out: Vec<String> = s
        .split(',')
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect();
    out.sort_by(|a, b| cmp_case_insensitive_then_exact(a, b));
    out.dedup();
    out
}

fn normalize_comma_separated(s: &str) -> String {
    parse_comma_separated(s).join(", ")
}

fn norm_cmp_str(s: &str) -> String {
    s.trim().to_lowercase()
}

fn cmp_case_insensitive_then_exact(a: &str, b: &str) -> Ordering {
    let a = a.trim();
    let b = b.trim();
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

fn json_field_norm(entry: &serde_json::Value, key: &str) -> String {
    entry
        .get(key)
        .and_then(|v| v.as_str())
        .map(norm_cmp_str)
        .unwrap_or_default()
}

fn json_layer_field_value<'a>(layer: &'a serde_json::Value, key: &str) -> &'a str {
    layer.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

fn cmp_ring_entry_layers_json(
    a: &serde_json::Value,
    b: &serde_json::Value,
    max_layers: usize,
) -> Ordering {
    let a_layers = a["layers"].as_array().cloned().unwrap_or_default();
    let b_layers = b["layers"].as_array().cloned().unwrap_or_default();
    for idx in 0..max_layers {
        let a_layer = a_layers
            .get(idx)
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let b_layer = b_layers
            .get(idx)
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));

        let by_mc = cmp_case_insensitive_then_exact(
            json_layer_field_value(&a_layer, "mastering_code"),
            json_layer_field_value(&b_layer, "mastering_code"),
        );
        if by_mc != Ordering::Equal {
            return by_mc;
        }

        let by_ms = cmp_case_insensitive_then_exact(
            json_layer_field_value(&a_layer, "mastering_sid"),
            json_layer_field_value(&b_layer, "mastering_sid"),
        );
        if by_ms != Ordering::Equal {
            return by_ms;
        }
    }

    let by_offset = json_field_norm(a, "offset_value").cmp(&json_field_norm(b, "offset_value"));
    if by_offset != Ordering::Equal {
        return by_offset;
    }
    let by_offset_extra =
        json_field_norm(a, "offset_extra_value").cmp(&json_field_norm(b, "offset_extra_value"));
    if by_offset_extra != Ordering::Equal {
        return by_offset_extra;
    }
    let by_sample = json_field_norm(a, "sample_start").cmp(&json_field_norm(b, "sample_start"));
    if by_sample != Ordering::Equal {
        return by_sample;
    }
    let by_comment = cmp_case_insensitive_then_exact(
        a.get("comment").and_then(|v| v.as_str()).unwrap_or(""),
        b.get("comment").and_then(|v| v.as_str()).unwrap_or(""),
    );
    if by_comment != Ordering::Equal {
        return by_comment;
    }

    let a_id = a.get("id").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
    let b_id = b.get("id").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
    a_id.cmp(&b_id)
}

fn layer_field_value<'a>(layer: Option<&'a DiscRingCodeLayer>, key: &str) -> &'a str {
    match (layer, key) {
        (Some(l), "mastering_code") => l.mastering_code.as_deref().unwrap_or(""),
        (Some(l), "mastering_sid") => l.mastering_sid.as_deref().unwrap_or(""),
        _ => "",
    }
}

pub fn sort_ring_entry_views(entries: &mut [RingEntryView], max_layers: usize) {
    entries.sort_by(|a, b| {
        for idx in 0..max_layers {
            let a_layer = a.layers.iter().find(|l| l.layer == idx as i32);
            let b_layer = b.layers.iter().find(|l| l.layer == idx as i32);

            let by_mc = cmp_case_insensitive_then_exact(
                layer_field_value(a_layer, "mastering_code"),
                layer_field_value(b_layer, "mastering_code"),
            );
            if by_mc != Ordering::Equal {
                return by_mc;
            }

            let by_ms = cmp_case_insensitive_then_exact(
                layer_field_value(a_layer, "mastering_sid"),
                layer_field_value(b_layer, "mastering_sid"),
            );
            if by_ms != Ordering::Equal {
                return by_ms;
            }
        }

        let by_offset = a
            .offset_value
            .map(|v| v.to_string())
            .unwrap_or_default()
            .cmp(&b.offset_value.map(|v| v.to_string()).unwrap_or_default());
        if by_offset != Ordering::Equal {
            return by_offset;
        }
        let by_offset_extra = a
            .offset_extra_value
            .map(|v| v.to_string())
            .unwrap_or_default()
            .cmp(
                &b.offset_extra_value
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            );
        if by_offset_extra != Ordering::Equal {
            return by_offset_extra;
        }
        let by_sample = a
            .sample_data_start
            .map(|v| v.to_string())
            .unwrap_or_default()
            .cmp(
                &b.sample_data_start
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            );
        if by_sample != Ordering::Equal {
            return by_sample;
        }
        let by_comment = cmp_case_insensitive_then_exact(
            a.comment.as_deref().unwrap_or(""),
            b.comment.as_deref().unwrap_or(""),
        );
        if by_comment != Ordering::Equal {
            return by_comment;
        }
        a.id.cmp(&b.id)
    });
}

pub fn sort_ring_codes_json(entries: &mut [serde_json::Value], max_layers: usize) {
    entries.sort_by(|a, b| cmp_ring_entry_layers_json(a, b, max_layers));
}

pub async fn get_all_systems(pool: &PgPool) -> AppResult<Vec<System>> {
    let mut systems: Vec<System> = sqlx::query_as(
        "SELECT * FROM systems
         ORDER BY LOWER(CONCAT_WS(' ', NULLIF(manufacturer, ''), name))",
    )
    .fetch_all(pool)
    .await?;
    let rows: Vec<(String, String, i32)> = sqlx::query_as(
        "SELECT system_code, media_type_code, dmi_length FROM system_media_dmi",
    )
    .fetch_all(pool)
    .await?;
    for (system_code, media_code, length) in rows {
        if let Some(system) = systems.iter_mut().find(|s| s.code == system_code) {
            system.dmi_lengths.insert(media_code, length);
        }
    }
    Ok(systems)
}

pub async fn get_system(pool: &PgPool, code: &str) -> AppResult<System> {
    let mut system: System = sqlx::query_as("SELECT * FROM systems WHERE code = $1")
        .bind(code)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)?;
    let rows: Vec<(String, i32)> = sqlx::query_as(
        "SELECT media_type_code, dmi_length FROM system_media_dmi WHERE system_code = $1",
    )
    .bind(code)
    .fetch_all(pool)
    .await?;
    system.dmi_lengths.extend(rows);
    Ok(system)
}

pub async fn list_dumped_discs(
    pool: &PgPool,
    user_id: i32,
    system_code: Option<&str>,
    with_cue: bool,
) -> AppResult<Vec<(String, String, Option<String>)>> {
    type Row = (String, Option<String>, Option<String>, Option<String>, Vec<String>, Vec<String>, Option<String>, String);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT d.title, d.disc_number, d.disc_title, d.filename_suffix,
                ARRAY(SELECT r.name::TEXT FROM disc_regions dr JOIN regions r ON r.code = dr.region_code
                      WHERE dr.disc_id = d.id ORDER BY r.sort_order),
                ARRAY(SELECT l.code::TEXT FROM disc_languages dl JOIN languages l ON l.code = dl.language_code
                      WHERE dl.disc_id = d.id ORDER BY l.sort_order),
                CASE WHEN $3 THEN d.cue END,
                d.system_code
         FROM discs d
         WHERE EXISTS (SELECT 1 FROM disc_dumpers dd WHERE dd.disc_id = d.id AND dd.user_id = $1)
           AND ($2::TEXT IS NULL OR d.system_code = $2)
           AND d.status NOT IN ('Disabled', 'Questionable')
           AND (NOT $3 OR d.cue <> '')",
    )
    .bind(user_id)
    .bind(system_code)
    .bind(with_cue)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Err(AppError::NotFound);
    }

    let mut discs: Vec<_> = rows
        .into_iter()
        .map(|(title, number, disc_title, suffix, regions, languages, cue, system)| {
            let name = build_rom_base_name(&title, &regions, &languages, number.as_deref(), disc_title.as_deref(), suffix.as_deref());
            (system, name, cue)
        })
        .collect();
    discs.sort_by_key(|(_, name, _)| name.to_lowercase());
    Ok(discs)
}

const MEDIA_TYPE_FOR_SYSTEM_SQL: &str = "SELECT mt.code, mt.name, mt.layer_count, mt.pic, mt.rom_extension, mt.has_dummy_layer, mt.has_ss, mt.dmi,
            COALESCE(sm.dmi_length, 2052) AS dmi_length,
            sm.trailer AS dmi_trailer
     FROM media_types mt
     LEFT JOIN system_media_dmi sm ON sm.system_code = $2 AND sm.media_type_code = mt.code
     WHERE mt.code = $1";

async fn enrich_media_type(pool: &PgPool, disc: &mut Disc) -> AppResult<()> {
    let row: MediaTypeRow = sqlx::query_as(
        MEDIA_TYPE_FOR_SYSTEM_SQL,
    )
    .bind(disc.media_type.code())
    .bind(&disc.system_code)
    .fetch_one(pool)
    .await?;
    disc.media_type = row.into();
    Ok(())
}

pub(crate) fn include_base_languages(language_codes: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for code in language_codes
        .into_iter()
        .map(|code| code.trim().to_string())
        .filter(|code| !code.is_empty())
    {
        if let Some((base, variant)) = code.split_once('-') {
            if !base.is_empty()
                && !variant.is_empty()
                && !normalized
                    .iter()
                    .any(|selected: &String| selected.as_str() == base)
            {
                normalized.push(base.to_string());
            }
        }
        if !normalized.iter().any(|selected| selected == &code) {
            normalized.push(code);
        }
    }
    normalized
}

pub async fn get_disc_detail(pool: &PgPool, disc_id: i32) -> AppResult<DiscDetail> {
    let mut disc: Disc = sqlx::query_as("SELECT * FROM discs WHERE id = $1")
        .bind(disc_id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound)?;
    enrich_media_type(pool, &mut disc).await?;

    let system = get_system(pool, &disc.system_code).await?;

    let regions: Vec<Region> = sqlx::query_as(
        "SELECT r.* FROM regions r
         JOIN disc_regions dr ON dr.region_code = r.code
         WHERE dr.disc_id = $1 ORDER BY r.sort_order",
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    let languages: Vec<Language> = sqlx::query_as(
        "SELECT TRIM(l.code)::TEXT AS code, l.name, l.flag_code, l.sort_order, NULL::TEXT AS base_code
         FROM languages l
         JOIN disc_languages dl ON dl.language_code = l.code
         WHERE dl.disc_id = $1
         UNION ALL
         SELECT TRIM(l.code)::TEXT || '-' || TRIM(lv.code)::TEXT AS code,
                lv.name, lv.flag_code, l.sort_order, TRIM(l.code)::TEXT AS base_code
         FROM language_variants lv
         JOIN disc_language_variants dlv
           ON dlv.language_code = lv.language_code AND dlv.variant_code = lv.code
         JOIN languages l ON l.code = lv.language_code
         WHERE dlv.disc_id = $1
         ORDER BY sort_order, code",
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    let tags: Vec<String> = sqlx::query_scalar(
        "SELECT t.name FROM tags t
         JOIN disc_tags dt ON dt.tag_id = t.id
         WHERE dt.disc_id = $1
         ORDER BY LOWER(t.name), t.name",
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    let ring_entries: Vec<DiscRingCodeEntry> =
        sqlx::query_as("SELECT * FROM disc_ring_code_entries WHERE disc_id = $1 ORDER BY id")
            .bind(disc_id)
            .fetch_all(pool)
            .await?;

    let mut ring_views = Vec::new();
    for entry in &ring_entries {
        let layers: Vec<DiscRingCodeLayer> = sqlx::query_as(
            "SELECT * FROM disc_ring_code_layers WHERE entry_id = $1 ORDER BY layer",
        )
        .bind(entry.id)
        .fetch_all(pool)
        .await?;
        ring_views.push(RingEntryView {
            id: entry.id,
            offset_value: entry.offset_value,
            offset_extra_value: entry.offset_extra_value,
            sample_data_start: entry.sample_data_start,
            comment: entry.comment.clone(),
            cue_variant: entry.cue_variant.clone(),
            layers,
        });
    }

    let files: Vec<File> = sqlx::query_as(
        "SELECT * FROM files WHERE disc_id = $1 ORDER BY CAST(track_number AS INTEGER) NULLS LAST, track_number NULLS LAST"
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    let extras: Vec<DiscExtra> = sqlx::query_as(
        "SELECT file_type, size, crc32, md5, sha1 FROM disc_extras WHERE disc_id = $1 ORDER BY file_type, crc32",
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    let dumpers: Vec<DumperInfo> = sqlx::query_as(
        "SELECT u.id AS user_id,
                u.username
         FROM disc_dumpers dd
         JOIN users u ON u.id = dd.user_id
         WHERE dd.disc_id = $1
         ORDER BY dd.position",
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    let disc_submission_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM disc_submissions
         WHERE target_disc_id = $1
           AND submission_type = 'Disc'",
    )
    .bind(disc_id)
    .fetch_one(pool)
    .await?;

    let added_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(&disc_added_at_sql())
        .bind(disc_id)
        .fetch_one(pool)
        .await?;

    let modified_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar(&disc_modified_at_sql())
            .bind(disc_id)
            .fetch_one(pool)
            .await?;

    let sector_ranges: Vec<ProtectionRange> = sqlx::query_as(
        "SELECT lower(r)::INT AS range_start, upper(r)::INT AS range_end \
         FROM discs, unnest(sector_ranges) AS r WHERE id = $1 ORDER BY lower(r)",
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    let bca_mastering: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM disc_bca_mastering WHERE disc_id = $1 ORDER BY SUBSTRING(data FROM 10)",
    )
    .bind(disc_id)
    .fetch_all(pool)
    .await?;

    sort_ring_entry_views(&mut ring_views, disc.media_type.max_layers() as usize);

    Ok(DiscDetail {
        disc,
        system,
        regions,
        languages,
        tags,
        ring_entries: ring_views,
        files,
        extras,
        dumpers,
        disc_submission_count,
        sector_ranges,
        bca_mastering,
        added_at,
        modified_at,
    })
}

#[derive(sqlx::FromRow)]
struct DiscDataCapabilitiesRow {
    has_sbi: bool,
    has_extras: bool,
    has_dec_iso: bool,
    has_ss: bool,
    rom_extension: String,
}

struct DiscDataCapabilities {
    has_sbi: bool,
    has_extras: bool,
    has_dec_iso: bool,
    has_ss: bool,
    media_is_cd: bool,
}

async fn disc_data_capabilities(
    conn: &mut PgConnection,
    disc_id: i32,
    system_code: Option<&str>,
    media_type: Option<&str>,
) -> AppResult<DiscDataCapabilities> {
    let row: Option<DiscDataCapabilitiesRow> = sqlx::query_as(
        "SELECT s.has_sbi, s.has_extras, s.has_dec_iso, mt.has_ss, mt.rom_extension
         FROM discs d
         JOIN systems s ON s.code = COALESCE($2, d.system_code)
         JOIN media_types mt ON mt.code = COALESCE($3, d.media_type_code)
         WHERE d.id = $1",
    )
    .bind(disc_id)
    .bind(system_code)
    .bind(media_type)
    .fetch_optional(&mut *conn)
    .await?;

    Ok(row.map_or(
        DiscDataCapabilities {
            has_sbi: false,
            has_extras: false,
            has_dec_iso: false,
            has_ss: false,
            media_is_cd: false,
        },
        |row| DiscDataCapabilities {
            has_sbi: row.has_sbi && is_cd_rom_extension(&row.rom_extension),
            has_extras: row.has_extras,
            has_dec_iso: row.has_dec_iso,
            has_ss: row.has_ss,
            media_is_cd: is_cd_rom_extension(&row.rom_extension),
        },
    ))
}

pub async fn update_disc(
    conn: &mut PgConnection,
    disc_id: i32,
    data: &serde_json::Value,
) -> AppResult<()> {
    let title = data["title"].as_str().unwrap_or_default();
    let system_code = data["system_code"].as_str();
    let media_type = data["media_type"].as_str();
    let title_foreign = data["title_foreign"].as_str().filter(|s| !s.is_empty());
    let title_alternative = data["title_alternative"].as_str().filter(|s| !s.is_empty());
    let disc_title = data["disc_title"].as_str().filter(|s| !s.is_empty());
    let disc_title_foreign = data["disc_title_foreign"].as_str().filter(|s| !s.is_empty());
    let disc_number = data["disc_number"].as_str().filter(|s| !s.is_empty());
    let filename_suffix = data["filename_suffix"].as_str().filter(|s| !s.is_empty());
    let serial = parse_text_array(&data["serial"]);
    let category = data["category"].as_str().unwrap_or("Games");
    let version = data["version"].as_str().filter(|s| !s.is_empty());
    let edition = parse_text_array(&data["edition"]);
    let mut edition_foreign = data["edition_foreign"]
        .as_array()
        .map(|values| {
            values
                .iter()
                .map(|value| value.as_str().unwrap_or_default().trim().to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    edition_foreign.resize(edition.len(), String::new());
    let barcode = parse_text_array(&data["barcode"]);
    let comments = data["comments"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty());
    let contents = data["contents"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty());
    let protection = data["protection"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty());
    let capabilities = disc_data_capabilities(
        &mut *conn,
        disc_id,
        system_code.filter(|s| !s.trim().is_empty()),
        media_type.filter(|s| !s.trim().is_empty()),
    )
    .await?;
    let sbi = if capabilities.has_sbi {
        data["sbi"]
            .as_str()
            .map(normalize_newlines)
            .map(|value| normalize_sbi_hex_case(&value))
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let universal_hash = parse_universal_hash_bytes(data["universal_hash"].as_str())?;
    let error_count = data["error_count"].as_i64().map(|v| v as i32);
    let exe_date = data["exe_date"].as_str().filter(|s| !s.is_empty());
    let internal_serial = data["internal_serial"].as_str().filter(|s| !s.is_empty());
    let volume_label = data["volume_label"].as_str().filter(|s| !s.is_empty());
    let edc = data["edc"].as_bool().unwrap_or(false);
    let pvd = data["pvd"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty())
        .map(|s| parse_pvd_hex_dump(&s).map_err(|e| AppError::BadRequest(format!("PVD: {e}"))))
        .transpose()?;
    let pic = data["pic"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty())
        .map(|s| parse_binary_hex_input(&s).map_err(|e| AppError::BadRequest(format!("PIC: {e}"))))
        .transpose()?;
    let dmi_length: i32 = sqlx::query_scalar(
        "SELECT sm.dmi_length
         FROM discs d
         JOIN system_media_dmi sm ON sm.system_code = COALESCE($2, d.system_code)
                                 AND sm.media_type_code = COALESCE($3, d.media_type_code)
         WHERE d.id = $1",
    )
    .bind(disc_id)
    .bind(system_code.filter(|s| !s.trim().is_empty()))
    .bind(media_type.filter(|s| !s.trim().is_empty()))
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or(FULL_DMI_LENGTH);
    let dmi = data["dmi"]
        .as_str()
        .map(|s| parse_dmi_input(s, dmi_length.max(0) as usize))
        .transpose()
        .map_err(|e| AppError::BadRequest(e))?
        .flatten();
    let bca = data["bca"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty())
        .map(|s| parse_binary_hex_input(&s).map_err(|e| AppError::BadRequest(format!("BCA: {e}"))))
        .transpose()?;
    let header = data["header"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty())
        .map(|s| {
            parse_binary_hex_input(&s).map_err(|e| AppError::BadRequest(format!("Header: {e}")))
        })
        .transpose()?;
    let cue = data["cuesheet"]
        .as_str()
        .map(normalize_newlines)
        .filter(|s| !s.is_empty());
    let layerbreaks: Option<Vec<i32>> = if let Some(arr) = data["layerbreaks"].as_array() {
        let v: Vec<i32> = arr
            .iter()
            .filter_map(|x| x.as_i64().map(|n| n as i32))
            .collect();
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    } else {
        None
    };
    let status = match data["status"].as_str().unwrap_or("Unverified") {
        "Disabled" => "Disabled",
        "Questionable" => "Questionable",
        "Verified" => "Verified",
        _ => "Unverified",
    };

    sqlx::query(
        "UPDATE discs SET title = $1,
         system_code = COALESCE($2, system_code),
         media_type_code = COALESCE($3, media_type_code),
         category_id = (SELECT id FROM categories WHERE name = $4),
         title_foreign = $5, disc_title = $6, disc_number = $7,
         filename_suffix = $8,
         serial = $9, version = $10, edition = $11, barcode = $12,
         comments = $13, contents = $14,
         error_count = $15, exe_date = $16, edc = $17,
         layerbreaks = $18,
         pvd = $19, pic = $20, dmi = $21, bca = $22, header = $23,
         protection = $24, sbi = $25,
         universal_hash = $26,
         cue = $27,
         status = $28::disc_status_enum,
         disc_title_foreign = $30,
         internal_serial = $31, volume_label = $32,
         edition_foreign = $33,
         title_alternative = $34
         WHERE id = $29",
    )
    .bind(title) // $1
    .bind(system_code) // $2
    .bind(media_type) // $3
    .bind(category) // $4
    .bind(title_foreign) // $5
    .bind(disc_title) // $6
    .bind(disc_number) // $7
    .bind(filename_suffix) // $8
    .bind(&serial) // $9
    .bind(version) // $10
    .bind(&edition) // $11
    .bind(&barcode) // $12
    .bind(comments) // $13
    .bind(contents) // $14
    .bind(error_count) // $15
    .bind(exe_date) // $16
    .bind(edc) // $17
    .bind(&layerbreaks) // $18
    .bind(&pvd) // $19
    .bind(&pic) // $20
    .bind(&dmi) // $21
    .bind(&bca) // $22
    .bind(&header) // $23
    .bind(protection) // $24
    .bind(sbi) // $25
    .bind(&universal_hash) // $26
    .bind(&cue) // $27
    .bind(status) // $28
    .bind(disc_id) // $29
    .bind(disc_title_foreign) // $30
    .bind(internal_serial) // $31
    .bind(volume_label) // $32
    .bind(&edition_foreign) // $33
    .bind(title_alternative) // $34
    .execute(&mut *conn)
    .await?;

    // Sector ranges (INT4RANGE[] needs special handling)
    if let Some(ranges) = data["sector_ranges"].as_array() {
        if ranges.is_empty() {
            sqlx::query("UPDATE discs SET sector_ranges = NULL WHERE id = $1")
                .bind(disc_id)
                .execute(&mut *conn)
                .await?;
        } else {
            let range_strs: Vec<String> = ranges
                .iter()
                .filter_map(|r| {
                    let start = r["start"].as_i64()?;
                    let end = r["end"].as_i64()?;
                    Some(format!("\"[{},{})\"", start, end))
                })
                .collect();
            let array_literal = format!("{{{}}}", range_strs.join(","));
            sqlx::query("UPDATE discs SET sector_ranges = $1::INT4RANGE[] WHERE id = $2")
                .bind(&array_literal)
                .bind(disc_id)
                .execute(&mut *conn)
                .await?;
        }
    }

    // Regions
    sqlx::query("DELETE FROM disc_regions WHERE disc_id = $1")
        .bind(disc_id)
        .execute(&mut *conn)
        .await?;
    if let Some(regions) = data["regions"].as_array() {
        for r in regions {
            if let Some(rcode) = r.as_str() {
                sqlx::query(
                    "INSERT INTO disc_regions (disc_id, region_code) VALUES ($1, $2)
                     ON CONFLICT DO NOTHING",
                )
                .bind(disc_id)
                .bind(rcode)
                .execute(&mut *conn)
                .await?;
            }
        }
    }

    // Languages
    sqlx::query("DELETE FROM disc_languages WHERE disc_id = $1")
        .bind(disc_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM disc_language_variants WHERE disc_id = $1")
        .bind(disc_id)
        .execute(&mut *conn)
        .await?;
    if let Some(langs) = data["languages"].as_array() {
        let selected_language_codes = include_base_languages(
            langs
                .iter()
                .filter_map(|lang| lang.as_str().map(str::to_string))
                .collect(),
        );
        let mut language_codes = Vec::new();
        let mut variant_codes = Vec::new();
        for code in selected_language_codes {
            if let Some((language_code, variant_code)) = code.split_once('-') {
                variant_codes.push((language_code.to_string(), variant_code.to_string()));
            } else {
                language_codes.push(code);
            }
        }
        for lcode in language_codes {
            sqlx::query(
                "INSERT INTO disc_languages (disc_id, language_code) VALUES ($1, $2)
                 ON CONFLICT DO NOTHING",
            )
            .bind(disc_id)
            .bind(lcode)
            .execute(&mut *conn)
            .await?;
        }
        for (language_code, variant_code) in variant_codes {
            sqlx::query(
                "INSERT INTO disc_language_variants (disc_id, language_code, variant_code)
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(disc_id)
            .bind(language_code)
            .bind(variant_code)
            .execute(&mut *conn)
            .await?;
        }
    }

    // Tags
    sqlx::query("DELETE FROM disc_tags WHERE disc_id = $1")
        .bind(disc_id)
        .execute(&mut *conn)
        .await?;
    let tags = parse_text_array(&data["tags"]);
    sqlx::query(
        "INSERT INTO disc_tags (disc_id, tag_id)
         SELECT $1, id FROM tags WHERE name = ANY($2)
         ON CONFLICT DO NOTHING",
    )
    .bind(disc_id)
    .bind(&tags)
    .execute(&mut *conn)
    .await?;

    // Ring codes
    if let Some(ring_codes) = data["ring_codes"].as_array() {
        let mut keep_entry_ids: Vec<i32> = Vec::new();

        for entry_data in ring_codes {
            let offset_value = entry_data["offset_value"]
                .as_str()
                .and_then(|s| s.trim().parse::<i32>().ok());
            let offset_extra_value = entry_data["offset_extra_value"]
                .as_str()
                .and_then(|s| s.trim().parse::<i32>().ok());
            let sample_start = entry_data["sample_start"]
                .as_str()
                .and_then(|s| s.trim().parse::<i32>().ok());
            let comment = entry_data["comment"].as_str().filter(|s| !s.is_empty());
            let cue_variant = entry_data
                .get("cue_variant")
                .and_then(serde_json::Value::as_str)
                .map(normalize_newlines)
                .filter(|s| !s.trim().is_empty());

            let entry_id: i32 = if let Some(existing_id) =
                entry_data["id"].as_i64().map(|v| v as i32)
            {
                let updated = sqlx::query(
                    "UPDATE disc_ring_code_entries
                     SET offset_value = $1, offset_extra_value = $2, sample_data_start = $3, comment = $4,
                         cue_variant = $5
                     WHERE id = $6 AND disc_id = $7"
                )
                .bind(offset_value)
                .bind(offset_extra_value)
                .bind(sample_start)
                .bind(comment)
                .bind(cue_variant.as_deref())
                .bind(existing_id)
                .bind(disc_id)
                .execute(&mut *conn)
                .await?;
                if updated.rows_affected() == 0 {
                    return Err(AppError::BadRequest(format!(
                        "ring code entry id {} does not belong to disc {}",
                        existing_id, disc_id
                    )));
                }
                existing_id
            } else {
                sqlx::query_scalar(
                    "INSERT INTO disc_ring_code_entries
                     (disc_id, offset_value, offset_extra_value, sample_data_start, comment, cue_variant)
                     VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"
                )
                .bind(disc_id)
                .bind(offset_value)
                .bind(offset_extra_value)
                .bind(sample_start)
                .bind(comment)
                .bind(cue_variant.as_deref())
                .fetch_one(&mut *conn)
                .await?
            };

            keep_entry_ids.push(entry_id);

            sqlx::query("DELETE FROM disc_ring_code_layers WHERE entry_id = $1")
                .bind(entry_id)
                .execute(&mut *conn)
                .await?;

            if let Some(layers) = entry_data["layers"].as_array() {
                for (li, layer_data) in layers.iter().enumerate() {
                    let mc = layer_data["mastering_code"]
                        .as_str()
                        .filter(|s| !s.is_empty());
                    let ms = layer_data["mastering_sid"]
                        .as_str()
                        .filter(|s| !s.is_empty());
                    let mould_sids =
                        normalize_comma_separated(layer_data["mould_sids"].as_str().unwrap_or(""));
                    let toolstamps =
                        normalize_comma_separated(layer_data["toolstamps"].as_str().unwrap_or(""));
                    let additional_moulds = normalize_comma_separated(
                        layer_data["additional_moulds"].as_str().unwrap_or(""),
                    );

                    let has_data = mc.is_some()
                        || ms.is_some()
                        || !mould_sids.is_empty()
                        || !toolstamps.is_empty()
                        || !additional_moulds.is_empty();
                    if has_data {
                        sqlx::query(
                            "INSERT INTO disc_ring_code_layers
                             (entry_id, layer, mastering_code, mastering_sid, mould_sids, toolstamps, additional_moulds)
                             VALUES ($1, $2, $3, $4, $5, $6, $7)"
                        )
                        .bind(entry_id)
                        .bind(li as i32)
                        .bind(mc)
                        .bind(ms)
                        .bind(&mould_sids)
                        .bind(&toolstamps)
                        .bind(&additional_moulds)
                        .execute(&mut *conn)
                        .await?;
                    }
                }
            }
        }

        if keep_entry_ids.is_empty() {
            sqlx::query("DELETE FROM disc_ring_code_entries WHERE disc_id = $1")
                .bind(disc_id)
                .execute(&mut *conn)
                .await?;
        } else {
            sqlx::query(
                "DELETE FROM disc_ring_code_entries
                 WHERE disc_id = $1 AND NOT (id = ANY($2::INT[]))",
            )
            .bind(disc_id)
            .bind(&keep_entry_ids)
            .execute(&mut *conn)
            .await?;
        }
    }

    // Nintendo BCA mastering data
    if let Some(value) = data.get("bca_mastering") {
        let mut new_records: Vec<Vec<u8>> = Vec::new();
        if let Some(items) = value.as_array() {
            for item in items {
                let Some(text) = item.as_str() else { continue };
                if text.trim().is_empty() {
                    continue;
                }

                let compact = crate::services::validation::normalize_bca_mastering_input(text);
                if compact.len() != 32 || !compact.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(AppError::BadRequest(format!(
                        "BCA Mastering: '{}' must be exactly 16 bytes (32 hex digits)",
                        text
                    )));
                }
                let bytes = (0..32)
                    .step_by(2)
                    .map(|i| {
                        u8::from_str_radix(&compact[i..i + 2], 16)
                            .map_err(|e| AppError::BadRequest(format!("BCA Mastering: {e}")))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                new_records.push(bytes);
            }
        }

        let media_allowed = match media_type {
            Some(code) if !code.trim().is_empty() => {
                crate::services::validation::media_allows_bca_mastering(code)
            }
            _ => true,
        };
        if !media_allowed {
            new_records.clear();
        }

        let existing_records: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT data FROM disc_bca_mastering WHERE disc_id = $1 ORDER BY data"
        )
        .bind(disc_id)
        .fetch_all(&mut *conn)
        .await?;

        new_records.sort();

        for existing in &existing_records {
            if !new_records.contains(existing) {
                sqlx::query("DELETE FROM disc_bca_mastering WHERE disc_id = $1 AND data = $2")
                    .bind(disc_id)
                    .bind(existing)
                    .execute(&mut *conn)
                    .await?;
            }
        }

        for new in &new_records {
            if !existing_records.contains(new) {
                sqlx::query("INSERT INTO disc_bca_mastering (disc_id, data) VALUES ($1, $2)")
                    .bind(disc_id)
                    .bind(new)
                    .execute(&mut *conn)
                    .await?;
            }
        }
    }

    // Files (non-cue) from XML
    if let Some(files_xml) = data["dat"].as_str().map(normalize_newlines) {
        sqlx::query("DELETE FROM files WHERE disc_id = $1 AND track_number IS NOT NULL")
            .bind(disc_id)
            .execute(&mut *conn)
            .await?;
        if !files_xml.is_empty() {
            parse_and_insert_files(&mut *conn, disc_id, &files_xml).await?;
        }
    }

    if let Some(value) = data.get("extras") {
        let extras_text = parse_text_array(value).join("\n");
        let normal_track_count = data["dat"]
            .as_str()
            .map(crate::services::validation::dat_rom_count)
            .unwrap_or_default();
        let extras = if capabilities.has_extras && capabilities.media_is_cd {
            // Leadin/Leadout tracks
            crate::services::validation::validate_cd_extras(&extras_text, cue.as_deref().unwrap_or(""))
            .map_err(|error| AppError::BadRequest(format!("Extras: {error}")))?;
            Ok(parse_cd_extras(&extras_text, normal_track_count))
        } else if capabilities.has_ss {
            // XGD extras
            parse_typed_extras(&extras_text, crate::services::validation::dvd_extra_file_types())
        } else if capabilities.has_dec_iso && !capabilities.media_is_cd {
            // Decrypted ISO hashes
            parse_dec_iso_extras(&extras_text)
        } else {
            Ok(Vec::new())
        }
        .map_err(|e| AppError::BadRequest(format!("Extras: {e}")))?;
        sqlx::query("DELETE FROM disc_extras WHERE disc_id = $1")
            .bind(disc_id)
            .execute(&mut *conn)
            .await?;
        for extra in &extras {
            sqlx::query(
                "INSERT INTO disc_extras (disc_id, file_type, size, crc32, md5, sha1)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(disc_id)
            .bind(&extra.file_type)
            .bind(extra.size)
            .bind(&extra.crc32)
            .bind(&extra.md5)
            .bind(&extra.sha1)
            .execute(&mut *conn)
            .await?;
        }
    }

    regenerate_cue_entry(&mut *conn, disc_id).await?;

    Ok(())
}

pub async fn create_disc_from_submission(
    conn: &mut PgConnection,
    data: &serde_json::Value,
    submitter_id: i32,
) -> AppResult<i32> {
    let system_code = data["system_code"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(AppError::BadRequest("system_code required".into()))?;
    let media_type = data["media_type"].as_str().unwrap_or("cd");
    let title = data["title"].as_str().unwrap_or_default();
    let category = data["category"].as_str().unwrap_or("Games");

    let disc_id: i32 = sqlx::query_scalar(
        "INSERT INTO discs (system_code, media_type_code, title, category_id)
         VALUES ($1, $2, $3,
                 (SELECT id FROM categories WHERE name = $4))
         RETURNING id",
    )
    .bind(system_code)
    .bind(media_type)
    .bind(title)
    .bind(category)
    .fetch_one(&mut *conn)
    .await?;

    update_disc(&mut *conn, disc_id, data).await?;

    sqlx::query("INSERT INTO disc_dumpers (disc_id, user_id, position) VALUES ($1, $2, 0) ON CONFLICT DO NOTHING")
        .bind(disc_id)
        .bind(submitter_id)
        .execute(&mut *conn)
        .await?;

    Ok(disc_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(system_code: &str, edition: &str, edition_count: i64) -> EditionUsageCount {
        EditionUsageCount {
            system_code: system_code.to_string(),
            edition: edition.to_string(),
            edition_count,
        }
    }

    #[test]
    fn disabled_disc_status_requires_visibility_permission() {
        assert!(can_view_disc_status(DiscStatus::Verified, false));
        assert!(can_view_disc_status(DiscStatus::Questionable, false));
        assert!(can_view_disc_status(DiscStatus::Unverified, false));
        assert!(!can_view_disc_status(DiscStatus::Disabled, false));
        assert!(can_view_disc_status(DiscStatus::Disabled, true));
        assert!(ensure_disc_status_visible(DiscStatus::Disabled, false).is_err());
        assert!(ensure_disc_status_visible(DiscStatus::Disabled, true).is_ok());
    }

    #[test]
    fn disc_public_dates_use_review_time_from_all_public_history_rows() {
        for (sql, aggregate) in [
            (disc_added_at_sql(), DISC_HISTORY_ADDED_AT_SQL),
            (disc_modified_at_sql(), DISC_HISTORY_MODIFIED_AT_SQL),
        ] {
            assert!(sql.contains(aggregate));
            assert!(sql.contains(PUBLIC_DISC_HISTORY_PREDICATE));
            assert!(!sql.contains("created_at"));
            assert!(!sql.contains("submission_type"));
            assert!(!sql.contains("changes"));
            assert!(!sql.contains("review_comment"));
        }
    }

    #[test]
    fn binary_hex_parser_accepts_addressed_spaced_and_compact_hex() {
        let addressed =
            "0320 : 20 21 22 23 24 25 26 27  28 29 2A 2B 2C 2D 2E 2F    !\"#$%&'()*+,-./\n\
                         0330 : 30 31 32 33                                      0123";
        let spaced = "20 21 22 23 24 25 26 27  28 29 2A 2B 2C 2D 2E 2F\n30 31 32 33";
        let compact = "202122232425262728292A2B2C2D2E2F\n30313233";
        let expected: Vec<u8> = (0x20..=0x33).collect();

        assert_eq!(parse_binary_hex_input(addressed).unwrap(), expected);
        assert_eq!(parse_binary_hex_input(spaced).unwrap(), expected);
        assert_eq!(parse_binary_hex_input(compact).unwrap(), expected);
    }

    #[test]
    fn binary_hex_parser_rejects_invalid_raw_and_mixed_inputs() {
        assert!(parse_binary_hex_input("ABC").is_err());
        assert!(parse_binary_hex_input("01 02 XX").is_err());
        assert!(parse_binary_hex_input("0000 : 01 02\n03 04").is_err());
    }

    #[test]
    fn dmi_extra_is_padded_deduplicated_and_never_suffixed() {
        let mut extras = Vec::new();
        let dmi = add_dmi_extra(&mut extras, &[1, 2, 3]);
        assert_eq!(dmi.size, 2048);
        let other = DiscExtra { crc32: "0".into(), ..dmi.clone() };
        extras.push(other);
        let dmi = add_dmi_extra(&mut extras, &[1, 2, 3]);
        let names: Vec<_> = name_extras(&extras, "Game", Some(&dmi))
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["Game.dmi", "Game (0).dmi"]);
    }

    #[test]
    fn dmi_parser_distinguishes_blank_and_present_values() {
        assert_eq!(parse_dmi_input("  \n ", 0x804), Ok(None));

        let mut bytes = vec![0x11; 0x804];
        bytes[..5].copy_from_slice(&[1, 2, 3, 4, 5]);
        let text = bytes.iter().map(|byte| format!("{byte:02X}")).collect::<String>();
        assert_eq!(parse_dmi_input(&text, 0x804), Ok(Some(bytes)));
    }

    #[test]
    fn dmi_parser_requires_data_beyond_four_byte_header_and_labels_malformed_input() {
        assert_eq!(
            parse_dmi_input("01 02 03", 0x54).unwrap_err(),
            "DMI: data beyond the four-byte header is required"
        );
        assert_eq!(
            parse_dmi_input("01 02 03 04", 0x54).unwrap_err(),
            "DMI: data beyond the four-byte header is required"
        );

        let malformed = parse_dmi_input("01 02 0X 04 05", 0x54).unwrap_err();
        assert!(malformed.starts_with("DMI: "));
    }

    #[test]
    fn dmi_parser_discards_nonempty_all_zero_payload() {
        for media_type in [0x54usize] {
            let mut zeroed = vec![0; 0x54];
            zeroed[..4].copy_from_slice(&[1, 2, 3, 4]);
            let zeroed_text = zeroed
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<String>();
            assert_eq!(parse_dmi_input(&zeroed_text, media_type), Ok(None));

            let mut nonzero = zeroed;
            nonzero[5] = 5;
            let nonzero_text = nonzero
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<String>();
            assert_eq!(parse_dmi_input(&nonzero_text, media_type), Ok(Some(nonzero)));
        }
    }

    #[test]
    fn xgd_dmi_requires_exact_length_and_truncates_overlong_input_before_zero_classification() {
        assert_eq!(
            parse_dmi_input("01 02 03 04 05", 0x54).unwrap_err(),
            "DMI: Requires 84 bytes (with 4-byte SCSI header)"
        );

        let short = vec![0x11; 0x53];
        let short_text = short.iter().map(|byte| format!("{byte:02X}")).collect::<String>();
        assert_eq!(
            parse_dmi_input(&short_text, 0x54).unwrap_err(),
            "DMI: Requires 84 bytes (with 4-byte SCSI header)"
        );

        let exact = vec![0x11; 0x54];
        let exact_text = exact.iter().map(|byte| format!("{byte:02X}")).collect::<String>();
        assert_eq!(parse_dmi_input(&exact_text, 0x54), Ok(Some(exact)));

        let mut overlong = vec![0x11; 0x55];
        overlong[4] = 0x22;
        let overlong_text = overlong
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>();
        assert_eq!(
            parse_dmi_input(&overlong_text, 0x54),
            Ok(Some(overlong[..0x54].to_vec()))
        );

        let mut zero_after_truncation = vec![0x11; 0x55];
        zero_after_truncation[4..0x54].fill(0);
        zero_after_truncation[0x54] = 0x22;
        let zero_text = zero_after_truncation
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>();
        assert_eq!(parse_dmi_input(&zero_text, 0x54), Ok(None));
    }

    #[test]
    fn pvd_hex_parser_stores_only_iso_date_fields() {
        let bytes: Vec<u8> = (0u8..96).collect();
        let compact = bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join("");

        let parsed = parse_pvd_hex_dump(&compact).unwrap();

        assert_eq!(parsed.len(), 81);
        assert_eq!(parsed, bytes[..81]);
    }

    #[test]
    fn sort_ring_codes_json_uses_id_as_last_tiebreaker() {
        let mut entries = vec![
            serde_json::json!({
                "id": 9,
                "offset_value": "",
                "offset_extra_value": "",
                "sample_start": "",
                "comment": "",
                "layers": [{"mastering_code": "AAA", "mastering_sid": "ZZZ"}]
            }),
            serde_json::json!({
                "id": 3,
                "offset_value": "",
                "offset_extra_value": "",
                "sample_start": "",
                "comment": "",
                "layers": [{"mastering_code": "AAA", "mastering_sid": "ZZZ"}]
            }),
        ];

        sort_ring_codes_json(&mut entries, 1);
        assert_eq!(entries[0]["id"], 3);
        assert_eq!(entries[1]["id"], 9);
    }

    #[test]
    fn ring_text_sorting_uses_exact_case_as_tiebreaker() {
        let mut json_entries = vec![
            serde_json::json!({
                "id": 1,
                "offset_value": "",
                "offset_extra_value": "",
                "sample_start": "",
                "comment": "pressing",
                "layers": [{"mastering_code": "master", "mastering_sid": "sid"}]
            }),
            serde_json::json!({
                "id": 9,
                "offset_value": "",
                "offset_extra_value": "",
                "sample_start": "",
                "comment": "Pressing",
                "layers": [{"mastering_code": "MASTER", "mastering_sid": "SID"}]
            }),
        ];

        sort_ring_codes_json(&mut json_entries, 1);
        assert_eq!(json_entries[0]["id"], 9);
        assert_eq!(json_entries[1]["id"], 1);

        let layer = |id, mastering_code: &str, mastering_sid: &str| DiscRingCodeLayer {
            id,
            entry_id: id,
            layer: 0,
            mastering_code: Some(mastering_code.to_string()),
            mastering_sid: Some(mastering_sid.to_string()),
            mould_sids: String::new(),
            toolstamps: String::new(),
            additional_moulds: String::new(),
        };
        let mut view_entries = vec![
            RingEntryView {
                id: 1,
                offset_value: None,
                offset_extra_value: None,
                sample_data_start: None,
                comment: Some("pressing".to_string()),
                cue_variant: None,
                layers: vec![layer(1, "MASTER", "SID")],
            },
            RingEntryView {
                id: 9,
                offset_value: None,
                offset_extra_value: None,
                sample_data_start: None,
                comment: Some("Pressing".to_string()),
                cue_variant: None,
                layers: vec![layer(9, "MASTER", "SID")],
            },
        ];

        sort_ring_entry_views(&mut view_entries, 1);
        assert_eq!(view_entries[0].id, 9);
        assert_eq!(view_entries[1].id, 1);
    }

    #[test]
    fn ring_csv_normalization_preserves_case_distinct_values() {
        assert_eq!(
            normalize_comma_separated("mould, MOULD, mould, , Mould"),
            "MOULD, Mould, mould"
        );
    }

    #[test]
    fn build_snapshot_from_disc_includes_label_side_layer() {
        let media_type: MediaType = MediaTypeRow {
            code: "dvd9".to_string(),
            name: "DVD-9".to_string(),
            layer_count: 2,
            pic: false,
            dmi: false,
            rom_extension: "iso".to_string(),
            has_dummy_layer: false,
            has_ss: false,
            dmi_length: 0x804,
            dmi_trailer: None,
        }
        .into();
        let mut detail = DiscDetail {
            disc: Disc {
                id: 1,
                system_code: "SYS".to_string(),
                media_type,
                title: "Game".to_string(),
                title_foreign: None,
                title_alternative: None,
                disc_title: None,
                disc_title_foreign: None,
                disc_number: None,
                serial: vec![],
                category: Category::Games,
                version: None,
                edition: vec![],
                edition_foreign: vec![],
                barcode: vec![],
                comments: None,
                contents: None,
                filename_suffix: None,
                error_count: None,
                exe_date: None,
                internal_serial: None,
                volume_label: None,
                edc: false,
                layerbreaks: None,
                protection: None,
                sbi: Some("MSF: 02:03:04 Q-Data: a1b2c3 0a:0b:0c 00 0d:0e:0f abcd".to_string()),
                universal_hash: Some((0u8..20).collect()),
                cue: None,
                pvd: None,
                pic: None,
                header: Some(vec![0xab, 0xcd]),
                bca: None,
                dmi: None,
                dmi_no_primary: false,
                status: DiscStatus::Verified,
            },
            system: System {
                code: "SYS".to_string(),
                system_type: "Console".to_string(),
                manufacturer: "Maker".to_string(),
                name: "System".to_string(),
                short_name: "SYS".to_string(),
                media_types: vec!["dvd9".to_string()],
                has_extras: false,
                has_exe_date: false,
                has_main_exe: false,
                has_sbi: false,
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
            },
            regions: vec![],
            languages: vec![],
            tags: vec![],
            ring_entries: vec![RingEntryView {
                id: 1,
                offset_value: None,
                offset_extra_value: None,
                sample_data_start: None,
                comment: None,
                cue_variant: None,
                layers: vec![
                    DiscRingCodeLayer {
                        id: 1,
                        entry_id: 1,
                        layer: 0,
                        mastering_code: Some("L0-MC".to_string()),
                        mastering_sid: None,
                        mould_sids: String::new(),
                        toolstamps: String::new(),
                        additional_moulds: String::new(),
                    },
                    DiscRingCodeLayer {
                        id: 2,
                        entry_id: 1,
                        layer: 2,
                        mastering_code: Some("LS-MC".to_string()),
                        mastering_sid: None,
                        mould_sids: String::new(),
                        toolstamps: String::new(),
                        additional_moulds: String::new(),
                    },
                ],
            }],
            files: vec![File {
                id: 1,
                disc_id: 1,
                track_number: Some("1".to_string()),
                size: 1,
                crc32: "ABCDEF12".to_string(),
                md5: "AABBCCDDEEFF00112233445566778899".to_string(),
                sha1: "ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD".to_string(),
            }],
            dumpers: vec![],
            disc_submission_count: 0,
            sector_ranges: vec![],
            bca_mastering: vec![],
            extras: vec![],
            added_at: None,
            modified_at: None,
        };

        let mut snapshot = build_snapshot_from_disc(&detail);
        assert!(snapshot["dmi"].is_null());

        detail.disc.dmi = Some(vec![0xde, 0xad, 0xbe, 0xef, 0x01, 0x23]);
        snapshot = build_snapshot_from_disc(&detail);
        assert_eq!(
            snapshot["dmi"].as_str().unwrap(),
            "DE AD BE EF 01 23"
        );
        let layers = snapshot["ring_codes"][0]["layers"].as_array().unwrap();

        assert_eq!(layers.len(), 3);
        assert_eq!(layers[0]["mastering_code"], "L0-MC");
        assert_eq!(layers[1]["mastering_code"], "");
        assert_eq!(layers[2]["mastering_code"], "LS-MC");
        assert_eq!(
            snapshot["universal_hash"],
            "000102030405060708090a0b0c0d0e0f10111213"
        );
        assert_eq!(
            snapshot["sbi"],
            "MSF: 02:03:04 Q-Data: A1B2C3 0A:0B:0C 00 0D:0E:0F ABCD"
        );
        assert!(snapshot["header"].as_str().unwrap().contains("AB CD"));
        let dat = snapshot["dat"].as_str().unwrap();
        assert!(dat.contains(r#"crc="abcdef12""#));
        assert!(dat.contains(r#"md5="aabbccddeeff00112233445566778899""#));
        assert!(dat.contains(r#"sha1="abcdefabcdefabcdefabcdefabcdefabcdefabcd""#));
    }

    #[test]
    fn newline_helpers_normalize_lf_and_crlf() {
        let mixed = "A\r\nB\rC\nD";
        assert_eq!(to_lf_newlines(mixed), "A\nB\nC\nD");
        assert_eq!(to_crlf_newlines(mixed), "A\r\nB\r\nC\r\nD");
    }

    #[test]
    fn ringcode_whitespace_normalization_preserves_single_and_collapses_repeated_spacing() {
        assert_eq!(normalize_ringcode_whitespace("MASTER L0"), "MASTER L0");
        assert_eq!(normalize_ringcode_whitespace("MASTER  L0"), "MASTER\tL0");
        assert_eq!(normalize_ringcode_whitespace("MASTER\t\tL0"), "MASTER\tL0");
        assert_eq!(normalize_ringcode_whitespace("MASTER\tL0"), "MASTER\tL0");
        assert_eq!(normalize_ringcode_whitespace("A\n  B"), "A\n\tB");
    }

    #[test]
    fn ringcode_whitespace_normalization_strips_leading_and_trailing_whitespace() {
        assert_eq!(normalize_ringcode_whitespace("  MASTER L0  "), "MASTER L0");
        assert_eq!(normalize_ringcode_whitespace("\t MASTER  L0 \t"), "MASTER\tL0");
        assert_eq!(normalize_ringcode_whitespace("   "), "");
        assert_eq!(normalize_ringcode_whitespace("  IFPI L123  "), "IFPI L123");
        assert_eq!(normalize_ringcode_whitespace(" \t AB  CD \t "), "AB\tCD");
    }

    #[test]
    fn cue_hashes_use_crlf_bytes() {
        let lf = "FILE \"Track 1.bin\" BINARY\n  TRACK 01 AUDIO";
        let crlf = to_crlf_newlines(lf);
        let (lf_size, _, _, _) = compute_file_hashes(lf.as_bytes());
        let (crlf_size, _, _, _) = compute_file_hashes(crlf.as_bytes());

        assert!(crlf.contains("\r\n"));
        assert_eq!(lf_size + 1, crlf_size);
    }

    #[test]
    fn edition_suggestion_query_excludes_disabled_discs() {
        assert!(EDITION_USAGE_COUNTS_SQL.contains("d.status <> 'Disabled'"));
    }

    #[test]
    fn edition_suggestions_trim_blank_and_sort_original_first_then_alphabetic() {
        let suggestions = build_edition_suggestion_map(&[
            usage("SYS", "Beta", 900),
            usage("SYS", "  Original  ", 1),
            usage("SYS", "alpha", 500),
            usage("SYS", "Rare", 4),
            usage("SYS", "   ", 100),
        ]);

        assert_eq!(
            suggestions["SYS"],
            vec![
                "Original".to_string(),
                "alpha".to_string(),
                "Beta".to_string(),
                "Rare".to_string()
            ]
        );
    }

    #[test]
    fn edition_suggestions_keep_full_alphabetic_list_for_selector() {
        let usages: Vec<EditionUsageCount> = (0..25)
            .rev()
            .map(|idx| usage("SYS", &format!("Edition {idx:02}"), 25 - idx))
            .collect();

        let suggestions = build_edition_suggestion_map(&usages);

        assert_eq!(suggestions["SYS"].len(), 25);
        assert_eq!(suggestions["SYS"].first().unwrap(), "Edition 00");
        assert_eq!(suggestions["SYS"].last().unwrap(), "Edition 24");
    }
}

pub async fn regenerate_cue_entry(conn: &mut PgConnection, disc_id: i32) -> AppResult<()> {
    let mut disc: Disc = sqlx::query_as("SELECT * FROM discs WHERE id = $1")
        .bind(disc_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)?;
    let media_type: MediaTypeRow = sqlx::query_as(
        MEDIA_TYPE_FOR_SYSTEM_SQL,
    )
    .bind(disc.media_type.code())
    .bind(&disc.system_code)
    .fetch_one(&mut *conn)
    .await?;
    disc.media_type = media_type.into();
    let system: System = sqlx::query_as("SELECT * FROM systems WHERE code = $1")
        .bind(&disc.system_code)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)?;

    let raw_cue = match &disc.cue {
        Some(c) if !c.is_empty() => c,
        _ => {
            sqlx::query("UPDATE disc_ring_code_entries SET cue_variant = NULL WHERE disc_id = $1")
                .bind(disc_id)
                .execute(&mut *conn)
                .await?;
            delete_cue_file_entry(&mut *conn, disc_id).await?;
            return Ok(());
        }
    };

    if !system.has_cue_for_media_type(&disc.media_type) {
        sqlx::query("UPDATE disc_ring_code_entries SET cue_variant = NULL WHERE disc_id = $1")
            .bind(disc_id)
            .execute(&mut *conn)
            .await?;
        delete_cue_file_entry(&mut *conn, disc_id).await?;
        return Ok(());
    }

    let region_names: Vec<String> = sqlx::query_scalar(
        "SELECT r.name FROM regions r
         JOIN disc_regions dr ON dr.region_code = r.code
         WHERE dr.disc_id = $1 ORDER BY r.sort_order",
    )
    .bind(disc_id)
    .fetch_all(&mut *conn)
    .await?;

    let language_codes: Vec<String> = sqlx::query_scalar(
        "SELECT l.code FROM languages l
         JOIN disc_languages dl ON dl.language_code = l.code
         WHERE dl.disc_id = $1 ORDER BY l.sort_order",
    )
    .bind(disc_id)
    .fetch_all(&mut *conn)
    .await?;

    let base_name = build_rom_base_name(
        &disc.title,
        &region_names,
        &language_codes,
        disc.disc_number.as_deref(),
        disc.disc_title.as_deref(),
        disc.filename_suffix.as_deref(),
    );
    let ext = disc.media_type.rom_extension();

    let finalized = finalize_cue(raw_cue, &base_name, ext);
    let finalized_crlf = to_crlf_newlines(&finalized);

    let variants: Vec<(i32, String)> = sqlx::query_as(
        "SELECT id, cue_variant FROM disc_ring_code_entries
         WHERE disc_id = $1 AND cue_variant IS NOT NULL",
    )
    .bind(disc_id)
    .fetch_all(&mut *conn)
    .await?;
    for (entry_id, raw_variant) in variants {
        let finalized_variant = to_crlf_newlines(&finalize_cue(&raw_variant, &base_name, ext));
        sqlx::query("UPDATE disc_ring_code_entries SET cue_variant = $1 WHERE id = $2")
            .bind(finalized_variant)
            .bind(entry_id)
            .execute(&mut *conn)
            .await?;
    }

    sqlx::query("UPDATE discs SET cue = $1 WHERE id = $2")
        .bind(&finalized_crlf)
        .bind(disc_id)
        .execute(&mut *conn)
        .await?;

    let (size, crc32, md5, sha1) = compute_file_hashes(finalized_crlf.as_bytes());

    sqlx::query(
        "INSERT INTO files (disc_id, track_number, size, crc32, md5, sha1)
         VALUES ($1, NULL, $2, $3, $4, $5)
         ON CONFLICT (disc_id) WHERE track_number IS NULL
         DO UPDATE SET size = $2, crc32 = $3, md5 = $4, sha1 = $5",
    )
    .bind(disc_id)
    .bind(size)
    .bind(&crc32)
    .bind(&md5)
    .bind(&sha1)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CueRebuildSummary {
    pub total: usize,
    pub active: usize,
    pub updated_cues: usize,
    pub upserted_file_entries: usize,
    pub deleted_file_entries: usize,
    pub skipped: usize,
}

#[derive(sqlx::FromRow)]
struct CueRebuildDisc {
    id: i32,
    title: String,
    disc_number: Option<String>,
    disc_title: Option<String>,
    filename_suffix: Option<String>,
    cue: String,
    media_type_code: String,
    rom_extension: String,
    system_media_types: Vec<String>,
    region_names: Vec<String>,
    language_codes: Vec<String>,
    cue_file_size: Option<i64>,
    cue_file_crc32: Option<String>,
    cue_file_md5: Option<String>,
    cue_file_sha1: Option<String>,
}

struct CueFileWrite {
    disc_id: i32,
    size: i64,
    crc32: String,
    md5: String,
    sha1: String,
}

const CUE_REBUILD_WRITE_CHUNK_SIZE: usize = 500;

pub async fn regenerate_all_cue_entries(pool: &PgPool) -> AppResult<CueRebuildSummary> {
    let started = Instant::now();
    let load_started = Instant::now();
    let discs: Vec<CueRebuildDisc> = sqlx::query_as(
        "SELECT d.id,
                d.title,
                d.disc_number,
                d.disc_title,
                d.filename_suffix,
                d.cue,
                d.media_type_code,
                mt.rom_extension,
                s.media_types AS system_media_types,
                COALESCE(region_names.region_names, ARRAY[]::TEXT[]) AS region_names,
                COALESCE(language_codes.language_codes, ARRAY[]::TEXT[]) AS language_codes,
                f.size AS cue_file_size,
                f.crc32 AS cue_file_crc32,
                f.md5 AS cue_file_md5,
                f.sha1 AS cue_file_sha1
         FROM discs d
         JOIN media_types mt ON mt.code = d.media_type_code
         JOIN systems s ON s.code = d.system_code
         LEFT JOIN LATERAL (
             SELECT ARRAY_AGG(r.name::TEXT ORDER BY r.sort_order) AS region_names
             FROM disc_regions dr
             JOIN regions r ON r.code = dr.region_code
             WHERE dr.disc_id = d.id
         ) region_names ON TRUE
         LEFT JOIN LATERAL (
             SELECT ARRAY_AGG(l.code::TEXT ORDER BY l.sort_order) AS language_codes
             FROM disc_languages dl
             JOIN languages l ON l.code = dl.language_code
             WHERE dl.disc_id = d.id
         ) language_codes ON TRUE
         LEFT JOIN files f ON f.disc_id = d.id AND f.track_number IS NULL
         WHERE d.cue IS NOT NULL AND d.cue <> ''
         ORDER BY d.id",
    )
    .fetch_all(pool)
    .await?;

    let variant_rows: Vec<(i32, i32, String)> = sqlx::query_as(
        "SELECT disc_id, id, cue_variant FROM disc_ring_code_entries
         WHERE cue_variant IS NOT NULL ORDER BY id",
    )
    .fetch_all(pool)
    .await?;
    let mut variants_by_disc = std::collections::HashMap::<i32, Vec<(i32, String)>>::new();
    for (disc_id, entry_id, cue_variant) in variant_rows {
        variants_by_disc
            .entry(disc_id)
            .or_default()
            .push((entry_id, cue_variant));
    }

    let load_elapsed = load_started.elapsed();
    tracing::info!(
        count = discs.len(),
        elapsed_ms = load_elapsed.as_millis(),
        "Loaded cue rebuild input"
    );

    let compute_started = Instant::now();
    let mut summary = CueRebuildSummary {
        total: discs.len(),
        ..CueRebuildSummary::default()
    };
    let mut cue_updates: Vec<(i32, String)> = Vec::new();
    let mut cue_variant_updates: Vec<(i32, String)> = Vec::new();
    let mut cue_variant_deletes: Vec<i32> = Vec::new();
    let mut file_upserts: Vec<CueFileWrite> = Vec::new();
    let mut cue_file_deletes: Vec<i32> = Vec::new();

    for (idx, disc) in discs.iter().enumerate() {
        if idx > 0 && idx % 1000 == 0 {
            tracing::info!(
                processed = idx,
                total = discs.len(),
                elapsed_ms = compute_started.elapsed().as_millis(),
                "Computed cue rebuild progress"
            );
        }

        let variants = variants_by_disc.remove(&disc.id).unwrap_or_default();
        if !disc.has_active_cue() {
            cue_variant_deletes.extend(variants.into_iter().map(|(id, _)| id));
            if disc.cue_file_size.is_some() {
                cue_file_deletes.push(disc.id);
            }
            continue;
        }

        summary.active += 1;

        let base_name = build_rom_base_name(
            &disc.title,
            &disc.region_names,
            &disc.language_codes,
            disc.disc_number.as_deref(),
            disc.disc_title.as_deref(),
            disc.filename_suffix.as_deref(),
        );
        let finalized = finalize_cue(&disc.cue, &base_name, &disc.rom_extension);
        let finalized_crlf = to_crlf_newlines(&finalized);
        let (size, crc32, md5, sha1) = compute_file_hashes(finalized_crlf.as_bytes());
        for (entry_id, cue_variant) in variants {
            let finalized_variant =
                to_crlf_newlines(&finalize_cue(&cue_variant, &base_name, &disc.rom_extension));
            if finalized_variant != cue_variant {
                cue_variant_updates.push((entry_id, finalized_variant));
            }
        }

        if finalized_crlf != disc.cue {
            cue_updates.push((disc.id, finalized_crlf));
        }

        if !disc.cue_file_matches(size, &crc32, &md5, &sha1) {
            file_upserts.push(CueFileWrite {
                disc_id: disc.id,
                size,
                crc32,
                md5,
                sha1,
            });
        }

        if cue_updates.last().is_some_and(|(id, _)| *id == disc.id)
            || file_upserts
                .last()
                .is_some_and(|write| write.disc_id == disc.id)
        {
            continue;
        }

        summary.skipped += 1;
    }

    let compute_elapsed = compute_started.elapsed();
    tracing::info!(
        total = summary.total,
        active = summary.active,
        cue_updates = cue_updates.len(),
        file_upserts = file_upserts.len(),
        file_deletes = cue_file_deletes.len(),
        skipped = summary.skipped,
        elapsed_ms = compute_elapsed.as_millis(),
        "Computed cue rebuild output"
    );

    let write_started = Instant::now();
    summary.updated_cues = update_cues_in_chunks(pool, &cue_updates).await?;
    update_cue_variants_in_chunks(pool, &cue_variant_updates).await?;
    clear_cue_variants_in_chunks(pool, &cue_variant_deletes).await?;
    summary.upserted_file_entries = upsert_cue_files_in_chunks(pool, &file_upserts).await?;
    summary.deleted_file_entries = delete_cue_files_in_chunks(pool, &cue_file_deletes).await?;

    tracing::info!(
        total = summary.total,
        active = summary.active,
        updated_cues = summary.updated_cues,
        upserted_file_entries = summary.upserted_file_entries,
        deleted_file_entries = summary.deleted_file_entries,
        skipped = summary.skipped,
        load_ms = load_elapsed.as_millis(),
        compute_ms = compute_elapsed.as_millis(),
        write_ms = write_started.elapsed().as_millis(),
        total_ms = started.elapsed().as_millis(),
        "Finished cue rebuild"
    );

    Ok(summary)
}

impl CueRebuildDisc {
    fn has_active_cue(&self) -> bool {
        is_cd_rom_extension(&self.rom_extension)
            && self
                .system_media_types
                .iter()
                .any(|code| code.eq_ignore_ascii_case(&self.media_type_code))
    }

    fn cue_file_matches(&self, size: i64, crc32: &str, md5: &str, sha1: &str) -> bool {
        self.cue_file_size == Some(size)
            && self.cue_file_crc32.as_deref() == Some(crc32)
            && self.cue_file_md5.as_deref() == Some(md5)
            && self.cue_file_sha1.as_deref() == Some(sha1)
    }
}

async fn update_cues_in_chunks(pool: &PgPool, updates: &[(i32, String)]) -> AppResult<usize> {
    let mut updated = 0usize;
    for chunk in updates.chunks(CUE_REBUILD_WRITE_CHUNK_SIZE) {
        let ids: Vec<i32> = chunk.iter().map(|(id, _)| *id).collect();
        let cues: Vec<String> = chunk.iter().map(|(_, cue)| cue.clone()).collect();
        let result = sqlx::query(
            "UPDATE discs d
             SET cue = u.cue
             FROM UNNEST($1::INT[], $2::TEXT[]) AS u(id, cue)
             WHERE d.id = u.id",
        )
        .bind(&ids)
        .bind(&cues)
        .execute(pool)
        .await?;
        updated += result.rows_affected() as usize;
    }
    Ok(updated)
}

async fn update_cue_variants_in_chunks(
    pool: &PgPool,
    updates: &[(i32, String)],
) -> AppResult<()> {
    for chunk in updates.chunks(CUE_REBUILD_WRITE_CHUNK_SIZE) {
        let ids: Vec<i32> = chunk.iter().map(|(id, _)| *id).collect();
        let cues: Vec<String> = chunk.iter().map(|(_, cue)| cue.clone()).collect();
        sqlx::query(
            "UPDATE disc_ring_code_entries e
             SET cue_variant = u.cue
             FROM UNNEST($1::INT[], $2::TEXT[]) AS u(id, cue)
             WHERE e.id = u.id",
        )
        .bind(&ids)
        .bind(&cues)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn clear_cue_variants_in_chunks(pool: &PgPool, entry_ids: &[i32]) -> AppResult<()> {
    for chunk in entry_ids.chunks(CUE_REBUILD_WRITE_CHUNK_SIZE) {
        let ids = chunk.to_vec();
        sqlx::query(
            "UPDATE disc_ring_code_entries SET cue_variant = NULL WHERE id = ANY($1)",
        )
        .bind(&ids)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn upsert_cue_files_in_chunks(pool: &PgPool, writes: &[CueFileWrite]) -> AppResult<usize> {
    let mut upserted = 0usize;
    for chunk in writes.chunks(CUE_REBUILD_WRITE_CHUNK_SIZE) {
        let ids: Vec<i32> = chunk.iter().map(|write| write.disc_id).collect();
        let sizes: Vec<i64> = chunk.iter().map(|write| write.size).collect();
        let crc32s: Vec<String> = chunk.iter().map(|write| write.crc32.clone()).collect();
        let md5s: Vec<String> = chunk.iter().map(|write| write.md5.clone()).collect();
        let sha1s: Vec<String> = chunk.iter().map(|write| write.sha1.clone()).collect();
        let result = sqlx::query(
            "INSERT INTO files (disc_id, track_number, size, crc32, md5, sha1)
             SELECT u.disc_id, NULL::VARCHAR(16), u.size, u.crc32, u.md5, u.sha1
             FROM UNNEST($1::INT[], $2::BIGINT[], $3::TEXT[], $4::TEXT[], $5::TEXT[])
                  AS u(disc_id, size, crc32, md5, sha1)
             ON CONFLICT (disc_id) WHERE track_number IS NULL
             DO UPDATE SET size = EXCLUDED.size,
                           crc32 = EXCLUDED.crc32,
                           md5 = EXCLUDED.md5,
                           sha1 = EXCLUDED.sha1",
        )
        .bind(&ids)
        .bind(&sizes)
        .bind(&crc32s)
        .bind(&md5s)
        .bind(&sha1s)
        .execute(pool)
        .await?;
        upserted += result.rows_affected() as usize;
    }
    Ok(upserted)
}

async fn delete_cue_files_in_chunks(pool: &PgPool, disc_ids: &[i32]) -> AppResult<usize> {
    let mut deleted = 0usize;
    for chunk in disc_ids.chunks(CUE_REBUILD_WRITE_CHUNK_SIZE) {
        let ids: Vec<i32> = chunk.to_vec();
        let result =
            sqlx::query("DELETE FROM files WHERE track_number IS NULL AND disc_id = ANY($1)")
                .bind(&ids)
                .execute(pool)
                .await?;
        deleted += result.rows_affected() as usize;
    }
    Ok(deleted)
}

#[cfg(test)]
mod cue_rebuild_tests {
    use super::*;

    fn cue_rebuild_disc(media_type_code: &str, rom_extension: &str) -> CueRebuildDisc {
        CueRebuildDisc {
            id: 1,
            title: "Game".to_string(),
            disc_number: None,
            disc_title: None,
            filename_suffix: None,
            cue: String::new(),
            media_type_code: media_type_code.to_string(),
            rom_extension: rom_extension.to_string(),
            system_media_types: vec!["cd".to_string(), "gdrom".to_string()],
            region_names: Vec::new(),
            language_codes: Vec::new(),
            cue_file_size: Some(10),
            cue_file_crc32: Some("aaaaaaaa".to_string()),
            cue_file_md5: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
            cue_file_sha1: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
        }
    }

    #[test]
    fn bulk_cue_rebuild_uses_same_active_cue_rule() {
        assert!(cue_rebuild_disc("cd", "bin").has_active_cue());
        assert!(cue_rebuild_disc("gdrom", "BIN").has_active_cue());
        assert!(!cue_rebuild_disc("dvd5", "iso").has_active_cue());
        assert!(!cue_rebuild_disc("other", "bin").has_active_cue());
    }

    #[test]
    fn bulk_cue_rebuild_detects_matching_file_metadata() {
        let disc = cue_rebuild_disc("cd", "bin");

        assert!(disc.cue_file_matches(
            10,
            "aaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "cccccccccccccccccccccccccccccccccccccccc"
        ));
        assert!(!disc.cue_file_matches(
            11,
            "aaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "cccccccccccccccccccccccccccccccccccccccc"
        ));
    }
}

async fn delete_cue_file_entry(conn: &mut PgConnection, disc_id: i32) -> AppResult<()> {
    sqlx::query("DELETE FROM files WHERE disc_id = $1 AND track_number IS NULL")
        .bind(disc_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn parse_and_insert_files(
    conn: &mut PgConnection,
    disc_id: i32,
    files_xml: &str,
) -> AppResult<()> {
    for line in files_xml.lines() {
        let line = line.trim();
        if !line.starts_with("<rom ") {
            continue;
        }
        let name = extract_attr(line, "name").unwrap_or_default();
        let size: i64 = extract_attr(line, "size")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let crc = extract_attr(line, "crc")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let md5 = extract_attr(line, "md5")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let sha1 = extract_attr(line, "sha1")
            .unwrap_or_default()
            .to_ascii_lowercase();

        let track_number = extract_track_number(&name);

        sqlx::query(
            "INSERT INTO files (disc_id, track_number, size, crc32, md5, sha1)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (disc_id, track_number) DO UPDATE
             SET size = $3, crc32 = $4, md5 = $5, sha1 = $6",
        )
        .bind(disc_id)
        .bind(&track_number)
        .bind(size)
        .bind(&crc)
        .bind(&md5)
        .bind(&sha1)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

fn extract_attr(line: &str, attr: &str) -> Option<String> {
    crate::services::validation::dat_extract_attr(line, attr)
}

fn extract_track_number(filename: &str) -> Option<String> {
    extract_track_from_filename(filename)
}

fn format_hex_dump_snapshot(data: &[u8], base_addr: usize) -> String {
    let mut out = String::new();
    let total_chunks = data.chunks(16).len();
    for (i, chunk) in data.chunks(16).enumerate() {
        let offset = base_addr + i * 16;
        out.push_str(&format!("{:04X} : ", offset));
        for (j, byte) in chunk.iter().enumerate() {
            out.push_str(&format!("{:02X} ", byte));
            if j == 7 {
                out.push(' ');
            }
        }
        for _ in chunk.len()..16 {
            out.push_str("   ");
        }
        out.push_str("  ");
        for byte in chunk {
            if byte.is_ascii_graphic() || *byte == b' ' {
                out.push(*byte as char);
            } else {
                out.push(' ');
            }
        }
        if i + 1 < total_chunks {
            out.push('\n');
        }
    }
    out
}

pub(crate) fn format_space_separated_hex(data: &[u8]) -> String {
    data.iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_pvd_hex_snapshot(data: &[u8]) -> String {
    let layout = pvd_layout(data);
    format_hex_dump_snapshot(&layout.display_bytes(data), layout.dump_offset)
}

/// Convert a DiscDetail into the flat JSON snapshot format that `update_disc` expects.
pub fn build_snapshot_from_disc(detail: &DiscDetail) -> serde_json::Value {
    let rom_extension = detail.disc.media_type.rom_extension();
    let max_layers = detail.disc.media_type.max_layers() + 1;
    let mut sorted_ring_entries = detail.ring_entries.clone();
    sort_ring_entry_views(&mut sorted_ring_entries, max_layers as usize);

    let ring_codes: Vec<serde_json::Value> = sorted_ring_entries.iter().map(|e| {
        let layers: Vec<serde_json::Value> = (0..max_layers).map(|li| {
            let layer = e.layers.iter().find(|l| l.layer == li as i32);
            serde_json::json!({
                "mastering_code": layer.and_then(|l| l.mastering_code.as_deref()).unwrap_or(""),
                "mastering_sid": layer.and_then(|l| l.mastering_sid.as_deref()).unwrap_or(""),
                "mould_sids": layer.map(|l| normalize_comma_separated(&l.mould_sids)).unwrap_or_default(),
                "toolstamps": layer.map(|l| normalize_comma_separated(&l.toolstamps)).unwrap_or_default(),
                "additional_moulds": layer.map(|l| normalize_comma_separated(&l.additional_moulds)).unwrap_or_default(),
            })
        }).collect();
        serde_json::json!({
            "id": e.id,
            "offset_value": e.offset_value.map(|v| v.to_string()).unwrap_or_default(),
            "offset_extra_value": e.offset_extra_value.map(|v| v.to_string()).unwrap_or_default(),
            "sample_start": e.sample_data_start.map(|v| v.to_string()).unwrap_or_default(),
            "comment": e.comment.clone().unwrap_or_default(),
            "cue_variant": e.cue_variant.as_deref()
                .map(|cue| simplify_cue(cue, rom_extension))
                .unwrap_or_default(),
            "layers": layers,
        })
    }).collect();

    let total_tracks = detail
        .files
        .iter()
        .filter(|f| f.track_number.is_some())
        .count();
    let files_xml: String = detail
        .files
        .iter()
        .filter(|f| f.track_number.is_some())
        .map(|f| {
            let name =
                build_simple_track_name(f.track_number.as_deref(), total_tracks, rom_extension);
            format!(
                r#"<rom name="{}" size="{}" crc="{}" md5="{}" sha1="{}" />"#,
                name, f.size, f.crc32, f.md5, f.sha1
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let sector_ranges: Vec<serde_json::Value> = detail
        .sector_ranges
        .iter()
        .map(|r| serde_json::json!({"start": r.range_start, "end": r.range_end}))
        .collect();

    let region_codes: Vec<String> = detail
        .regions
        .iter()
        .map(|r| r.code.trim().to_string())
        .collect();
    let lang_codes: Vec<String> = detail
        .languages
        .iter()
        .map(|l| l.code.trim().to_string())
        .collect();

    let edc_value = detail.disc.edc;

    let cue = detail
        .disc
        .cue
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|c| simplify_cue(c, rom_extension));

    let mut snapshot = serde_json::json!({
        "system_code": detail.disc.system_code,
        "media_type": detail.disc.media_type.code(),
        "title": detail.disc.title,
        "category": detail.disc.category.to_string(),
        "title_foreign": detail.disc.title_foreign,
        "title_alternative": detail.disc.title_alternative,
        "disc_number": detail.disc.disc_number,
        "disc_title": detail.disc.disc_title,
        "disc_title_foreign": detail.disc.disc_title_foreign,
        "filename_suffix": detail.disc.filename_suffix,
        "serial": detail.disc.serial,
        "version": detail.disc.version,
        "edition": detail.disc.edition,
        "edition_foreign": detail.disc.edition_foreign,
        "barcode": detail.disc.barcode,
        "comments": detail.disc.comments,
        "contents": detail.disc.contents,
        "error_count": detail.disc.error_count,
        "exe_date": detail.disc.exe_date,
        "internal_serial": detail.disc.internal_serial,
        "volume_label": detail.disc.volume_label,
        "edc": edc_value,
        "layerbreaks": detail.disc.layerbreaks.clone().unwrap_or_default(),
        "pvd": detail.disc.pvd.as_ref().map(|d| format_pvd_hex_snapshot(d)),
        "pic": detail.disc.pic.as_ref().map(|d| format_space_separated_hex(d)),
        "dmi": detail.disc.dmi.as_ref().map(|d| format_space_separated_hex(d)),
        "bca": detail.disc.bca.as_ref().map(|d| format_space_separated_hex(d)),
        "bca_mastering": detail.bca_mastering.iter().map(|d| crate::services::validation::format_bca_mastering_record(d)).collect::<Vec<_>>(),
        "header": detail.disc.header.as_ref().map(|d| format_hex_dump_snapshot(d, 0x0000)),
        "protection": detail.disc.protection,
        "sbi": detail.disc.sbi,
        "universal_hash": detail.disc.universal_hash.as_ref().map(|bytes| bytes.iter().map(|b| format!("{:02x}", b)).collect::<String>()),
        "cuesheet": cue,
        "status": detail.disc.status.to_string(),
        "regions": region_codes,
        "languages": lang_codes,
        "tags": detail.tags,
        "ring_codes": ring_codes,
        "sector_ranges": sector_ranges,
        "dat": if files_xml.is_empty() { serde_json::Value::Null } else { serde_json::json!(files_xml) },
        "extras": format_extras_lines(&detail.extras),
    });
    canonicalize_disc_snapshot_hex_fields(&mut snapshot);
    snapshot
}

// DumperInfo needs FromRow
impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for DumperInfo {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            user_id: row.try_get("user_id")?,
            username: row.try_get("username")?,
        })
    }
}
