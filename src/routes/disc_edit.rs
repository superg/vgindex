use askama::Template;
use axum::{
    extract::{rejection::PathRejection, Path, State},
    http::StatusCode,
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
    Router,
};
use axum_extra::extract::Form;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::auth::{
    csrf,
    middleware::{AuthenticatedUser, RequireAuth},
};
use crate::config::SiteConfig;
use crate::filters;
use crate::db::models::*;
use crate::error::{AppError, AppResult};
use crate::hex_case::{normalize_dat_hash_case, normalize_sbi_hex_case};
use crate::services::{disc_service, queue_service, validation};
use crate::AppState;

const ADD_DISC_MATCH_LOOKUP_ERROR: &str =
    "Disc matching: could not check existing discs. Please try again.";
const STALE_DRAFT_FORM_ERROR: &str =
    "This draft changed after the form was loaded. Reload the draft and try again.";
const NEW_RINGCODE_EDIT_ERROR: &str = "Ring Codes: new entries must be submitted through Add Disc.";

fn add_disc_match_lookup_errors() -> Vec<String> {
    vec![ADD_DISC_MATCH_LOOKUP_ERROR.to_string()]
}

fn one_or_many_strings<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de;

    struct Visitor;
    impl<'de> de::Visitor<'de> for Visitor {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a string or sequence of strings")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Vec<String>, E> {
            Ok(vec![v.to_string()])
        }
        fn visit_seq<S: de::SeqAccess<'de>>(self, mut seq: S) -> Result<Vec<String>, S::Error> {
            let mut v = Vec::new();
            while let Some(s) = seq.next_element()? {
                v.push(s);
            }
            Ok(v)
        }
    }

    deserializer.deserialize_any(Visitor)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/disc/{id}/edit", get(edit_page).post(edit_submit))
        .route("/disc/submit", get(add_page).post(add_submit))
}

fn user_queue_url(username: &str) -> String {
    format!("/queue?submitter={}", urlencoding::encode(username))
}

pub(crate) fn user_drafts_url(username: &str) -> String {
    format!(
        "/queue?status=Draft&submitter={}",
        urlencoding::encode(username)
    )
}

pub(crate) fn generate_submission_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn submission_token_for_render(token: &str) -> String {
    let token = token.trim();
    if token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        token.to_ascii_lowercase()
    } else {
        generate_submission_token()
    }
}

fn submission_fingerprint(form: &DiscEditForm) -> String {
    let mut fingerprint_form = form.clone();
    fingerprint_form.submission_token.clear();
    let bytes = serde_json::to_vec(&fingerprint_form)
        .expect("serializing a disc submission form should not fail");
    hex::encode(Sha256::digest(bytes))
}

fn processed_submission_redirect(submission: &DiscSubmission) -> Response {
    if submission.status == SubmissionStatus::Approved {
        if let Some(disc_id) = submission.target_disc_id {
            return Redirect::to(&format!("/disc/{disc_id}")).into_response();
        }
    }
    Redirect::to(&format!("/queue/{}", submission.id)).into_response()
}

#[derive(Template)]
#[template(path = "disc_edit.html")]
pub(crate) struct DiscEditTemplate {
    pub current_user: Option<AuthenticatedUser>,
    pub disc_id: i32,
    pub page_title: String,
    pub submission_token: String,
    pub draft_submission_id: i32,

    pub systems: Vec<SystemOption>,
    pub media_types_all: Vec<MediaTypeOption>,
    pub categories: Vec<SelectOption>,
    pub tags: Vec<TagOption>,
    pub regions: Vec<CheckOption>,
    pub languages: Vec<CheckOption>,
    pub language_variants: Vec<CheckOption>,

    pub system_code: String,
    pub media_type_code: String,
    pub media_has_ss: bool,
    pub max_layers: u32,
    pub media_layers_json: String,
    pub systems_media_json: String,
    pub systems_has_flags_json: String,
    pub edition_suggestions_json: String,
    pub submit_as_usernames_json: String,
    pub media_rom_extensions_json: String,
    pub media_is_cd_json: String,

    pub title: String,
    pub show_title_foreign: bool,
    pub title_foreign: String,
    pub title_alternative: String,
    pub show_disc_number: bool,
    pub disc_number: String,
    pub show_disc_title: bool,
    pub disc_title: String,
    pub show_disc_title_foreign: bool,
    pub disc_title_foreign: String,
    pub filename_suffix: String,
    pub show_filename_suffix: bool,

    pub show_serial: bool,
    pub serials: Vec<HighlightedValue>,
    pub show_version: bool,
    pub version: String,
    pub show_edition: bool,
    pub editions: Vec<HighlightedValue>,
    pub editions_foreign: Vec<HighlightedValue>,
    pub show_barcode: bool,
    pub barcodes: Vec<HighlightedValue>,

    pub ring_codes_json: String,
    pub ring_highlights_json: String,
    pub can_add_ringcode_entries: bool,

    pub comments: String,
    pub contents: String,

    pub show_error_count: bool,
    pub error_count: String,
    pub show_exe_date: bool,
    pub exe_date_label: &'static str,
    pub exe_date: String,
    pub internal_serial: String,
    pub volume_label: String,
    pub show_edc: bool,
    pub edc_value: String,

    pub layerbreaks: Vec<String>,
    pub show_pvd: bool,
    pub pvd_hex: String,
    pub show_pic: bool,
    pub media_has_pic_json: String,
    pub media_has_dummy_layer_json: String,
    pub pic_hex: String,
    pub show_bca: bool,
    pub bca_hex: String,
    pub show_bca_mastering: bool,
    pub bca_masterings: Vec<HighlightedValue>,
    pub show_header: bool,
    pub header_hex: String,
    pub show_dmi: bool,
    pub media_has_dmi_json: String,
    pub dmi_hex: String,

    pub show_universal_hash: bool,
    pub show_protection: bool,
    pub protection: String,
    pub show_sector_ranges: bool,
    pub sector_ranges_text: String,
    pub show_sbi: bool,
    pub sbi: String,
    pub universal_hash: String,
    pub has_sample_start: bool,

    pub cue: String,
    pub files_xml: String,
    pub show_extras: bool,
    pub media_has_ss_json: String,
    pub extras: String,

    pub status: String,

    pub is_add_mode: bool,
    pub add_requires_system_media: bool,
    pub dump_log: String,
    pub dump_log_required: bool,
    pub extra_upload_url: String,
    pub show_submit_as: bool,
    pub submit_as_username: String,
    pub show_save_as_draft: bool,
    pub show_submit_to_queue: bool,

    pub submit_button_text: String,
    pub validation_errors: Vec<String>,
    pub linked_validation_errors: Vec<LinkedValidationError>,
    pub validation_result: String,
    pub validation_result_disc_id: i32,
    pub validation_result_disc_title: String,
    pub validation_result_suffix: String,

    pub is_review_mode: bool,
    pub can_retarget_submission: bool,
    pub retarget_disc_id_input: String,
    pub review_base_hash: String,
    pub changed_fields: Vec<String>,
    pub review_annotations: Vec<ReviewAnnotation>,
    pub review_old_multiline: Vec<ReviewOldMultiline>,
    pub submission_id: i32,
    pub submission_revision: i64,
    pub submission_type_display: String,
    pub submitter_id: i32,
    pub submitter_name: String,
    pub submission_comment: String,
    pub submission_comment_input: String,
    pub dump_log_display: String,
    pub extra_upload_url_display: String,
    pub submission_status: String,
    pub reviewer_id: i32,
    pub reviewer_name: String,
    pub review_comment_display: String,
    pub review_comment_input: String,
    pub created_at_display: String,
    pub reviewed_at_display: String,
    pub changes_original_json: String,
    pub changes_json: String,
}
impl SiteConfig for DiscEditTemplate {}

impl DiscEditTemplate {
    /// Stored data can hold fewer foreign editions than editions, so look up
    /// by index instead of assuming the two lists line up.
    fn edition_foreign_at(&self, index: &usize) -> Option<&HighlightedValue> {
        self.editions_foreign.get(*index)
    }
}

impl DiscEditTemplate {
    pub fn ring_codes_display_json(&self) -> String {
        let Ok(mut entries) = serde_json::from_str::<serde_json::Value>(&self.ring_codes_json)
        else {
            return self.ring_codes_json.clone();
        };
        let layers = entries
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get_mut("layers")?.as_array_mut())
            .flatten()
            .filter_map(serde_json::Value::as_object_mut);
        for layer in layers {
            for value in layer.values_mut() {
                if let Some(text) = value.as_str() {
                    *value = disc_service::ring_display_value(text).into();
                }
            }
        }
        entries.to_string()
    }

    pub fn has_selected_language_variants(&self) -> bool {
        self.language_variants.iter().any(|language| language.selected)
    }

    pub fn language_required_by_variant(&self, language_code: &str) -> bool {
        self.language_variants.iter().any(|variant| {
            variant.selected && variant.base_language.as_str() == language_code
        })
    }

    pub fn highlight_class(&self, field: &str) -> &str {
        for f in &self.changed_fields {
            if f.len() > field.len() && f.as_bytes()[field.len()] == b':' && f.starts_with(field) {
                return match &f[field.len() + 1..] {
                    "changed" => "field-changed",
                    "added" => "field-added",
                    "removed" => "field-removed",
                    "same" => "field-same",
                    "not_submitted" => "field-not-submitted",
                    _ => "",
                };
            }
        }
        ""
    }

    pub fn annotations_for(&self, field: &str) -> Vec<ReviewAnnotation> {
        self.review_annotations
            .iter()
            .filter(|annotation| annotation.field == field)
            .cloned()
            .collect()
    }

    pub fn has_annotations_for(&self, field: &str) -> bool {
        self.review_annotations
            .iter()
            .any(|annotation| annotation.field == field)
    }

    pub fn has_old_multiline(&self, field: &str) -> bool {
        self.review_old_multiline
            .iter()
            .any(|old_text| old_text.field == field)
    }

    pub fn old_multiline(&self, field: &str) -> String {
        self.review_old_multiline
            .iter()
            .find(|old_text| old_text.field == field)
            .map(|old_text| old_text.value.clone())
            .unwrap_or_default()
    }
}

pub(crate) struct SystemOption {
    pub code: String,
    pub name: String,
    pub selected: bool,
}

pub(crate) struct MediaTypeOption {
    pub code: String,
    pub name: String,
    pub selected: bool,
    pub hidden: bool,
}

pub(crate) struct SelectOption {
    pub value: String,
    pub name: String,
    pub selected: bool,
}

pub(crate) struct CheckOption {
    pub value: String,
    pub name: String,
    pub code: String,
    pub base_language: String,
    pub selected: bool,
    pub highlight: String,
    pub common: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct TagOption {
    pub value: String,
    pub name: String,
    pub selected: bool,
    pub highlight: String,
}

pub(crate) struct HighlightedValue {
    pub value: String,
    pub highlight: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewAnnotation {
    pub field: String,
    pub label: String,
    pub kind: String,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewOldMultiline {
    pub field: String,
    pub value: String,
}

#[derive(sqlx::FromRow)]
pub(crate) struct EditMediaTypeRow {
    pub code: String,
    pub name: String,
    pub layer_count: i32,
    pub pic: bool,
    pub dmi: bool,
    pub rom_extension: String,
    pub has_dummy_layer: bool,
    pub has_ss: bool,
}

#[derive(sqlx::FromRow)]
pub(crate) struct CategoryRow {
    #[allow(dead_code)]
    pub id: i32,
    pub name: String,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub(crate) struct TagRow {
    pub name: String,
}

pub(crate) struct EditRefData {
    pub all_systems: Vec<System>,
    pub all_media_types: Vec<EditMediaTypeRow>,
    pub all_categories: Vec<CategoryRow>,
    pub all_tags: Vec<TagRow>,
    pub all_regions: Vec<Region>,
    pub all_languages: Vec<Language>,
}

pub(crate) async fn fetch_ref_data(pool: &sqlx::PgPool) -> AppResult<EditRefData> {
    let all_systems = disc_service::get_all_systems(pool).await?;
    let all_media_types: Vec<EditMediaTypeRow> = sqlx::query_as(
        "SELECT code, name, layer_count, pic, rom_extension, has_dummy_layer, has_ss, dmi FROM media_types ORDER BY name",
    )
    .fetch_all(pool)
    .await?;
    let all_categories: Vec<CategoryRow> =
        sqlx::query_as("SELECT id, name FROM categories ORDER BY name")
            .fetch_all(pool)
            .await?;
    let all_tags: Vec<TagRow> = sqlx::query_as("SELECT name FROM tags ORDER BY sort_order NULLS LAST, LOWER(name), name")
        .fetch_all(pool)
        .await?;
    let all_regions: Vec<Region> = sqlx::query_as("SELECT * FROM regions ORDER BY sort_order")
        .fetch_all(pool)
        .await?;
    let all_languages: Vec<Language> = sqlx::query_as(
        "SELECT TRIM(code)::TEXT AS code, name, flag_code, sort_order, NULL::TEXT AS base_code FROM languages
         UNION ALL
         SELECT TRIM(l.code)::TEXT || '-' || TRIM(lv.code)::TEXT AS code,
                lv.name, lv.flag_code, l.sort_order, TRIM(l.code)::TEXT AS base_code
         FROM language_variants lv
         JOIN languages l ON l.code = lv.language_code
         ORDER BY sort_order, name",
    )
    .fetch_all(pool)
    .await?;
    Ok(EditRefData {
        all_systems,
        all_media_types,
        all_categories,
        all_tags,
        all_regions,
        all_languages,
    })
}

pub(crate) fn build_systems_json(all_systems: &[System]) -> (String, String) {
    let mut systems_media_map = serde_json::Map::new();
    let mut systems_has_flags_map = serde_json::Map::new();
    for s in all_systems {
        systems_media_map.insert(s.code.clone(), serde_json::json!(s.media_types));
        systems_has_flags_map.insert(
            s.code.clone(),
            serde_json::json!({
                "has_extras": s.has_extras,
                "has_dec_iso": s.has_dec_iso,
                "has_title_foreign": s.has_title_foreign,
                "has_disc_number": s.has_disc_number,
                "has_disc_title": s.has_disc_title,
                "has_disc_title_foreign": s.has_disc_title_foreign,
                "has_serial": s.has_serial,
                "has_version": s.has_version,
                "has_edition": s.has_edition,
                "has_barcode": s.has_barcode,
                "has_exe_date": s.has_exe_date,
                "has_main_exe": s.has_main_exe,
                "has_edc": s.has_edc,
                "has_error_count": s.has_error_count,
                "has_universal_hash": s.has_universal_hash,
                "has_pvd": s.has_pvd,
                "has_bca": s.has_bca,
                "has_dmi": s.has_dmi,
                "has_header": s.has_header,
                "has_protection": s.has_protection,
                "has_sector_ranges": s.has_sector_ranges,
                "has_sbi": s.has_sbi,
                "has_sample_start": s.has_sample_start,
                "has_offset_extra": s.has_offset_extra,
                "has_internal_serial": s.has_internal_serial,
                "has_volume_label": s.has_volume_label,
            }),
        );
    }
    let systems_media_json =
        serde_json::to_string(&systems_media_map).unwrap_or_else(|_| "{}".into());
    let systems_has_flags_json =
        serde_json::to_string(&systems_has_flags_map).unwrap_or_else(|_| "{}".into());
    (systems_media_json, systems_has_flags_json)
}

pub(crate) async fn build_edition_suggestions_json(state: &AppState) -> AppResult<String> {
    let suggestions = state.edition_suggestions.get(&state.pool).await?;
    Ok(serde_json::to_string(&suggestions).unwrap_or_else(|_| "{}".into()))
}

pub(crate) async fn build_submit_as_usernames_json(pool: &sqlx::PgPool) -> AppResult<String> {
    let usernames: Vec<String> =
        sqlx::query_scalar("SELECT username FROM users ORDER BY LOWER(username), username")
            .fetch_all(pool)
            .await?;
    Ok(serde_json::to_string(&usernames).unwrap_or_else(|_| "[]".into()))
}

const FIND_OR_CREATE_USER_SQL: &str = "INSERT INTO users (username)
         VALUES ($1)
         ON CONFLICT (username) DO UPDATE SET username = EXCLUDED.username
         RETURNING id";

fn normalize_submit_as_username(username: Option<&str>) -> Result<String, &'static str> {
    let username = username.unwrap_or("").trim();
    if username.is_empty() {
        return Err("cannot be empty");
    }
    if username.chars().count() > 64 {
        return Err("must be 64 characters or fewer");
    }
    Ok(username.to_string())
}

fn trimmed_nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn is_valid_http_url(value: &str) -> bool {
    reqwest::Url::parse(value)
        .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .unwrap_or(false)
}

fn validate_max_chars(errors: &mut Vec<String>, label: &str, value: Option<&str>, max: usize) {
    if value.is_some_and(|value| value.trim().chars().count() > max) {
        errors.push(format!("{label}: must be {max} characters or fewer"));
    }
}

fn validate_add_submission_logs(form: &DiscEditForm, logs_optional: bool) -> Vec<String> {
    let dump_log = trimmed_nonempty(form.dump_log.as_deref());
    let logs_url = trimmed_nonempty(form.extra_upload_url.as_deref());
    let is_logless_system = matches!(
        Some(form.system_code.as_str()),
        Some("WIIU") | Some("GC") | Some("WII")
    );

    let mut errors = Vec::new();
    if !logs_optional && dump_log.is_none() {
        errors.push("Dump Log: cannot be empty".to_string());
    }
    if !logs_optional && !is_logless_system && logs_url.is_none() {
        errors.push("Logs Archive URL: cannot be empty".to_string());
    }
    if let Some(logs_url) = logs_url {
        if !is_valid_http_url(logs_url) {
            errors.push("Logs Archive URL: must be a valid URL".to_string());
        }
        if logs_url.chars().count() > 512 {
            errors.push("Logs Archive URL: must be 512 characters or fewer".to_string());
        }
    }
    errors
}

#[cfg(test)]
fn generated_name_key(name: &str) -> String {
    name.to_lowercase()
}

#[cfg(test)]
fn generated_disc_name(
    title: &str,
    region_names: &[String],
    language_codes: &[String],
    disc_number: Option<&str>,
    disc_title: Option<&str>,
    filename_suffix: Option<&str>,
) -> String {
    build_rom_base_name(
        title.trim(),
        region_names,
        language_codes,
        disc_number.map(str::trim).filter(|s| !s.is_empty()),
        disc_title.map(str::trim).filter(|s| !s.is_empty()),
        filename_suffix.map(str::trim).filter(|s| !s.is_empty()),
    )
}

#[cfg(test)]
pub(crate) fn form_status_is_active(form: &DiscEditForm) -> bool {
    normalized_disc_status(&form.status) != "Disabled"
}

fn preserve_existing_status_for_submission(
    form: &mut DiscEditForm,
    detail: &DiscDetail,
    can_edit_directly: bool,
) {
    if !can_edit_directly {
        form.status = detail.disc.status.to_string();
    }
}

fn validate_submit_as_for_add(form: &DiscEditForm, can_submit_as: bool) -> Vec<String> {
    if !can_submit_as {
        return Vec::new();
    }
    match normalize_submit_as_username(form.submit_as.as_deref()) {
        Ok(_) => Vec::new(),
        Err(message) => vec![format!("Submit As: {message}")],
    }
}

fn validate_edit_submission_comment(form: &DiscEditForm, can_edit_directly: bool) -> Vec<String> {
    if can_edit_directly || trimmed_nonempty(form.submission_comment.as_deref()).is_some() {
        Vec::new()
    } else {
        vec!["Submission Comment: required when submitting an edit".to_string()]
    }
}

fn validate_draft_resubmission_comment(
    form: &DiscEditForm,
    submission: Option<&DiscSubmission>,
) -> Vec<String> {
    if submission.is_some_and(|submission| {
        submission.submission_revision > 0
            || submission.reviewer_id.is_some()
            || submission.reviewed_at.is_some()
    })
        && trimmed_nonempty(form.submission_comment.as_deref()).is_none()
    {
        vec!["Submission Comment: required when resubmitting a returned draft".to_string()]
    } else {
        Vec::new()
    }
}

fn enforce_add_filename_suffix_access(
    form: &mut DiscEditForm,
    draft_submission: Option<&DiscSubmission>,
    can_edit_directly: bool,
) -> AppResult<()> {
    if can_edit_directly {
        return Ok(());
    }

    form.filename_suffix = match draft_submission {
        Some(submission) => {
            let snapshot = queue_service::resolve_submission_snapshot(
                &serde_json::json!({}),
                &submission.changes,
            )?;
            snapshot["filename_suffix"].as_str().map(str::to_string)
        }
        None => None,
    };
    Ok(())
}

fn submit_as_username_for_form(username: &str, form: &DiscEditForm, can_submit_as: bool) -> String {
    if !can_submit_as {
        return String::new();
    }
    form.submit_as.as_deref().unwrap_or(username).to_string()
}

async fn find_or_create_submit_as_user(pool: &sqlx::PgPool, username: &str) -> AppResult<i32> {
    let username = normalize_submit_as_username(Some(username))
        .map_err(|message| AppError::BadRequest(format!("Submit As: {message}")))?;
    let user_id: i32 = sqlx::query_scalar(FIND_OR_CREATE_USER_SQL)
        .bind(username)
        .fetch_one(pool)
        .await?;
    Ok(user_id)
}

pub(crate) fn build_media_rom_extensions_json(all_media_types: &[EditMediaTypeRow]) -> String {
    let mut map = serde_json::Map::new();
    for m in all_media_types {
        map.insert(m.code.clone(), serde_json::json!(m.rom_extension));
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

pub(crate) fn build_media_is_cd_json(all_media_types: &[EditMediaTypeRow]) -> String {
    let mut map = serde_json::Map::new();
    for m in all_media_types {
        map.insert(
            m.code.clone(),
            serde_json::json!(is_cd_rom_extension(&m.rom_extension)),
        );
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

pub(crate) fn build_media_layers_json(all_media_types: &[EditMediaTypeRow]) -> String {
    let mut media_layers_map = serde_json::Map::new();
    for m in all_media_types {
        media_layers_map.insert(m.code.clone(), serde_json::json!(m.layer_count));
    }
    serde_json::to_string(&media_layers_map).unwrap_or_else(|_| "{}".into())
}

pub(crate) fn build_media_has_dummy_layer_json(all_media_types: &[EditMediaTypeRow]) -> String {
    let mut map = serde_json::Map::new();
    for m in all_media_types {
        map.insert(m.code.clone(), serde_json::json!(m.has_dummy_layer));
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

pub(crate) fn build_media_has_pic_json(all_media_types: &[EditMediaTypeRow]) -> String {
    let mut map = serde_json::Map::new();
    for m in all_media_types {
        map.insert(m.code.clone(), serde_json::json!(m.pic));
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

pub(crate) fn build_media_has_dmi_json(all_media_types: &[EditMediaTypeRow]) -> String {
    let mut map = serde_json::Map::new();
    for m in all_media_types {
        map.insert(m.code.clone(), serde_json::json!(m.dmi));
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

pub(crate) fn build_media_has_ss_json(all_media_types: &[EditMediaTypeRow]) -> String {
    let mut map = serde_json::Map::new();
    for m in all_media_types {
        map.insert(m.code.clone(), serde_json::json!(m.has_ss));
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".into())
}

pub(crate) fn dmi_available_for_selection(
    all_systems: &[System],
    all_media_types: &[EditMediaTypeRow],
    system_code: &str,
    media_code: &str,
) -> bool {
    all_systems
        .iter()
        .find(|system| system.code == system_code)
        .zip(all_media_types.iter().find(|media| media.code == media_code))
        .map_or(false, |(system, media)| system.has_dmi && media.dmi)
}

pub(crate) fn media_code_is_cd(all_media_types: &[EditMediaTypeRow], media_code: &str) -> bool {
    all_media_types
        .iter()
        .find(|m| m.code == media_code)
        .map_or(false, |m| is_cd_rom_extension(&m.rom_extension))
}

pub(crate) fn media_has_ss(all_media_types: &[EditMediaTypeRow], media_code: &str) -> bool {
    all_media_types
        .iter()
        .find(|media| media.code == media_code)
        .is_some_and(|media| media.has_ss)
}

pub(crate) fn system_media_has_extras_for_selection(
    all_systems: &[System],
    all_media_types: &[EditMediaTypeRow],
    system_code: &str,
    media_code: &str,
) -> bool {
    let system = all_systems.iter().find(|system| system.code == system_code);
    let media_is_cd = media_code_is_cd(all_media_types, media_code);
    (system.is_some_and(|system| system.has_extras) && media_is_cd)
        || (system.is_some_and(|system| system.has_dec_iso) && !media_is_cd)
        || media_has_ss(all_media_types, media_code)
}

pub(crate) fn error_count_available_for_selection(
    all_systems: &[System],
    all_media_types: &[EditMediaTypeRow],
    system_code: &str,
    media_code: &str,
) -> bool {
    let Some(system) = all_systems.iter().find(|s| s.code == system_code) else {
        return false;
    };

    system.has_error_count
        && system.media_types.iter().any(|code| code == media_code)
        && media_code_is_cd(all_media_types, media_code)
}

pub(crate) fn sbi_available_for_selection(
    all_systems: &[System],
    all_media_types: &[EditMediaTypeRow],
    system_code: &str,
    media_code: &str,
) -> bool {
    let Some(system) = all_systems.iter().find(|s| s.code == system_code) else {
        return false;
    };

    system.has_sbi
        && system.media_types.iter().any(|code| code == media_code)
        && media_code_is_cd(all_media_types, media_code)
}

pub(crate) fn build_system_options(all_systems: &[System], selected: &str) -> Vec<SystemOption> {
    let mut systems: Vec<SystemOption> = all_systems
        .iter()
        .map(|s| SystemOption {
            code: s.code.clone(),
            name: s.system_name(),
            selected: s.code == selected,
        })
        .collect();
    systems.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    systems
}

fn build_add_system_options(all_systems: &[System], selected: &str) -> Vec<SystemOption> {
    let mut systems = build_system_options(all_systems, selected);
    systems.insert(
        0,
        SystemOption {
            code: String::new(),
            name: String::new(),
            selected: selected.trim().is_empty(),
        },
    );
    systems
}

pub(crate) fn build_media_options(
    all_media_types: &[EditMediaTypeRow],
    selected: &str,
) -> Vec<MediaTypeOption> {
    all_media_types
        .iter()
        .map(|m| MediaTypeOption {
            code: m.code.clone(),
            name: m.name.clone(),
            selected: m.code == selected,
            hidden: false,
        })
        .collect()
}

fn build_add_media_options(
    all_media_types: &[EditMediaTypeRow],
    selected_system: &str,
    selected_media: &str,
) -> Vec<MediaTypeOption> {
    let system_is_blank = selected_system.trim().is_empty();
    let mut options = Vec::with_capacity(all_media_types.len() + 1);
    options.push(MediaTypeOption {
        code: String::new(),
        name: String::new(),
        selected: selected_media.trim().is_empty(),
        hidden: !system_is_blank,
    });
    options.extend(all_media_types.iter().map(|m| MediaTypeOption {
        code: m.code.clone(),
        name: m.name.clone(),
        selected: m.code == selected_media,
        hidden: system_is_blank,
    }));
    options
}

pub(crate) fn build_category_options(
    all_categories: &[CategoryRow],
    selected: &str,
) -> Vec<SelectOption> {
    all_categories
        .iter()
        .map(|c| SelectOption {
            value: c.name.clone(),
            name: c.name.clone(),
            selected: selected == c.name,
        })
        .collect()
}

pub(crate) fn build_tag_options(all_tags: &[TagRow], selected_names: &[String]) -> Vec<TagOption> {
    let mut options: Vec<TagOption> = all_tags
        .iter()
        .map(|tag| TagOption {
            value: tag.name.clone(),
            name: tag.name.clone(),
            selected: selected_names.iter().any(|name| name == &tag.name),
            highlight: String::new(),
        })
        .collect();
    for name in selected_names {
        if name.trim().is_empty()
            || options
                .iter()
                .any(|option| option.value.as_str() == name.as_str())
        {
            continue;
        }
        options.push(TagOption {
            value: name.clone(),
            name: format!("{name} (missing from tag catalog)"),
            selected: true,
            highlight: String::new(),
        });
    }
    options
}

pub(crate) fn validate_tag_selection(tags: &[String], all_tags: &[TagRow]) -> Vec<String> {
    let allowed: std::collections::HashSet<&str> =
        all_tags.iter().map(|tag| tag.name.as_str()).collect();
    let mut unknown: Vec<String> = tags
        .iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty() && !allowed.contains(tag))
        .map(str::to_string)
        .collect();
    unknown.sort();
    unknown.dedup();

    if unknown.is_empty() {
        Vec::new()
    } else {
        vec![format!("Tags: unknown tag(s): {}", unknown.join(", "))]
    }
}

fn build_add_category_options(all_categories: &[CategoryRow], selected: &str) -> Vec<SelectOption> {
    let mut categories = Vec::with_capacity(all_categories.len() + 1);
    categories.push(SelectOption {
        value: String::new(),
        name: String::new(),
        selected: selected.trim().is_empty(),
    });
    categories.extend(build_category_options(all_categories, selected));
    categories
}

pub(crate) fn build_check_options(all: &[Region], selected_codes: &[String]) -> Vec<CheckOption> {
    const COMMON_REGIONS: &[&str] = &[
        "Asia",
        "Australia",
        "Europe",
        "France",
        "Germany",
        "Italy",
        "Japan",
        "Korea",
        "Netherlands",
        "Poland",
        "Portugal",
        "Russia",
        "Spain",
        "UK",
        "USA",
    ];
    let mut options: Vec<CheckOption> = all
        .iter()
        .map(|r| CheckOption {
            value: r.code.trim().to_string(),
            name: r.name.clone(),
            code: r.flag_code.trim().to_lowercase(),
            base_language: String::new(),
            selected: selected_codes.iter().any(|c| c.trim() == r.code.trim()),
            highlight: String::new(),
            common: COMMON_REGIONS.iter().any(|name| *name == r.name),
        })
        .collect();
    options.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    options
}

pub(crate) fn build_lang_check_options(
    all: &[Language],
    selected_codes: &[String],
) -> Vec<CheckOption> {
    const COMMON_LANGUAGES: &[&str] = &[
        "Danish",
        "Dutch",
        "English",
        "Finnish",
        "French",
        "German",
        "Italian",
        "Japanese",
        "Korean",
        "Norwegian",
        "Polish",
        "Portuguese",
        "Russian",
        "Spanish",
        "Swedish",
    ];
    let selected_codes = disc_service::include_base_languages(selected_codes.to_vec());
    let mut options: Vec<CheckOption> = all
        .iter()
        .map(|l| {
            let value = l.code.trim().to_string();
            CheckOption {
                base_language: l.base_code.clone().unwrap_or_default(),
                selected: selected_codes.contains(&value),
                value,
                name: l.name.clone(),
                code: l.flag_code.trim().to_lowercase(),
                highlight: String::new(),
                common: COMMON_LANGUAGES.iter().any(|name| *name == l.name),
            }
        })
        .collect();
    options.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    options
}

pub(crate) fn build_language_option_groups(
    all: &[Language],
    selected_codes: &[String],
) -> (Vec<CheckOption>, Vec<CheckOption>) {
    let (language_variants, languages): (Vec<_>, Vec<_>) =
        build_lang_check_options(all, selected_codes)
            .into_iter()
            .partition(|option| !option.base_language.is_empty());
    (languages, language_variants)
}

pub(crate) fn max_layers_for_media(all_media_types: &[EditMediaTypeRow], code: &str) -> u32 {
    all_media_types
        .iter()
        .find(|m| m.code == code)
        .map(|m| m.layer_count as u32)
        .unwrap_or(1)
}

pub(crate) fn dmi_length_for_selection(
    all_systems: &[System],
    system_code: &str,
    media_code: &str,
) -> usize {
    all_systems
        .iter()
        .find(|s| s.code == system_code)
        .map_or(crate::db::models::FULL_DMI_LENGTH as usize, |s| {
            s.dmi_length_for_media_code(media_code)
        })
}

pub(crate) fn ring_layers(media_layers: u32) -> u32 {
    media_layers + 1
}

fn add_requires_system_media(is_add_mode: bool, system_code: &str, media_type: &str) -> bool {
    is_add_mode && (system_code.trim().is_empty() || media_type.trim().is_empty())
}

async fn edit_page(
    State(state): State<AppState>,
    RequireAuth(user): RequireAuth,
    id: Result<Path<i32>, PathRejection>,
) -> AppResult<Html<String>> {
    let id = crate::routes::path_i32(id)?;
    let detail = disc_service::get_disc_detail(&state.pool, id).await?;
    disc_service::ensure_disc_status_visible(
        detail.disc.status,
        user.role.can_view_disabled_discs(),
    )?;
    let ref_data = fetch_ref_data(&state.pool).await?;

    let disc_region_codes: Vec<String> =
        sqlx::query_scalar("SELECT region_code FROM disc_regions WHERE disc_id = $1")
            .bind(id)
            .fetch_all(&state.pool)
            .await?;
    let disc_lang_codes: Vec<String> = sqlx::query_scalar(
        "SELECT TRIM(language_code)::TEXT AS code FROM disc_languages WHERE disc_id = $1
         UNION ALL
         SELECT TRIM(l.code)::TEXT || '-' || TRIM(lv.code)::TEXT
         FROM disc_language_variants dlv
         JOIN language_variants lv
           ON lv.language_code = dlv.language_code AND lv.code = dlv.variant_code
         JOIN languages l ON l.code = lv.language_code
         WHERE dlv.disc_id = $1",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;

    let (systems_media_json, systems_has_flags_json) = build_systems_json(&ref_data.all_systems);
    let media_layers_json = build_media_layers_json(&ref_data.all_media_types);
    let media_rom_extensions_json = build_media_rom_extensions_json(&ref_data.all_media_types);
    let media_is_cd_json = build_media_is_cd_json(&ref_data.all_media_types);
    let media_has_pic_json = build_media_has_pic_json(&ref_data.all_media_types);
    let media_has_dmi_json = build_media_has_dmi_json(&ref_data.all_media_types);
    let media_has_ss_json = build_media_has_ss_json(&ref_data.all_media_types);
    let media_has_dummy_layer_json = build_media_has_dummy_layer_json(&ref_data.all_media_types);
    let edition_suggestions_json = build_edition_suggestions_json(&state).await?;
    let max_layers = detail.disc.media_type.max_layers();
    let ring_layer_count = ring_layers(max_layers);

    let mut sorted_ring_entries = detail.ring_entries.clone();
    disc_service::sort_ring_entry_views(&mut sorted_ring_entries, ring_layer_count as usize);
    let rom_extension = detail.disc.media_type.rom_extension();
    let ring_data: Vec<serde_json::Value> = sorted_ring_entries
        .iter()
        .map(|e| {
            let layers: Vec<serde_json::Value> = (0..ring_layer_count)
                .map(|li| {
                    let layer = e.layers.iter().find(|l| l.layer == li as i32);
                    serde_json::json!({
                        "mastering_code": layer.and_then(|l| l.mastering_code.as_deref()).unwrap_or(""),
                        "mastering_sid": layer.and_then(|l| l.mastering_sid.as_deref()).unwrap_or(""),
                        "mould_sids": layer.map(|l| normalize_csv_field(&l.mould_sids)).unwrap_or_default(),
                        "toolstamps": layer.map(|l| normalize_csv_field(&l.toolstamps)).unwrap_or_default(),
                        "additional_moulds": layer.map(|l| normalize_csv_field(&l.additional_moulds)).unwrap_or_default(),
                    })
                })
                .collect();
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
        })
        .collect();
    let ring_codes_json = serde_json::to_string(&ring_data).unwrap_or_else(|_| "[]".into());

    let total_tracks = detail
        .files
        .iter()
        .filter(|f| f.track_number.is_some())
        .count();
    let files_xml = detail
        .files
        .iter()
        .filter(|f| f.track_number.is_some())
        .map(|f| {
            let name =
                build_simple_track_name(f.track_number.as_deref(), total_tracks, rom_extension);
            format!(
                r#"<rom name="{}" size="{}" crc="{}" md5="{}" sha1="{}" />"#,
                name,
                f.size,
                f.crc32.to_ascii_lowercase(),
                f.md5.to_ascii_lowercase(),
                f.sha1.to_ascii_lowercase()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let sector_ranges_text = detail
        .sector_ranges
        .iter()
        .map(|r| format!("{}-{}", r.range_start, r.range_end))
        .collect::<Vec<_>>()
        .join("\n");

    let page_title = format_display_title(
        &detail.disc.title,
        detail.disc.disc_number.as_deref(),
        detail.disc.disc_title.as_deref(),
        detail.disc.filename_suffix.as_deref(),
    );
    let (languages, language_variants) = build_language_option_groups(&ref_data.all_languages, &disc_lang_codes);

    Ok(Html(
        DiscEditTemplate {
            current_user: Some(user.clone()),
            disc_id: id,
            page_title,
            submission_token: generate_submission_token(),
            draft_submission_id: 0,

            systems: build_system_options(&ref_data.all_systems, &detail.disc.system_code),
            media_types_all: build_media_options(
                &ref_data.all_media_types,
                detail.disc.media_type.code(),
            ),
            categories: build_category_options(
                &ref_data.all_categories,
                &detail.disc.category.to_string(),
            ),
            tags: build_tag_options(&ref_data.all_tags, &detail.tags),
            regions: build_check_options(&ref_data.all_regions, &disc_region_codes),
            languages,
            language_variants,

            system_code: detail.disc.system_code.clone(),
            media_type_code: detail.disc.media_type.code().to_string(),
            media_has_ss: detail.disc.media_type.has_ss(),
            max_layers,
            media_layers_json,
            systems_media_json,
            systems_has_flags_json,
            edition_suggestions_json,
            submit_as_usernames_json: "[]".to_string(),
            media_rom_extensions_json,
            media_is_cd_json,

            title: detail.disc.title.clone(),
            show_title_foreign: detail.system.has_title_foreign,
            title_foreign: detail.disc.title_foreign.clone().unwrap_or_default(),
            title_alternative: detail.disc.title_alternative.clone().unwrap_or_default(),
            show_disc_number: detail.system.has_disc_number,
            disc_number: detail.disc.disc_number.clone().unwrap_or_default(),
            show_disc_title: detail.system.has_disc_title,
            disc_title: detail.disc.disc_title.clone().unwrap_or_default(),
            show_disc_title_foreign: detail.system.has_disc_title_foreign,
            disc_title_foreign: detail.disc.disc_title_foreign.clone().unwrap_or_default(),
            filename_suffix: detail.disc.filename_suffix.clone().unwrap_or_default(),
            show_filename_suffix: true,

            show_serial: detail.system.has_serial,
            serials: detail
                .disc
                .serial
                .iter()
                .cloned()
                .map(|s| HighlightedValue {
                    value: s,
                    highlight: String::new(),
                })
                .collect(),
            show_version: detail.system.has_version,
            version: detail.disc.version.clone().unwrap_or_default(),
            show_edition: detail.system.has_edition,
            editions: detail
                .disc
                .edition
                .iter()
                .cloned()
                .map(|s| HighlightedValue {
                    value: s,
                    highlight: String::new(),
                })
                .collect(),
            editions_foreign: detail
                .disc
                .edition_foreign
                .iter()
                .cloned()
                .map(|s| HighlightedValue {
                    value: s,
                    highlight: String::new(),
                })
                .collect(),
            show_barcode: detail.system.has_barcode,
            barcodes: detail
                .disc
                .barcode
                .iter()
                .cloned()
                .map(|s| HighlightedValue {
                    value: s,
                    highlight: String::new(),
                })
                .collect(),
            ring_codes_json,
            ring_highlights_json: "[]".to_string(),
            can_add_ringcode_entries: user.role.can_edit_directly(),

            comments: detail.disc.comments.clone().unwrap_or_default(),
            contents: detail.disc.contents.clone().unwrap_or_default(),

            show_error_count: detail
                .system
                .has_error_count_for_media_type(&detail.disc.media_type),
            error_count: detail
                .disc
                .error_count
                .map(|e| e.to_string())
                .unwrap_or_default(),
            show_exe_date: detail.system.has_exe_date,
            exe_date_label: detail.system.exe_date_label(),
            exe_date: detail.disc.exe_date.clone().unwrap_or_default(),
            internal_serial: detail.disc.internal_serial.clone().unwrap_or_default(),
            volume_label: detail.disc.volume_label.clone().unwrap_or_default(),
            show_edc: detail.system.has_edc,
            edc_value: bool_edc_value(detail.disc.edc),

            layerbreaks: detail
                .disc
                .layerbreaks
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|v| v.to_string())
                .collect(),
            show_pvd: detail.system.has_pvd,
            pvd_hex: detail
                .disc
                .pvd
                .as_ref()
                .map(|data| format_pvd_hex_dump(data))
                .unwrap_or_default(),
            show_pic: detail.disc.media_type.has_pic(),
            media_has_pic_json: media_has_pic_json.clone(),
            media_has_dummy_layer_json: media_has_dummy_layer_json.clone(),
            pic_hex: detail
                .disc
                .pic
                .as_ref()
                .map(|data| format_compact_hex(data))
                .unwrap_or_default(),
            show_bca: detail.system.has_bca,
            bca_hex: detail
                .disc
                .bca
                .as_ref()
                .map(|data| format_compact_hex(data))
                .unwrap_or_default(),
            show_bca_mastering: validation::media_allows_bca_mastering(&detail.disc.media_type.code()),
            bca_masterings: detail
                .bca_mastering
                .iter()
                .map(|data| validation::format_bca_mastering_record(data))
                .map(|s| HighlightedValue {
                    value: s,
                    highlight: String::new(),
                })
                .collect(),
            show_header: detail.system.has_header,
            header_hex: detail
                .disc
                .header
                .as_ref()
                .map(|data| format_header_hex_dump(data))
                .unwrap_or_default(),
            show_dmi: dmi_available_for_selection(
                &ref_data.all_systems,
                &ref_data.all_media_types,
                &detail.disc.system_code,
                detail.disc.media_type.code(),
            ),
            media_has_dmi_json: media_has_dmi_json.clone(),
            dmi_hex: detail.disc.dmi.as_deref().map(|data| format_compact_hex(data)).unwrap_or_default(),

            show_universal_hash: detail.system.has_universal_hash,
            show_protection: detail.system.has_protection,
            protection: detail.disc.protection.clone().unwrap_or_default(),
            show_sector_ranges: detail.system.has_sector_ranges,
            sector_ranges_text,
            show_sbi: detail
                .system
                .has_sbi_for_media_type(&detail.disc.media_type),
            sbi: detail
                .disc
                .sbi
                .as_deref()
                .map(normalize_sbi_hex_case)
                .unwrap_or_default(),
            has_sample_start: detail.system.has_sample_start,
            universal_hash: detail
                .disc
                .universal_hash
                .as_ref()
                .map(|bytes| {
                    bytes
                        .iter()
                        .map(|b| format!("{:02x}", b))
                        .collect::<String>()
                })
                .unwrap_or_default(),

            cue: detail
                .disc
                .cue
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|c| simplify_cue(c, rom_extension))
                .unwrap_or_default(),
            files_xml,
            show_extras: (detail.system.has_extras && detail.disc.media_type.is_cd())
                || (detail.system.has_dec_iso && !detail.disc.media_type.is_cd())
                || detail.disc.media_type.has_ss(),
            media_has_ss_json,
            extras: disc_service::format_extras_lines(&detail.extras).join("\n"),

            status: detail.disc.status.to_string(),

            is_add_mode: false,
            add_requires_system_media: false,
            dump_log: String::new(),
            dump_log_required: false,
            extra_upload_url: String::new(),
            show_submit_as: false,
            submit_as_username: String::new(),
            show_save_as_draft: false,
            show_submit_to_queue: false,

            submit_button_text: if user.role.can_edit_directly() {
                "Save".into()
            } else {
                "Submit".into()
            },
            validation_errors: vec![],
            linked_validation_errors: vec![],
            validation_result: String::new(),
            validation_result_disc_id: 0,
            validation_result_disc_title: String::new(),
            validation_result_suffix: String::new(),

            is_review_mode: false,
            can_retarget_submission: false,
            retarget_disc_id_input: String::new(),
            review_base_hash: String::new(),
            changed_fields: vec![],
            review_annotations: vec![],
            review_old_multiline: vec![],
            submission_id: 0,
            submission_revision: 0,
            submission_type_display: String::new(),
            submitter_id: 0,
            submitter_name: String::new(),
            submission_comment: String::new(),
            submission_comment_input: String::new(),
            dump_log_display: String::new(),
            extra_upload_url_display: String::new(),
            submission_status: String::new(),
            reviewer_id: 0,
            reviewer_name: String::new(),
            review_comment_display: String::new(),
            review_comment_input: String::new(),
            created_at_display: String::new(),
            reviewed_at_display: String::new(),
            changes_original_json: String::new(),
            changes_json: String::new(),
        }
        .render()
        .unwrap(),
    ))
}

#[derive(Clone, Deserialize, Serialize)]
pub struct DiscEditForm {
    #[serde(default)]
    pub submission_token: String,
    #[serde(default)]
    pub draft_submission_id: Option<String>,
    #[serde(default)]
    pub submission_revision: Option<String>,
    #[serde(default)]
    pub system_code: String,
    #[serde(default)]
    pub media_type: String,
    #[serde(default)]
    pub title: String,
    pub title_foreign: Option<String>,
    pub title_alternative: Option<String>,
    pub disc_number: Option<String>,
    pub disc_title: Option<String>,
    pub disc_title_foreign: Option<String>,
    pub filename_suffix: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub regions: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub languages: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub serial: Vec<String>,
    pub version: Option<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub edition: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub edition_foreign: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub barcode: Vec<String>,
    pub ring_codes_json: Option<String>,
    pub comments: Option<String>,
    pub contents: Option<String>,
    pub error_count: Option<String>,
    pub exe_date: Option<String>,
    pub internal_serial: Option<String>,
    pub volume_label: Option<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub edc: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub layerbreak: Vec<String>,
    pub pvd: Option<String>,
    pub pic: Option<String>,
    pub bca: Option<String>,
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub bca_mastering: Vec<String>,
    pub header: Option<String>,
    pub dmi: Option<String>,
    pub protection: Option<String>,
    pub sector_ranges: Option<String>,
    pub sbi: Option<String>,
    pub universal_hash: Option<String>,
    #[serde(rename = "cuesheet")]
    pub cue: Option<String>,
    #[serde(rename = "dat")]
    pub files_xml: Option<String>,
    pub extras: Option<String>,
    #[serde(default)]
    pub status: String,
    pub submission_comment: Option<String>,
    pub submit_as: Option<String>,
    pub dump_log: Option<String>,
    pub extra_upload_url: Option<String>,
}

#[derive(Deserialize)]
pub struct DiscEditPostForm {
    #[serde(default, rename = "_csrf")]
    pub csrf_token: String,
    #[serde(default)]
    pub action: String,
    #[serde(flatten)]
    pub disc: DiscEditForm,
}

#[derive(Default)]
pub(crate) struct ValidationResultMessage {
    pub text: String,
    pub disc_id: i32,
    pub disc_title: String,
    pub suffix: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LinkedValidationError {
    pub text: String,
    pub disc_id: i32,
    pub disc_title: String,
}

pub(crate) fn approval_conflicts_to_linked_validation_errors(
    conflicts: Vec<queue_service::ApprovalConflict>,
) -> Vec<LinkedValidationError> {
    conflicts
        .into_iter()
        .map(|conflict| LinkedValidationError {
            text: conflict.text,
            disc_id: conflict.disc_id,
            disc_title: conflict.disc_title,
        })
        .collect()
}

#[derive(sqlx::FromRow)]
struct ValidationResultDiscTitleRow {
    title: String,
    disc_number: Option<String>,
    disc_title: Option<String>,
    filename_suffix: Option<String>,
    has_disc_number: bool,
    has_disc_title: bool,
}

#[derive(Clone, Copy)]
struct FormValidationOptions {
    require_system: bool,
    require_media: bool,
    require_category: bool,
    require_title: bool,
    require_regions: bool,
    require_edc: bool,
    require_cuesheet: bool,
    require_layerbreak: bool,
    require_full_bca_payload: bool,
    single_extra_per_type: bool,
}

impl FormValidationOptions {
    const fn strict() -> Self {
        Self {
            require_system: true,
            require_media: true,
            require_category: true,
            require_title: true,
            require_regions: true,
            require_edc: true,
            require_cuesheet: true,
            require_layerbreak: true,
            require_full_bca_payload: true,
            single_extra_per_type: false,
        }
    }

    const fn edit_submission() -> Self {
        Self {
            require_layerbreak: false,
            ..Self::strict()
        }
    }

    const fn add_submission(is_verification: bool, is_draft: bool) -> Self {
        Self {
            require_system: !is_draft && !is_verification,
            require_media: !is_draft && !is_verification,
            require_category: !is_draft && !is_verification,
            require_title: !is_draft && !is_verification,
            require_regions: !is_draft && !is_verification,
            require_edc: !is_draft && !is_verification,
            require_cuesheet: !is_draft && !is_verification,
            require_layerbreak: !is_draft && !is_verification,
            require_full_bca_payload: false,
            single_extra_per_type: true,
        }
    }
}

fn validate_identifier_values_do_not_contain_commas(
    errors: &mut Vec<String>,
    label: &str,
    values: &[String],
) {
    if values.iter().any(|value| value.trim().contains(',')) {
        errors.push(format!(
            "{label}: commas are not allowed; enter each value separately"
        ));
    }
}

fn validate_form_with_options(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
    options: FormValidationOptions,
) -> Vec<String> {
    let mut errors = Vec::new();
    let system_code = form.system_code.trim();
    let media_code = form.media_type.trim();
    let category = form.category.trim();

    if options.require_system && system_code.is_empty() {
        errors.push("System: must be selected".into());
    }

    if system_code.is_empty() {
        if media_code.is_empty() {
            if options.require_media {
                errors.push("Media: must be selected".into());
            }
        } else {
            errors.push("Media: select a system first".into());
        }
    } else if media_code.is_empty() {
        errors.push("Media: must be selected".into());
    } else if let Some(system) = all_systems.iter().find(|s| s.code == system_code) {
        if !system.media_types.iter().any(|code| code == media_code) {
            errors.push("Media: must be valid for the selected system".into());
        }
    } else {
        errors.push("System: must be valid".into());
    }

    if options.require_category && category.is_empty() {
        errors.push("Category: must be selected".into());
    }

    if options.require_title && form.title.trim().is_empty() {
        errors.push("Title: cannot be empty".into());
    }

    // Validate length of fields with strict length limits in db
    validate_max_chars(&mut errors, "Title", Some(&form.title), 512);
    validate_max_chars(&mut errors, "Foreign Title", form.title_foreign.as_deref(), 512);
    validate_max_chars(&mut errors, "Alternative Title", form.title_alternative.as_deref(), 512);
    validate_max_chars(&mut errors, "Disc Number", form.disc_number.as_deref(), 64);
    validate_max_chars(&mut errors, "Disc Title", form.disc_title.as_deref(), 512);
    validate_max_chars(&mut errors, "Foreign Disc Title", form.disc_title_foreign.as_deref(), 512);
    validate_max_chars(&mut errors, "Filename Suffix", form.filename_suffix.as_deref(), 255);
    validate_max_chars(&mut errors, "Version", form.version.as_deref(), 64);

    if options.require_regions && form.regions.is_empty() {
        errors.push("Regions: at least one region must be selected".into());
    }

    validate_identifier_values_do_not_contain_commas(&mut errors, "Disc Serials", &form.serial);
    validate_identifier_values_do_not_contain_commas(&mut errors, "Editions", &form.edition);
    validate_identifier_values_do_not_contain_commas(&mut errors, "Barcodes", &form.barcode);

    if let Some(ref s) = form.error_count {
        let s = s.trim();
        if !s.is_empty() {
            if validation::validate_non_negative_int(s).is_err() {
                errors.push("Error Count: must be a non-negative integer".into());
            }
        }
    }

    if let Some(ref s) = form.exe_date {
        let s = s.trim();
        if !s.is_empty() {
            if let Err(e) = validation::validate_exe_date(s) {
                let label = all_systems
                    .iter()
                    .find(|sys| sys.code == system_code)
                    .map_or("Latest File Date", |sys| sys.exe_date_label());
                errors.push(format!("{}: {}", label, e));
            }
        }
    }

    for (i, lb) in form.layerbreak.iter().enumerate() {
        let s = lb.trim();
        if !s.is_empty() {
            if validation::validate_non_negative_int(s).is_err() {
                errors.push(format!(
                    "Layerbreak {}: must be a non-negative integer",
                    i + 1
                ));
            }
        }
    }

    let layerbreak_layers = all_media_types
        .iter()
        .find(|m| m.code == media_code)
        .map(|m| if m.has_dummy_layer { (m.layer_count - 1).max(1) } else { m.layer_count })
        .unwrap_or(1);
    if options.require_layerbreak && layerbreak_layers > 1 {
        let filled = form.layerbreak.iter().filter(|s| !s.trim().is_empty()).count();
        if filled < (layerbreak_layers - 1) as usize {
            errors.push("Layerbreak: required for this media type".into());
        }
    }

    if let Some(ref json_str) = form.ring_codes_json {
        let ring_errors = validation::validate_ring_code_offsets(json_str);
        errors.extend(ring_errors);
    }

    if let Some(ref text) = form.sector_ranges {
        let text = text.trim();
        if !text.is_empty() {
            if let Err(e) = validation::validate_sector_ranges(text) {
                errors.push(format!("Sector Ranges: {}", e));
            }
        }
    }

    let sbi_applies =
        sbi_available_for_selection(all_systems, all_media_types, system_code, media_code);
    if sbi_applies {
        if let Some(ref text) = form.sbi {
            let text = text.trim();
            if !text.is_empty() {
                if let Err(e) = validation::validate_sbi(text) {
                    errors.push(format!("SBI: {}", e));
                }
            }
        }
    }

    if let Some(ref text) = form.extras {
        let system = all_systems.iter().find(|system| system.code == system_code);
        let system_has_extras = system.is_some_and(|system| system.has_extras);
        let media_has_ss = media_has_ss(all_media_types, media_code);
        let media_is_cd = media_code_is_cd(all_media_types, media_code);
        let parsed_extras = if system_has_extras && media_is_cd {
            // Leadin/Leadout extras
            validation::validate_cd_extras(text, form.cue.as_deref().unwrap_or("")).map(|()| {
                disc_service::parse_cd_extras(
                    text,
                    validation::dat_rom_count(form.files_xml.as_deref().unwrap_or("")),
                )
            })
        } else if media_has_ss {
            // XGD extras
            disc_service::parse_typed_extras(text, validation::dvd_extra_file_types())
        } else if system.is_some_and(|system| system.has_dec_iso) && !media_is_cd {
            // Decrypted ISO hashes
            disc_service::parse_dec_iso_extras(text).and_then(|extras| {
                let files_xml = form.files_xml.as_deref().unwrap_or("");
                let is_iso = files_xml
                    .lines()
                    .map(str::trim)
                    .find(|line| line.starts_with("<rom "))
                    .and_then(|line| validation::dat_extract_attr(line, "name"))
                    .is_some_and(|name| name.to_ascii_lowercase().ends_with(".iso"));
                if !is_iso {
                    return Ok(extras);
                }
                let iso_size = files_xml
                    .lines()
                    .find_map(|line| validation::dat_extract_attr(line.trim(), "size"))
                    .and_then(|size| size.parse::<i64>().ok());
                match iso_size {
                    Some(size) if extras.iter().any(|extra| extra.size != size) => Err(format!(
                        "Decrypted ISO size must match the Encrypted ISO size ({size})"
                    )),
                    _ => Ok(extras),
                }
            })
        } else {
            Ok(Vec::new())
        };
        match parsed_extras {
            Err(e) => errors.push(format!("Extras: {}", e)),
            Ok(extras) if extras.is_empty() && !text.trim().is_empty() => {
                errors.push("Extras: no valid <rom ...> entries found".to_string());
            }
            Ok(extras) if options.single_extra_per_type => {
                let mut types: Vec<&str> = extras.iter().map(|e| e.file_type.as_str()).collect();
                types.sort_unstable();
                let mut repeated: Vec<&str> = types
                    .windows(2)
                    .filter(|pair| pair[0] == pair[1])
                    .map(|pair| pair[0])
                    .collect();
                repeated.dedup();
                for extension in repeated {
                    errors.push(format!("Extras: only one .{extension} file can be submitted"));
                }
            }
            Ok(_) => {}
        }
    }

    if let Some(ref text) = form.pvd {
        let text = text.trim();
        if !text.is_empty() {
            if let Err(e) = validate_pvd_input(text) {
                errors.push(format!("PVD: {}", e));
            }
        }
    }

    if let Some(ref text) = form.header {
        let text = text.trim();
        if !text.is_empty() {
            if let Err(e) = disc_service::parse_binary_hex_input(text).map(|_| ()) {
                errors.push(format!("Header: {}", e));
            }
        }
    }

    if let Some(ref text) = form.bca {
        let text = text.trim();
        if !text.is_empty() {
            match disc_service::parse_binary_hex_input(text) {
                Err(e) => {
                    errors.push(format!("BCA: {}", e));
                }
                Ok(bytes) => {
                    if validation::media_allows_bca_mastering(media_code) {
                        if bytes.len() < 16 {
                            errors.push(format!(
                                "BCA: must be at least 16 bytes, got {} bytes",
                                bytes.len()
                            ));
                        }
                        if options.require_full_bca_payload {
                            if bytes.len() != 192 {
                                errors.push(format!(
                                    "BCA: must be exactly 192 bytes, got {} bytes",
                                    bytes.len()
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    let media_code = form.media_type.trim();
    if validation::media_allows_bca_mastering(media_code) {
        for (idx, line) in form.bca_mastering.iter().enumerate() {
            let compact = validation::normalize_bca_mastering_input(line);
            if compact.is_empty() {
                continue;
            }
            if compact.len() != 32 || !compact.chars().all(|c| c.is_ascii_hexdigit()) {
                errors.push(format!(
                    "BCA Mastering: line {}: '{}' must be exactly 16 bytes (32 hex digits)",
                    idx + 1,
                    line.trim()
                ));
            }
        }
    }

    if let Some(ref text) = form.pic {
        let text = text.trim();
        if !text.is_empty() {
            if let Err(e) = disc_service::parse_binary_hex_input(text).map(|_| ()) {
                errors.push(format!("PIC: {}", e));
            }
        }
    }

    let dmi_available =
        dmi_available_for_selection(all_systems, all_media_types, system_code, media_code);
    if dmi_available {
        if let Some(text) = form.dmi.as_deref() {
            if let Err(error) = disc_service::parse_dmi_input(text, dmi_length_for_selection(all_systems, system_code, media_code)) {
                errors.push(error);
            }
        }
    }

    if let Some(ref text) = form.universal_hash {
        let text = text.trim();
        if !text.is_empty() {
            if !text.chars().all(|c| c.is_ascii_hexdigit()) {
                errors.push("Universal Hash: must contain only hexadecimal characters".into());
            } else if text.len() != 40 {
                errors.push("Universal Hash: must be 40 hexadecimal characters".into());
            }
        }
    }

    let system_has_edc = all_systems
        .iter()
        .find(|s| s.code == form.system_code)
        .map_or(false, |s| s.has_edc);
    if form.edc.iter().any(|value| !value.trim().is_empty() && !matches!(value.trim(), "true" | "false"))
        || options.require_edc && system_has_edc && form_edc_selection(form).is_none() {
        errors.push("EDC: select Yes or No".into());
    }

    let is_cd_media = all_media_types
        .iter()
        .find(|m| m.code == media_code)
        .map_or(false, |m| is_cd_rom_extension(&m.rom_extension));

    if is_cd_media {
        match form.cue.as_deref().map(|s| s.trim()) {
            None | Some("") => {
                if options.require_cuesheet {
                    errors.push("Cuesheet: required for this media type".into());
                }
            }
            Some(text) => {
                if let Err(e) = validation::validate_cuesheet(text) {
                    errors.push(format!("Cuesheet: {}", e));
                }
            }
        }
    } else if !media_code.is_empty() {
        if let Some(ref text) = form.cue {
            if !text.trim().is_empty() {
                errors.push("Cuesheet: not applicable for this media type".into());
            }
        }
    }

    if let Some(entries) = form
        .ring_codes_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        .and_then(|value| value.as_array().cloned())
    {
        for (index, entry) in entries.iter().enumerate() {
            let Some(variant) = entry
                .get("cue_variant")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|variant| !variant.is_empty())
            else {
                continue;
            };
            if !is_cd_media {
                errors.push(format!(
                    "Ring Code {} CUE variant: only applicable to CD media",
                    index + 1
                ));
                continue;
            }
            match form.cue.as_deref().filter(|cue| !cue.trim().is_empty()) {
                Some(main_cue) => {
                    if let Err(error) = validation::validate_cue_variant(main_cue, variant) {
                        errors.push(format!("Ring Code {} CUE variant: {error}", index + 1));
                    }
                }
                None => errors.push(format!(
                    "Ring Code {} CUE variant: requires a main CUE sheet",
                    index + 1
                )),
            }
        }
    }

    match form.files_xml.as_deref().map(|s| s.trim()) {
        None | Some("") => {
            errors.push("Dat: must contain at least one entry".into());
        }
        Some(text) => {
            if !text.lines().any(|l| l.trim().starts_with("<rom ")) {
                errors.push("Dat: must contain at least one entry".into());
            } else if let Err(e) = validation::validate_dat(text) {
                errors.push(format!("Dat: {}", e));
            }
        }
    }

    errors
}

pub(crate) fn validate_form(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
) -> Vec<String> {
    validate_form_with_options(
        form,
        all_media_types,
        all_systems,
        FormValidationOptions::edit_submission(),
    )
}

fn validate_add_submission_form(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
    is_verification: bool,
    is_draft: bool,
) -> Vec<String> {
    validate_form_with_options(
        form,
        all_media_types,
        all_systems,
        FormValidationOptions::add_submission(is_verification, is_draft),
    )
}

fn validate_add_submission_ring_offsets(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    matched_media_type: Option<&str>,
    can_moderate: bool,
) -> Vec<String> {
    if matched_media_type.is_some() && can_moderate {
        return Vec::new();
    }

    let media_code = matched_media_type.unwrap_or_else(|| form.media_type.trim());
    let is_cd_media = all_media_types
        .iter()
        .find(|media| media.code == media_code)
        .map_or(false, |media| is_cd_rom_extension(&media.rom_extension));
    if !is_cd_media {
        return Vec::new();
    }

    validation::validate_required_ring_code_offsets(form.ring_codes_json.as_deref().unwrap_or("[]"))
}

fn validate_add_submission_error_count(
    form: &DiscEditForm,
    all_systems: &[System],
    all_media_types: &[EditMediaTypeRow],
    matched_selection: Option<(&str, &str)>,
    can_moderate: bool,
) -> Vec<String> {
    if matched_selection.is_some() && can_moderate {
        return Vec::new();
    }

    let (system_code, media_code) =
        matched_selection.unwrap_or_else(|| (form.system_code.trim(), form.media_type.trim()));
    if !error_count_available_for_selection(all_systems, all_media_types, system_code, media_code) {
        return Vec::new();
    }

    match form.error_count.as_deref().map(str::trim) {
        None | Some("") => vec!["Error Count: cannot be empty".to_string()],
        Some(_) => Vec::new(),
    }
}

async fn render_form_with_errors(
    state: &AppState,
    id: i32,
    current_user: AuthenticatedUser,
    form: &DiscEditForm,
    errors: Vec<String>,
    linked_validation_errors: Vec<LinkedValidationError>,
    validation_result: ValidationResultMessage,
    is_add_mode: bool,
    can_edit_directly: bool,
    can_moderate: bool,
) -> AppResult<Response> {
    render_form_with_context(
        state,
        id,
        current_user,
        form,
        errors,
        linked_validation_errors,
        validation_result,
        is_add_mode,
        can_edit_directly,
        can_moderate,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn render_form_with_context(
    state: &AppState,
    id: i32,
    current_user: AuthenticatedUser,
    form: &DiscEditForm,
    errors: Vec<String>,
    linked_validation_errors: Vec<LinkedValidationError>,
    validation_result: ValidationResultMessage,
    is_add_mode: bool,
    can_edit_directly: bool,
    can_moderate: bool,
    draft_context: Option<(&DiscSubmission, &str, &str)>,
) -> AppResult<Response> {
    let pool = &state.pool;
    let ref_data = fetch_ref_data(pool).await?;
    let system = disc_service::get_system(pool, &form.system_code).await.ok();

    let (systems_media_json, systems_has_flags_json) = build_systems_json(&ref_data.all_systems);
    let media_layers_json = build_media_layers_json(&ref_data.all_media_types);
    let media_rom_extensions_json = build_media_rom_extensions_json(&ref_data.all_media_types);
    let media_is_cd_json = build_media_is_cd_json(&ref_data.all_media_types);
    let media_has_pic_json = build_media_has_pic_json(&ref_data.all_media_types);
    let media_has_dmi_json = build_media_has_dmi_json(&ref_data.all_media_types);
    let media_has_ss_json = build_media_has_ss_json(&ref_data.all_media_types);
    let media_has_dummy_layer_json = build_media_has_dummy_layer_json(&ref_data.all_media_types);
    let edition_suggestions_json = build_edition_suggestions_json(&state).await?;
    let submit_as_usernames_json = if is_add_mode && can_moderate {
        build_submit_as_usernames_json(pool).await?
    } else {
        "[]".to_string()
    };
    let max_layers = max_layers_for_media(&ref_data.all_media_types, &form.media_type);

    let has_sys = |f: fn(&System) -> bool| system.as_ref().map_or(true, f);

    let media_pic = ref_data
        .all_media_types
        .iter()
        .find(|m| m.code == form.media_type)
        .map_or(false, |m| m.pic);
    let show_error_count = error_count_available_for_selection(
        &ref_data.all_systems,
        &ref_data.all_media_types,
        &form.system_code,
        &form.media_type,
    );
    let show_sbi = sbi_available_for_selection(
        &ref_data.all_systems,
        &ref_data.all_media_types,
        &form.system_code,
        &form.media_type,
    );

    let page_title = format_display_title(
        &form.title,
        form.disc_number.as_deref(),
        form.disc_title.as_deref(),
        form.filename_suffix.as_deref(),
    );
    let (languages, language_variants) = build_language_option_groups(&ref_data.all_languages, &form.languages);

    let template = DiscEditTemplate {
        current_user: Some(current_user.clone()),
        disc_id: id,
        page_title,
        submission_token: submission_token_for_render(&form.submission_token),
        draft_submission_id: draft_context.map_or(0, |(sub, _, _)| sub.id),

        systems: if is_add_mode {
            build_add_system_options(&ref_data.all_systems, &form.system_code)
        } else {
            build_system_options(&ref_data.all_systems, &form.system_code)
        },
        media_types_all: if is_add_mode {
            build_add_media_options(
                &ref_data.all_media_types,
                &form.system_code,
                &form.media_type,
            )
        } else {
            build_media_options(&ref_data.all_media_types, &form.media_type)
        },
        categories: if is_add_mode {
            build_add_category_options(&ref_data.all_categories, &form.category)
        } else {
            build_category_options(&ref_data.all_categories, &form.category)
        },
        tags: build_tag_options(&ref_data.all_tags, &form.tags),
        regions: build_check_options(&ref_data.all_regions, &form.regions),
        languages,
        language_variants,

        system_code: form.system_code.clone(),
        media_type_code: form.media_type.clone(),
        media_has_ss: media_has_ss(&ref_data.all_media_types, form.media_type.trim()),
        max_layers,
        media_layers_json,
        systems_media_json,
        systems_has_flags_json,
        edition_suggestions_json,
        submit_as_usernames_json,
        media_rom_extensions_json,
        media_is_cd_json,

        title: form.title.clone(),
        show_title_foreign: has_sys(|s| s.has_title_foreign),
        title_foreign: form.title_foreign.clone().unwrap_or_default(),
        title_alternative: form.title_alternative.clone().unwrap_or_default(),
        show_disc_number: has_sys(|s| s.has_disc_number),
        disc_number: form.disc_number.clone().unwrap_or_default(),
        show_disc_title: has_sys(|s| s.has_disc_title),
        disc_title: form.disc_title.clone().unwrap_or_default(),
        show_disc_title_foreign: has_sys(|s| s.has_disc_title_foreign),
        disc_title_foreign: form.disc_title_foreign.clone().unwrap_or_default(),
        filename_suffix: form.filename_suffix.clone().unwrap_or_default(),
        show_filename_suffix: !is_add_mode || can_edit_directly,

        show_serial: has_sys(|s| s.has_serial),
        serials: form
            .serial
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| HighlightedValue {
                value: s,
                highlight: String::new(),
            })
            .collect(),
        show_version: has_sys(|s| s.has_version),
        version: form.version.clone().unwrap_or_default(),
        show_edition: has_sys(|s| s.has_edition),
        editions: form
            .edition
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| HighlightedValue {
                value: s,
                highlight: String::new(),
            })
            .collect(),
        editions_foreign: form
            .edition
            .iter()
            .enumerate()
            .filter(|(_, edition)| !edition.trim().is_empty())
            .map(|(index, _)| HighlightedValue {
                value: form
                    .edition_foreign
                    .get(index)
                    .map(|value| value.trim().to_string())
                    .unwrap_or_default(),
                highlight: String::new(),
            })
            .collect(),
        show_barcode: has_sys(|s| s.has_barcode),
        barcodes: form
            .barcode
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| HighlightedValue {
                value: s,
                highlight: String::new(),
            })
            .collect(),
        ring_codes_json: form.ring_codes_json.clone().unwrap_or_else(|| "[]".into()),
        ring_highlights_json: "[]".to_string(),
        can_add_ringcode_entries: is_add_mode || can_edit_directly,

        comments: form.comments.clone().unwrap_or_default(),
        contents: form.contents.clone().unwrap_or_default(),

        show_error_count,
        error_count: form.error_count.clone().unwrap_or_default(),
        show_exe_date: has_sys(|s| s.has_exe_date),
        exe_date_label: system.as_ref().map_or("Latest File Date", |s| s.exe_date_label()),
        exe_date: form.exe_date.clone().unwrap_or_default(),
        internal_serial: form.internal_serial.clone().unwrap_or_default(),
        volume_label: form.volume_label.clone().unwrap_or_default(),
        show_edc: has_sys(|s| s.has_edc),
        edc_value: form_edc_value(form),

        layerbreaks: form.layerbreak.clone(),
        show_pvd: has_sys(|s| s.has_pvd),
        pvd_hex: normalize_hex_dump_for_render(form.pvd.as_deref(), HexStyle::Pvd),
        show_pic: media_pic,
        media_has_pic_json,
        media_has_dummy_layer_json,
        pic_hex: normalize_hex_dump_for_render(form.pic.as_deref(), HexStyle::Compact),
        show_bca: has_sys(|s| s.has_bca),
        bca_hex: normalize_hex_dump_for_render(form.bca.as_deref(), HexStyle::Compact),
        show_bca_mastering: validation::media_allows_bca_mastering(form.media_type.trim()),
        bca_masterings: form
            .bca_mastering
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(|s| HighlightedValue {
                value: s,
                highlight: String::new(),
            })
            .collect(),
        show_header: has_sys(|s| s.has_header),
        header_hex: normalize_hex_dump_for_render(form.header.as_deref(), HexStyle::Header),
        show_dmi: dmi_available_for_selection(
            &ref_data.all_systems,
            &ref_data.all_media_types,
            &form.system_code,
            &form.media_type,
        ),
        media_has_dmi_json,
        dmi_hex: normalize_hex_dump_for_render(form.dmi.as_deref(), HexStyle::Compact),

        show_universal_hash: has_sys(|s| s.has_universal_hash),
        show_protection: has_sys(|s| s.has_protection),
        protection: form.protection.clone().unwrap_or_default(),
        show_sector_ranges: has_sys(|s| s.has_sector_ranges),
        sector_ranges_text: form.sector_ranges.clone().unwrap_or_default(),
        show_sbi,
        sbi: form
            .sbi
            .as_deref()
            .map(normalize_sbi_hex_case)
            .unwrap_or_default(),
        has_sample_start: has_sys(|s| s.has_sample_start),
        universal_hash: form
            .universal_hash
            .as_deref()
            .map(|hash| hash.trim().to_ascii_lowercase())
            .unwrap_or_default(),

        cue: form.cue.clone().unwrap_or_default(),
        files_xml: form
            .files_xml
            .as_deref()
            .map(normalize_dat_hash_case)
            .unwrap_or_default(),
        show_extras: system_media_has_extras_for_selection(
            &ref_data.all_systems,
            &ref_data.all_media_types,
            form.system_code.trim(),
            form.media_type.trim(),
        ),
        media_has_ss_json,
        extras: form.extras.clone().unwrap_or_default(),

        status: normalized_disc_status(&form.status),

        is_add_mode,
        add_requires_system_media: add_requires_system_media(
            is_add_mode,
            &form.system_code,
            &form.media_type,
        ),
        dump_log: form.dump_log.clone().unwrap_or_default(),
        dump_log_required: is_add_mode && !can_moderate,
        extra_upload_url: form.extra_upload_url.clone().unwrap_or_default(),
        show_submit_as: is_add_mode && can_moderate && draft_context.is_none(),
        submit_as_username: submit_as_username_for_form(&current_user.username, form, can_moderate),
        show_save_as_draft: is_add_mode && !can_edit_directly,
        show_submit_to_queue: is_add_mode && can_edit_directly && draft_context.is_none(),

        submit_button_text: if is_add_mode {
            "Submit".into()
        } else if can_edit_directly {
            "Save".into()
        } else {
            "Submit".into()
        },
        validation_errors: errors,
        linked_validation_errors,
        validation_result: validation_result.text,
        validation_result_disc_id: validation_result.disc_id,
        validation_result_disc_title: validation_result.disc_title,
        validation_result_suffix: validation_result.suffix,

        is_review_mode: false,
        can_retarget_submission: false,
        retarget_disc_id_input: String::new(),
        review_base_hash: String::new(),
        changed_fields: vec![],
        review_annotations: vec![],
        review_old_multiline: vec![],
        submission_id: draft_context.map_or(0, |(sub, _, _)| sub.id),
        submission_revision: draft_context.map_or(0, |(sub, _, _)| {
            form.submission_revision
                .as_deref()
                .and_then(|value| value.trim().parse::<i64>().ok())
                .unwrap_or(sub.submission_revision)
        }),
        submission_type_display: draft_context
            .map(|(sub, _, _)| sub.display_kind().to_string())
            .unwrap_or_default(),
        submitter_id: draft_context.map_or(0, |(sub, _, _)| sub.submitter_id),
        submitter_name: draft_context
            .map(|(_, submitter_name, _)| submitter_name.to_string())
            .unwrap_or_default(),
        submission_comment: draft_context
            .and_then(|(sub, _, _)| sub.submission_comment.clone())
            .unwrap_or_default(),
        submission_comment_input: form.submission_comment.clone().unwrap_or_default(),
        dump_log_display: String::new(),
        extra_upload_url_display: String::new(),
        submission_status: draft_context
            .map(|(sub, _, _)| sub.status.to_string())
            .unwrap_or_default(),
        reviewer_id: draft_context.map_or(0, |(sub, _, _)| sub.reviewer_id.unwrap_or(0)),
        reviewer_name: draft_context
            .map(|(_, _, reviewer_name)| reviewer_name.to_string())
            .unwrap_or_default(),
        review_comment_display: draft_context
            .and_then(|(sub, _, _)| sub.review_comment.clone())
            .unwrap_or_default(),
        review_comment_input: String::new(),
        created_at_display: draft_context
            .map(|(sub, _, _)| sub.created_at.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default(),
        reviewed_at_display: draft_context
            .and_then(|(sub, _, _)| sub.reviewed_at)
            .map(|value| value.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default(),
        changes_original_json: String::new(),
        changes_json: String::new(),
    };

    let status =
        if template.validation_errors.is_empty() && template.linked_validation_errors.is_empty() {
            StatusCode::OK
        } else {
            StatusCode::BAD_REQUEST
        };
    let html = template.render().unwrap();
    Ok((status, Html(html)).into_response())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn render_draft_submission_form(
    state: &AppState,
    current_user: AuthenticatedUser,
    form: &DiscEditForm,
    submission: &DiscSubmission,
    submitter_name: &str,
    reviewer_name: &str,
    errors: Vec<String>,
    validation_result: ValidationResultMessage,
) -> AppResult<Response> {
    render_form_with_context(
        state,
        0,
        current_user.clone(),
        form,
        errors,
        vec![],
        validation_result,
        true,
        current_user.role.can_edit_directly(),
        current_user.role.can_moderate(),
        Some((submission, submitter_name, reviewer_name)),
    )
    .await
}

fn valid_dat_for_matching(form: &DiscEditForm) -> Option<&str> {
    let text = form.files_xml.as_deref()?.trim();
    if text.is_empty() || !text.lines().any(|l| l.trim().starts_with("<rom ")) {
        return None;
    }
    validation::validate_dat(text).ok()?;
    Some(text)
}

fn valid_universal_hash_for_matching(form: &DiscEditForm) -> Option<&str> {
    let text = form.universal_hash.as_deref()?.trim();
    if text.len() != 40 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(text)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AddDiscMatchSource {
    UniversalHash,
    Dat,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AddDiscMatchTarget {
    disc_id: i32,
    system_code: String,
    media_type: String,
    cue: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AddDiscMatch {
    disc_id: i32,
    source: AddDiscMatchSource,
    system_code: String,
    media_type: String,
    cue: Option<String>,
}

impl AddDiscMatch {
    fn target_disc_id(&self) -> i32 {
        self.disc_id
    }
}

fn resolve_add_disc_match(
    universal_hash_match: Option<AddDiscMatchTarget>,
    dat_match: Option<AddDiscMatchTarget>,
) -> Option<AddDiscMatch> {
    if let Some(target) = universal_hash_match {
        return Some(AddDiscMatch {
            disc_id: target.disc_id,
            source: AddDiscMatchSource::UniversalHash,
            system_code: target.system_code,
            media_type: target.media_type,
            cue: target.cue,
        });
    }
    dat_match.map(|target| AddDiscMatch {
        disc_id: target.disc_id,
        source: AddDiscMatchSource::Dat,
        system_code: target.system_code,
        media_type: target.media_type,
        cue: target.cue,
    })
}

async fn fetch_add_disc_match_target(
    pool: &sqlx::PgPool,
    disc_id: i32,
) -> AppResult<AddDiscMatchTarget> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i32,
        system_code: String,
        media_type_code: String,
        cue: Option<String>,
    }

    let row = sqlx::query_as::<_, Row>(
        "SELECT id, system_code, media_type_code, cue FROM discs WHERE id = $1",
    )
    .bind(disc_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Internal(format!("matched disc #{disc_id} was not found")))?;

    Ok(AddDiscMatchTarget {
        disc_id: row.id,
        system_code: row.system_code,
        media_type: row.media_type_code,
        cue: row.cue,
    })
}

async fn find_add_disc_match(
    pool: &sqlx::PgPool,
    form: &DiscEditForm,
) -> AppResult<Option<AddDiscMatch>> {
    let universal_hash_match = match valid_universal_hash_for_matching(form) {
        Some(universal_hash) => {
            queue_service::find_closest_disc_by_universal_hash(
                pool,
                universal_hash,
                valid_dat_for_matching(form),
            )
            .await?
        }
        None => None,
    };
    if let Some(disc_id) = universal_hash_match {
        let target = fetch_add_disc_match_target(pool, disc_id).await?;
        return Ok(resolve_add_disc_match(Some(target), None));
    }

    let dat_match = match valid_dat_for_matching(form) {
        Some(files_xml) => queue_service::find_matching_disc(pool, files_xml).await?,
        None => None,
    };
    let dat_target = match dat_match {
        Some(disc_id) => Some(fetch_add_disc_match_target(pool, disc_id).await?),
        None => None,
    };
    Ok(resolve_add_disc_match(None, dat_target))
}

fn add_form_for_render(form: &DiscEditForm, add_match: Option<&AddDiscMatch>) -> DiscEditForm {
    let mut render_form = form.clone();
    if let Some(add_match) = add_match {
        render_form.system_code = add_match.system_code.clone();
        render_form.media_type = add_match.media_type.clone();
    }
    render_form
}

async fn build_add_validation_result_for_target(
    pool: &sqlx::PgPool,
    add_match: Option<&AddDiscMatch>,
    has_match_input: bool,
) -> AppResult<ValidationResultMessage> {
    if !has_match_input {
        return Ok(ValidationResultMessage::default());
    }
    let Some(add_match) = add_match else {
        return Ok(add_validation_result_for_match(None));
    };

    let disc_title = fetch_validation_result_disc_title(pool, add_match.disc_id)
        .await?
        .unwrap_or_else(|| format!("disc #{}", add_match.disc_id));
    Ok(add_validation_result_for_match(Some((
        add_match.disc_id,
        disc_title,
        add_match.source,
    ))))
}

async fn fetch_validation_result_disc_title(
    pool: &sqlx::PgPool,
    disc_id: i32,
) -> AppResult<Option<String>> {
    let Some(row) = sqlx::query_as::<_, ValidationResultDiscTitleRow>(
        "SELECT d.title, d.disc_number, d.disc_title, d.filename_suffix,
                s.has_disc_number, s.has_disc_title
         FROM discs d
         JOIN systems s ON s.code = d.system_code
         WHERE d.id = $1",
    )
    .bind(disc_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };

    Ok(Some(format_display_title(
        &row.title,
        if row.has_disc_number {
            row.disc_number.as_deref()
        } else {
            None
        },
        if row.has_disc_title {
            row.disc_title.as_deref()
        } else {
            None
        },
        row.filename_suffix.as_deref(),
    )))
}

fn add_validation_result_for_match(
    target_disc: Option<(i32, String, AddDiscMatchSource)>,
) -> ValidationResultMessage {
    match target_disc {
        Some((disc_id, disc_title, source)) => ValidationResultMessage {
            text: "This is a verification submission for".to_string(),
            disc_id,
            disc_title,
            suffix: match source {
                AddDiscMatchSource::UniversalHash => " (Universal Hash)".to_string(),
                AddDiscMatchSource::Dat => String::new(),
            },
        },
        None => ValidationResultMessage {
            text: "This is a new disc submission.".to_string(),
            disc_id: 0,
            disc_title: String::new(),
            suffix: String::new(),
        },
    }
}

pub(crate) fn norm_opt_str(s: Option<&str>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn norm_opt_multiline_str(s: Option<&str>) -> Option<String> {
    s.map(normalize_newlines)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[derive(Clone, Copy)]
enum HexStyle {
    Pvd,
    Header,
    Compact,
}

fn normalize_hex_dump_for_render(text: Option<&str>, style: HexStyle) -> String {
    let Some(text) = text else {
        return String::new();
    };
    if text.trim().is_empty() {
        return String::new();
    }
    let formatted = match style {
        HexStyle::Pvd => validate_pvd_input(text).map(|()| normalize_pvd_hex_dump(text)),
        HexStyle::Header => {
            disc_service::parse_binary_hex_input(text).map(|bytes| format_header_hex_dump(&bytes))
        }
        HexStyle::Compact => {
            disc_service::parse_binary_hex_input(text).map(|bytes| format_compact_hex(&bytes))
        }
    };
    formatted.unwrap_or_else(|_| text.to_string())
}

pub(crate) fn norm_str_vec(v: Vec<String>) -> Vec<String> {
    v.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn norm_str_vec_keep_order(v: Vec<String>) -> Vec<String> {
    v.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn norm_str_vec_keep_order_with_internal_blanks(v: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = v.into_iter().map(|s| s.trim().to_string()).collect();
    while out.last().map(|s| s.is_empty()).unwrap_or(false) {
        out.pop();
    }
    out
}

fn form_edc_selection(form: &DiscEditForm) -> Option<bool> {
    form.edc.iter().find_map(|v| match v.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

fn form_edc_value(form: &DiscEditForm) -> String {
    match form_edc_selection(form) {
        Some(true) => "true".to_string(),
        Some(false) => "false".to_string(),
        None => String::new(),
    }
}

fn bool_edc_value(value: bool) -> String {
    if value {
        "true".to_string()
    } else {
        "false".to_string()
    }
}

fn form_edc_bool(form: &DiscEditForm) -> bool {
    form_edc_selection(form).unwrap_or(false)
}

fn normalized_disc_status(raw: &str) -> String {
    match raw {
        "Disabled" => "Disabled".to_string(),
        "Questionable" => "Questionable".to_string(),
        "Verified" => "Verified".to_string(),
        _ => "Unverified".to_string(),
    }
}

fn normalize_ring_layer_whitespace(layer: &mut serde_json::Value) {
    const RING_LAYER_TEXT_FIELDS: &[&str] = &[
        "mastering_code",
        "mastering_sid",
        "toolstamps",
        "mould_sids",
        "additional_moulds",
    ];

    let Some(obj) = layer.as_object_mut() else {
        return;
    };

    for field in RING_LAYER_TEXT_FIELDS {
        let Some(value) = obj.get_mut(*field) else {
            continue;
        };
        let Some(text) = value.as_str() else {
            continue;
        };
        *value = serde_json::json!(disc_service::normalize_ringcode_whitespace(text));
    }
}

fn normalize_ring_integer_string(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .parse::<i32>()
        .map(|v| v.to_string())
        .unwrap_or_else(|_| value.to_string())
}

fn normalize_ring_entry_integer_fields(entry: &mut serde_json::Value) {
    const RING_ENTRY_INTEGER_FIELDS: &[&str] =
        &["offset_value", "offset_extra_value", "sample_start"];

    let Some(obj) = entry.as_object_mut() else {
        return;
    };

    for field in RING_ENTRY_INTEGER_FIELDS {
        let Some(value) = obj.get_mut(*field) else {
            continue;
        };
        let Some(text) = value.as_str() else {
            continue;
        };
        *value = serde_json::json!(normalize_ring_integer_string(text));
    }
}

fn normalize_ring_codes_for_changes(mut ring_codes: serde_json::Value) -> serde_json::Value {
    let Some(entries) = ring_codes.as_array_mut() else {
        return ring_codes;
    };

    for entry in entries {
        normalize_ring_entry_integer_fields(entry);
        let Some(layers) = entry.get_mut("layers").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for layer in layers {
            normalize_ring_layer_whitespace(layer);
        }
    }

    ring_codes
}

fn normalize_ring_code_cues_for_changes(ring_codes: &mut serde_json::Value, extension: &str) {
    if let Some(entries) = ring_codes.as_array_mut() {
        for entry in entries {
            if let Some(cue) = entry
                .get("cue_variant")
                .and_then(serde_json::Value::as_str)
                .filter(|cue| !cue.trim().is_empty())
            {
                entry["cue_variant"] = serde_json::json!(simplify_cue(cue, extension));
            }
        }
    }
}

/// Normalize multiline text for comparison: strip \r, trim each line's trailing whitespace,
/// trim leading/trailing blank lines.
fn normalize_multiline(s: Option<&str>) -> Option<String> {
    s.map(normalize_newlines)
        .map(|text| {
            text.lines()
                .map(|line| line.trim_end())
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        })
        .filter(|v| !v.is_empty())
}

fn build_ring_codes_json_from_detail(detail: &DiscDetail) -> serde_json::Value {
    let ring_layer_count = ring_layers(detail.disc.media_type.max_layers());
    let rom_extension = detail.disc.media_type.rom_extension();
    let mut sorted_ring_entries = detail.ring_entries.clone();
    disc_service::sort_ring_entry_views(&mut sorted_ring_entries, ring_layer_count as usize);
    let entries: Vec<serde_json::Value> = sorted_ring_entries
        .iter()
        .map(|e| {
            let layers: Vec<serde_json::Value> = (0..ring_layer_count)
                .map(|li| {
                    let layer = e.layers.iter().find(|l| l.layer == li as i32);
                    serde_json::json!({
                        "mastering_code": layer.and_then(|l| l.mastering_code.as_deref()).unwrap_or(""),
                        "mastering_sid": layer.and_then(|l| l.mastering_sid.as_deref()).unwrap_or(""),
                        "mould_sids": layer.map(|l| normalize_csv_field(&l.mould_sids)).unwrap_or_default(),
                        "toolstamps": layer.map(|l| normalize_csv_field(&l.toolstamps)).unwrap_or_default(),
                        "additional_moulds": layer.map(|l| normalize_csv_field(&l.additional_moulds)).unwrap_or_default(),
                    })
                })
                .collect();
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
        })
        .collect();
    serde_json::json!(entries)
}

fn validate_edit_ringcode_additions(
    changes: &serde_json::Value,
    can_add_ringcode_entries: bool,
) -> Vec<String> {
    if can_add_ringcode_entries {
        return Vec::new();
    }

    let adds_entry = changes
        .get("ring_codes")
        .and_then(serde_json::Value::as_array)
        .map(|entries| {
            entries.iter().any(|entry| {
                entry
                    .get("id")
                    .and_then(serde_json::Value::as_i64)
                    .is_none()
            })
        })
        .unwrap_or(false);

    if adds_entry {
        vec![NEW_RINGCODE_EDIT_ERROR.to_string()]
    } else {
        Vec::new()
    }
}

fn validate_edit_ringcode_cue_variants(
    changes: &serde_json::Value,
    can_edit_directly: bool,
) -> Vec<String> {
    if can_edit_directly {
        return Vec::new();
    }
    let changed = changes
        .get("ring_codes")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.get("cue_variant").is_some()
            })
        });
    if changed {
        vec!["CUE variants can only be changed by users with direct edit access".to_string()]
    } else {
        Vec::new()
    }
}

async fn edit_submit(
    State(state): State<AppState>,
    RequireAuth(user): RequireAuth,
    id: Result<Path<i32>, PathRejection>,
    Form(post): Form<DiscEditPostForm>,
) -> AppResult<Response> {
    csrf::verify_token(&user, &post.csrf_token)?;

    let id = crate::routes::path_i32(id)?;
    let mut form = post.disc;
    let detail = disc_service::get_disc_detail(&state.pool, id).await?;
    disc_service::ensure_disc_status_visible(
        detail.disc.status,
        user.role.can_view_disabled_discs(),
    )?;
    let can_edit_directly = user.role.can_edit_directly();
    preserve_existing_status_for_submission(&mut form, &detail, can_edit_directly);
    let ref_data = fetch_ref_data(&state.pool).await?;
    if media_has_ss(&ref_data.all_media_types, form.media_type.trim()) {
        populate_xbox_internal_serial(&mut form);
    }
    let mut errors = validate_form(&form, &ref_data.all_media_types, &ref_data.all_systems);
    errors.extend(validate_tag_selection(&form.tags, &ref_data.all_tags));
    errors.extend(validate_edit_submission_comment(&form, can_edit_directly));
    if !errors.is_empty() {
        return render_form_with_errors(
            &state,
            id,
            user.clone(),
            &form,
            errors,
            vec![],
            ValidationResultMessage::default(),
            false,
            can_edit_directly,
            user.role.can_moderate(),
        )
        .await;
    }

    let changes = build_sparse_edit_changes(
        &form,
        &detail,
        &ref_data.all_media_types,
        &ref_data.all_systems,
    );

    let ringcode_errors = validate_edit_ringcode_additions(&changes, can_edit_directly);
    let mut ringcode_errors = ringcode_errors;
    ringcode_errors.extend(validate_edit_ringcode_cue_variants(
        &changes,
        can_edit_directly,
    ));
    if !ringcode_errors.is_empty() {
        return render_form_with_errors(
            &state,
            id,
            user.clone(),
            &form,
            ringcode_errors,
            vec![],
            ValidationResultMessage::default(),
            false,
            can_edit_directly,
            user.role.can_moderate(),
        )
        .await;
    }

    if can_edit_directly {
        let linked_validation_errors = approval_conflicts_to_linked_validation_errors(
            queue_service::find_approval_conflicts(
                &state.pool,
                SubmissionType::Edit,
                Some(id),
                &changes,
            )
            .await?,
        );
        if !linked_validation_errors.is_empty() {
            return render_form_with_errors(
                &state,
                id,
                user.clone(),
                &form,
                vec![],
                linked_validation_errors,
                ValidationResultMessage::default(),
                false,
                can_edit_directly,
                user.role.can_moderate(),
            )
            .await;
        }
    }

    let submission_comment = form
        .submission_comment
        .as_deref()
        .map(normalize_newlines)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let request_fingerprint = submission_fingerprint(&form);

    if can_edit_directly {
        match queue_service::create_and_approve_submission(
            &state.pool,
            SubmissionType::Edit,
            user.id,
            Some(id),
            changes,
            submission_comment.as_deref(),
            None,
            None,
            Some(&form.submission_token),
            Some(&request_fingerprint),
            user.id,
        )
        .await?
        {
            queue_service::DirectSubmissionOutcome::Approved(disc_id) => {
                Ok(Redirect::to(&format!("/disc/{disc_id}")).into_response())
            }
            queue_service::DirectSubmissionOutcome::Existing(submission) => {
                Ok(processed_submission_redirect(&submission))
            }
            queue_service::DirectSubmissionOutcome::Conflicts(conflicts) => {
                form.submission_token = generate_submission_token();
                render_form_with_errors(
                    &state,
                    id,
                    user.clone(),
                    &form,
                    vec![],
                    approval_conflicts_to_linked_validation_errors(conflicts),
                    ValidationResultMessage::default(),
                    false,
                    can_edit_directly,
                    user.role.can_moderate(),
                )
                .await
            }
        }
    } else {
        queue_service::create_submission(
            &state.pool,
            SubmissionType::Edit,
            user.id,
            Some(id),
            changes,
            submission_comment.as_deref(),
            None,
            None,
            Some(&form.submission_token),
            Some(&request_fingerprint),
        )
        .await?;
        Ok(Redirect::to(&user_queue_url(&user.username)).into_response())
    }
}

async fn add_page(
    State(state): State<AppState>,
    RequireAuth(user): RequireAuth,
) -> AppResult<Html<String>> {
    let ref_data = fetch_ref_data(&state.pool).await?;

    let (systems_media_json, systems_has_flags_json) = build_systems_json(&ref_data.all_systems);
    let media_layers_json = build_media_layers_json(&ref_data.all_media_types);
    let media_rom_extensions_json = build_media_rom_extensions_json(&ref_data.all_media_types);
    let media_is_cd_json = build_media_is_cd_json(&ref_data.all_media_types);
    let media_has_pic_json = build_media_has_pic_json(&ref_data.all_media_types);
    let media_has_dmi_json = build_media_has_dmi_json(&ref_data.all_media_types);
    let media_has_ss_json = build_media_has_ss_json(&ref_data.all_media_types);
    let media_has_dummy_layer_json = build_media_has_dummy_layer_json(&ref_data.all_media_types);
    let edition_suggestions_json = build_edition_suggestions_json(&state).await?;
    let can_submit_as = user.role.can_moderate();
    let submit_as_usernames_json = if can_submit_as {
        build_submit_as_usernames_json(&state.pool).await?
    } else {
        "[]".to_string()
    };
    let system_code = String::new();
    let media_type_code = String::new();
    let add_requires_system_media = add_requires_system_media(true, &system_code, &media_type_code);
    let has_sys = |_f: fn(&System) -> bool| true;
    let max_layers = max_layers_for_media(&ref_data.all_media_types, &media_type_code);
    let show_error_count = false;
    let show_pic = false;
    let (languages, language_variants) = build_language_option_groups(&ref_data.all_languages, &[]);

    Ok(Html(
        DiscEditTemplate {
            current_user: Some(user.clone()),
            disc_id: 0,
            page_title: String::new(),
            submission_token: generate_submission_token(),
            draft_submission_id: 0,

            systems: build_add_system_options(&ref_data.all_systems, &system_code),
            media_types_all: build_add_media_options(
                &ref_data.all_media_types,
                &system_code,
                &media_type_code,
            ),
            categories: build_add_category_options(&ref_data.all_categories, ""),
            tags: build_tag_options(&ref_data.all_tags, &[]),
            regions: build_check_options(&ref_data.all_regions, &[]),
            languages,
            language_variants,

            system_code,
            media_type_code,
            media_has_ss: false,
            max_layers,
            media_layers_json,
            systems_media_json,
            systems_has_flags_json,
            edition_suggestions_json,
            submit_as_usernames_json,
            media_rom_extensions_json,
            media_is_cd_json,

            title: String::new(),
            show_title_foreign: has_sys(|s| s.has_title_foreign),
            title_foreign: String::new(),
            title_alternative: String::new(),
            show_disc_number: has_sys(|s| s.has_disc_number),
            disc_number: String::new(),
            show_disc_title: has_sys(|s| s.has_disc_title),
            disc_title: String::new(),
            show_disc_title_foreign: has_sys(|s| s.has_disc_title_foreign),
            disc_title_foreign: String::new(),
            filename_suffix: String::new(),
            show_filename_suffix: user.role.can_edit_directly(),

            show_serial: has_sys(|s| s.has_serial),
            serials: vec![],
            show_version: has_sys(|s| s.has_version),
            version: String::new(),
            show_edition: has_sys(|s| s.has_edition),
            editions: vec![],
            editions_foreign: vec![],
            show_barcode: has_sys(|s| s.has_barcode),
            barcodes: vec![],
            ring_codes_json: "[]".to_string(),
            ring_highlights_json: "[]".to_string(),
            can_add_ringcode_entries: true,

            comments: String::new(),
            contents: String::new(),

            show_error_count,
            error_count: String::new(),
            show_exe_date: has_sys(|s| s.has_exe_date),
            exe_date_label: "Latest File Date",
            exe_date: String::new(),
            internal_serial: String::new(),
            volume_label: String::new(),
            show_edc: has_sys(|s| s.has_edc),
            edc_value: String::new(),

            layerbreaks: vec![],
            show_pvd: has_sys(|s| s.has_pvd),
            pvd_hex: String::new(),
            show_pic,
            media_has_pic_json,
            media_has_dummy_layer_json,
            pic_hex: String::new(),
            show_bca: has_sys(|s| s.has_bca),
            bca_hex: String::new(),
            show_bca_mastering: false,
            bca_masterings: vec![],
            show_header: has_sys(|s| s.has_header),
            header_hex: String::new(),
            show_dmi: false,
            media_has_dmi_json,
            dmi_hex: String::new(),

            show_universal_hash: has_sys(|s| s.has_universal_hash),
            show_protection: has_sys(|s| s.has_protection),
            protection: String::new(),
            show_sector_ranges: has_sys(|s| s.has_sector_ranges),
            sector_ranges_text: String::new(),
            show_sbi: false,
            sbi: String::new(),
            universal_hash: String::new(),
            has_sample_start: has_sys(|s| s.has_sample_start),

            cue: String::new(),
            files_xml: String::new(),
            show_extras: false,
            media_has_ss_json,
            extras: String::new(),

            status: "Unverified".to_string(),

            is_add_mode: true,
            add_requires_system_media,
            dump_log: String::new(),
            dump_log_required: !user.role.can_moderate(),
            extra_upload_url: String::new(),
            show_submit_as: can_submit_as,
            submit_as_username: if can_submit_as {
                user.username.clone()
            } else {
                String::new()
            },
            show_save_as_draft: !user.role.can_edit_directly(),
            show_submit_to_queue: user.role.can_edit_directly(),

            submit_button_text: "Submit".into(),
            validation_errors: vec![],
            linked_validation_errors: vec![],
            validation_result: String::new(),
            validation_result_disc_id: 0,
            validation_result_disc_title: String::new(),
            validation_result_suffix: String::new(),

            is_review_mode: false,
            can_retarget_submission: false,
            retarget_disc_id_input: String::new(),
            review_base_hash: String::new(),
            changed_fields: vec![],
            review_annotations: vec![],
            review_old_multiline: vec![],
            submission_id: 0,
            submission_revision: 0,
            submission_type_display: String::new(),
            submitter_id: 0,
            submitter_name: String::new(),
            submission_comment: String::new(),
            submission_comment_input: String::new(),
            dump_log_display: String::new(),
            extra_upload_url_display: String::new(),
            submission_status: String::new(),
            reviewer_id: 0,
            reviewer_name: String::new(),
            review_comment_display: String::new(),
            review_comment_input: String::new(),
            created_at_display: String::new(),
            reviewed_at_display: String::new(),
            changes_original_json: String::new(),
            changes_json: String::new(),
        }
        .render()
        .unwrap(),
    ))
}

async fn render_add_submission_errors(
    state: &AppState,
    user: &AuthenticatedUser,
    form: &DiscEditForm,
    errors: Vec<String>,
    validation_result: ValidationResultMessage,
    draft_submission: Option<&DiscSubmission>,
) -> AppResult<Response> {
    if let Some(submission) = draft_submission {
        let reviewer_name = if let Some(reviewer_id) = submission.reviewer_id {
            sqlx::query_scalar("SELECT username FROM users WHERE id = $1")
                .bind(reviewer_id)
                .fetch_optional(&state.pool)
                .await?
                .unwrap_or_default()
        } else {
            String::new()
        };
        return render_draft_submission_form(
            state,
            user.clone(),
            form,
            submission,
            &user.username,
            &reviewer_name,
            errors,
            validation_result,
        )
        .await;
    }

    render_form_with_errors(
        state,
        0,
        user.clone(),
        form,
        errors,
        vec![],
        validation_result,
        true,
        user.role.can_edit_directly(),
        user.role.can_moderate(),
    )
    .await
}

async fn add_submit(
    State(state): State<AppState>,
    RequireAuth(user): RequireAuth,
    Form(post): Form<DiscEditPostForm>,
) -> AppResult<Response> {
    csrf::verify_token(&user, &post.csrf_token)?;

    let save_as_draft = post.action == "draft";
    if save_as_draft && user.role.can_edit_directly() {
        return Err(AppError::Forbidden);
    }
    let submit_to_queue = post.action == "queue";
    if submit_to_queue && !user.role.can_edit_directly() {
        return Err(AppError::Forbidden);
    }

    let mut form = post.disc;
    let draft_submission_id = form
        .draft_submission_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(|value| {
            value
                .trim()
                .parse::<i32>()
                .map_err(|_| AppError::BadRequest("invalid Draft submission ID".into()))
        })
        .transpose()?;
    let draft_submission = if let Some(submission_id) = draft_submission_id {
        let submission = queue_service::get_submission(&state.pool, submission_id).await?;
        if submission.submitter_id != user.id || submission.submission_type != SubmissionType::Disc
        {
            return Err(AppError::NotFound);
        }
        if submission.status != SubmissionStatus::Draft {
            return Ok(processed_submission_redirect(&submission));
        }
        Some(submission)
    } else {
        None
    };
    enforce_add_filename_suffix_access(
        &mut form,
        draft_submission.as_ref(),
        user.role.can_edit_directly(),
    )?;
    let ref_data = fetch_ref_data(&state.pool).await?;
    let add_match = match find_add_disc_match(&state.pool, &form).await {
        Ok(add_match) => add_match,
        Err(err) => {
            tracing::error!("add-disc match lookup failed: {err}");
            return render_add_submission_errors(
                &state,
                &user,
                &form,
                add_disc_match_lookup_errors(),
                ValidationResultMessage::default(),
                draft_submission.as_ref(),
            )
            .await;
        }
    };
    let target_disc_id = add_match.as_ref().map(AddDiscMatch::target_disc_id);
    let is_verification = target_disc_id.is_some();
    let matched_selection = add_match.as_ref().map(|matched| {
        (
            matched.system_code.as_str(),
            matched.media_type.as_str(),
        )
    });
    let matched_media_code = matched_selection
        .map(|(_, media_type)| media_type)
        .map(str::to_owned)
        .unwrap_or_else(|| form.media_type.trim().to_owned());
    if media_has_ss(&ref_data.all_media_types, &matched_media_code) {
        populate_xbox_internal_serial(&mut form);
    }
    let mut validation_form = form.clone();
    if !save_as_draft {
        if let Some(matched) = &add_match {
            validation_form.system_code = matched.system_code.clone();
            validation_form.media_type = matched.media_type.clone();
        }
    }
    let extras_need_existing_cue = validation_form
        .extras
        .as_deref()
        .is_some_and(|extras| !extras.trim().is_empty())
        && validation_form
            .cue
            .as_deref()
            .map_or(true, |cue| cue.trim().is_empty());
    if extras_need_existing_cue {
        validation_form.cue = add_match.as_ref().and_then(|matched| matched.cue.clone());
    }
    let mut errors = validate_add_submission_form(
        &validation_form,
        &ref_data.all_media_types,
        &ref_data.all_systems,
        is_verification,
        save_as_draft,
    );
    errors.extend(validate_tag_selection(&form.tags, &ref_data.all_tags));
    if !save_as_draft {
        errors.extend(validate_add_submission_ring_offsets(
            &form,
            &ref_data.all_media_types,
            matched_selection.map(|(_, media_type)| media_type),
            user.role.can_moderate(),
        ));
        errors.extend(validate_add_submission_error_count(
            &form,
            &ref_data.all_systems,
            &ref_data.all_media_types,
            matched_selection,
            user.role.can_moderate(),
        ));
    }
    let can_submit_as = user.role.can_moderate() && draft_submission.is_none();
    let dump_log_text = trimmed_nonempty(form.dump_log.as_deref());
    errors.extend(validate_submit_as_for_add(&form, can_submit_as));
    errors.extend(validate_add_submission_logs(
        &form,
        user.role.can_moderate() || save_as_draft,
    ));
    if user.role.can_moderate()
        && !save_as_draft
        && dump_log_text.is_none()
    {
        errors.push("Dump Log: cannot be empty".to_string());
    }
    if !save_as_draft {
        errors.extend(validate_draft_resubmission_comment(
            &form,
            draft_submission.as_ref(),
        ));
    }

    let extra_upload_url_text = trimmed_nonempty(form.extra_upload_url.as_deref());

    let validation_result = if post.action == "validate" || !errors.is_empty() {
        build_add_validation_result_for_target(
            &state.pool,
            add_match.as_ref(),
            valid_universal_hash_for_matching(&form).is_some()
                || valid_dat_for_matching(&form).is_some(),
        )
        .await?
    } else {
        ValidationResultMessage::default()
    };

    if post.action == "validate" || !errors.is_empty() {
        let render_form = add_form_for_render(&form, add_match.as_ref());
        return render_add_submission_errors(
            &state,
            &user,
            &render_form,
            errors,
            validation_result,
            draft_submission.as_ref(),
        )
        .await;
    }

    let mut changes = build_add_submission_changes(
        &form,
        &ref_data.all_media_types,
        &ref_data.all_systems,
        add_match.as_ref(),
    );

    if draft_submission.is_none()
        && user.role.can_edit_directly()
        && !is_verification
        && !submit_to_queue
    {
        let linked_validation_errors = approval_conflicts_to_linked_validation_errors(
            queue_service::find_approval_conflicts(
                &state.pool,
                SubmissionType::Disc,
                target_disc_id,
                &changes,
            )
            .await?,
        );
        if !linked_validation_errors.is_empty() {
            let render_form = add_form_for_render(&form, add_match.as_ref());
            return render_form_with_errors(
                &state,
                0,
                user.clone(),
                &render_form,
                vec![],
                linked_validation_errors,
                ValidationResultMessage::default(),
                true,
                user.role.can_edit_directly(),
                user.role.can_moderate(),
            )
            .await;
        }
    }

    let submitter_id = if can_submit_as {
        let submit_as_username = normalize_submit_as_username(form.submit_as.as_deref())
            .map_err(|message| AppError::BadRequest(format!("Submit As: {message}")))?;
        find_or_create_submit_as_user(&state.pool, &submit_as_username).await?
    } else {
        user.id
    };

    let submission_comment = form
        .submission_comment
        .as_deref()
        .map(normalize_newlines)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let request_fingerprint = submission_fingerprint(&form);

    if save_as_draft {
        attach_draft_form_snapshot(&mut changes, &form)?;
        if let Some(draft_submission) = draft_submission.as_ref() {
            let expected_revision = form
                .submission_revision
                .as_deref()
                .and_then(|value| value.trim().parse::<i64>().ok())
                .ok_or_else(|| AppError::BadRequest(STALE_DRAFT_FORM_ERROR.into()))?;
            queue_service::save_draft_submission(
                &state.pool,
                draft_submission.id,
                user.id,
                target_disc_id,
                changes,
                submission_comment.as_deref(),
                dump_log_text,
                extra_upload_url_text,
                Some(&form.submission_token),
                Some(&request_fingerprint),
                expected_revision,
            )
            .await?
            .ok_or_else(|| AppError::BadRequest(STALE_DRAFT_FORM_ERROR.into()))?;
            return Ok(Redirect::to(&user_drafts_url(&user.username)).into_response());
        }

        let creation = queue_service::create_draft_submission(
            &state.pool,
            SubmissionType::Disc,
            user.id,
            target_disc_id,
            changes,
            submission_comment.as_deref(),
            dump_log_text,
            extra_upload_url_text,
            Some(&form.submission_token),
            Some(&request_fingerprint),
        )
        .await?;
        if creation.created {
            state.draft_count_cache.increment(user.id).await;
        }
        return if creation.submission.status == SubmissionStatus::Draft {
            Ok(Redirect::to(&user_drafts_url(&user.username)).into_response())
        } else {
            Ok(processed_submission_redirect(&creation.submission))
        };
    }

    if let Some(draft_submission) = draft_submission.as_ref() {
        let expected_revision = form
            .submission_revision
            .as_deref()
            .and_then(|value| value.trim().parse::<i64>().ok())
            .ok_or_else(|| {
                AppError::BadRequest(STALE_DRAFT_FORM_ERROR.into())
            })?;
        queue_service::submit_draft_submission(
            &state.pool,
            draft_submission.id,
            user.id,
            target_disc_id,
            changes,
            submission_comment.as_deref(),
            dump_log_text,
            extra_upload_url_text,
            Some(&form.submission_token),
            Some(&request_fingerprint),
            expected_revision,
        )
        .await?
        .ok_or_else(|| AppError::BadRequest(STALE_DRAFT_FORM_ERROR.into()))?;
        state.draft_count_cache.decrement(user.id).await;
        return Ok(Redirect::to(&user_queue_url(&user.username)).into_response());
    }

    if user.role.can_edit_directly() && !is_verification && !submit_to_queue {
        match queue_service::create_and_approve_submission(
            &state.pool,
            SubmissionType::Disc,
            submitter_id,
            target_disc_id,
            changes,
            submission_comment.as_deref(),
            dump_log_text,
            extra_upload_url_text,
            Some(&form.submission_token),
            Some(&request_fingerprint),
            user.id,
        )
        .await?
        {
            queue_service::DirectSubmissionOutcome::Approved(disc_id) => {
                Ok(Redirect::to(&format!("/disc/{disc_id}")).into_response())
            }
            queue_service::DirectSubmissionOutcome::Existing(submission) => {
                Ok(processed_submission_redirect(&submission))
            }
            queue_service::DirectSubmissionOutcome::Conflicts(conflicts) => {
                form.submission_token = generate_submission_token();
                let render_form = add_form_for_render(&form, add_match.as_ref());
                render_form_with_errors(
                    &state,
                    0,
                    user.clone(),
                    &render_form,
                    vec![],
                    approval_conflicts_to_linked_validation_errors(conflicts),
                    ValidationResultMessage::default(),
                    true,
                    user.role.can_edit_directly(),
                    user.role.can_moderate(),
                )
                .await
            }
        }
    } else {
        let creation = queue_service::create_submission(
            &state.pool,
            SubmissionType::Disc,
            submitter_id,
            target_disc_id,
            changes,
            submission_comment.as_deref(),
            dump_log_text,
            extra_upload_url_text,
            Some(&form.submission_token),
            Some(&request_fingerprint),
        )
        .await?;
        let submission = creation.submission;

        if !creation.created && submission.status != SubmissionStatus::Pending {
            return Ok(processed_submission_redirect(&submission));
        }

        if user.role.can_edit_directly() {
            Ok(Redirect::to(&format!("/queue/{}", submission.id)).into_response())
        } else {
            Ok(Redirect::to(&user_queue_url(&user.username)).into_response())
        }
    }
}

pub(crate) fn build_flat_changes(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
) -> serde_json::Value {
    let new_edc = form_edc_bool(form);
    let new_error_count: serde_json::Value = form
        .error_count
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map(|v| serde_json::json!(v))
        .unwrap_or(serde_json::Value::Null);
    let new_layerbreaks: Vec<i32> = form
        .layerbreak
        .iter()
        .filter_map(|s| {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                s.parse::<i32>().ok()
            }
        })
        .collect();
    let new_universal_hash =
        norm_opt_str(form.universal_hash.as_deref()).map(|hash| hash.to_ascii_lowercase());
    let mut new_ring_codes = form
        .ring_codes_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .map(normalize_ring_codes_for_changes)
        .unwrap_or(serde_json::json!([]));
    let new_sector_ranges: Vec<serde_json::Value> =
        validation::parse_sector_range_pairs(form.sector_ranges.as_deref().unwrap_or(""))
            .into_iter()
            .map(|(start, end)| serde_json::json!({"start": start, "end": end}))
            .collect();
    let new_bca_mastering: Vec<String> =
        if validation::media_allows_bca_mastering(form.media_type.trim()) {
            form.bca_mastering
                .iter()
                .map(|s| validation::normalize_bca_mastering_input(s.trim()))
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            Vec::new()
        };
    let new_regions = norm_str_vec(form.regions.clone());
    let new_languages = disc_service::include_base_languages(form.languages.clone());
    let mut new_tags = norm_str_vec(form.tags.clone());
    new_tags.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    new_tags.dedup();
    let new_serials = norm_str_vec_keep_order(form.serial.clone());
    let new_editions = norm_str_vec_keep_order(form.edition.clone());
    let new_edition_foreign = form
        .edition
        .iter()
        .enumerate()
        .filter(|(_, edition)| !edition.trim().is_empty())
        .map(|(index, _)| {
            form.edition_foreign
                .get(index)
                .map(|value| value.trim().to_string())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    let new_barcodes = norm_str_vec_keep_order(form.barcode.clone());

    let rom_ext = all_media_types
        .iter()
        .find(|m| m.code == form.media_type)
        .map(|m| m.rom_extension.as_str())
        .unwrap_or("");
    normalize_ring_code_cues_for_changes(&mut new_ring_codes, rom_ext);
    let new_cue = norm_opt_multiline_str(form.cue.as_deref()).map(|c| simplify_cue(&c, rom_ext));
    let new_sbi = if sbi_available_for_selection(
        all_systems,
        all_media_types,
        &form.system_code,
        &form.media_type,
    ) {
        norm_opt_multiline_str(form.sbi.as_deref()).map(|sbi| normalize_sbi_hex_case(&sbi))
    } else {
        None
    };

    serde_json::json!({
        "system_code": form.system_code.trim(),
        "media_type": form.media_type.trim(),
        "title": form.title.trim(),
        "category": form.category.trim(),
        "tags": new_tags,
        "title_foreign": norm_opt_str(form.title_foreign.as_deref()),
        "title_alternative": norm_opt_str(form.title_alternative.as_deref()),
        "disc_number": norm_opt_str(form.disc_number.as_deref()),
        "disc_title": norm_opt_str(form.disc_title.as_deref()),
        "disc_title_foreign": norm_opt_str(form.disc_title_foreign.as_deref()),
        "filename_suffix": norm_opt_str(form.filename_suffix.as_deref()),
        "serial": new_serials,
        "version": norm_opt_str(form.version.as_deref()),
        "edition": new_editions,
        "edition_foreign": new_edition_foreign,
        "barcode": new_barcodes,
        "comments": norm_opt_multiline_str(form.comments.as_deref()),
        "contents": norm_opt_multiline_str(form.contents.as_deref()),
        "error_count": new_error_count,
        "exe_date": norm_opt_multiline_str(form.exe_date.as_deref()),
        "internal_serial": norm_opt_str(form.internal_serial.as_deref()),
        "volume_label": norm_opt_str(form.volume_label.as_deref()),
        "edc": new_edc,
        "layerbreaks": new_layerbreaks,
        "pvd": norm_opt_multiline_str(form.pvd.as_deref()).map(|s| normalize_pvd_hex_dump(&s)),
        "pic": norm_opt_multiline_str(form.pic.as_deref()).map(|s| normalize_pic_hex(&s)),
        "bca": norm_opt_multiline_str(form.bca.as_deref()).map(|s| normalize_compact_hex(&s)),
        "bca_mastering": new_bca_mastering,
        "header": norm_opt_multiline_str(form.header.as_deref()).map(|s| normalize_binary_hex_dump(&s)),
        "dmi": norm_opt_multiline_str(form.dmi.as_deref())
            .and_then(|text| disc_service::parse_dmi_input(&text, dmi_length_for_selection(all_systems, form.system_code.trim(), form.media_type.trim())).ok().flatten())
            .map(|bytes| format_compact_hex(&bytes)),
        "protection": norm_opt_multiline_str(form.protection.as_deref()),
        "sbi": new_sbi,
        "universal_hash": new_universal_hash,
        "cuesheet": new_cue,
        "dat": norm_opt_multiline_str(form.files_xml.as_deref())
            .map(|s| simplify_files_xml(&s, rom_ext))
            .map(|dat| normalize_dat_hash_case(&dat)),
        "extras": norm_opt_multiline_str(form.extras.as_deref())
            .map(|s| {
                let system = all_systems
                    .iter()
                    .find(|system| system.code == form.system_code.trim());
                let system_has_extras = system.is_some_and(|system| system.has_extras);
                let media_has_ss = media_has_ss(all_media_types, form.media_type.trim());
                let media_is_cd = media_code_is_cd(all_media_types, form.media_type.trim());
                let normal_track_count =
                    validation::dat_rom_count(form.files_xml.as_deref().unwrap_or(""));
                let extras = if system_has_extras && media_is_cd {
                    // Leadin/Leadout tracks
                    validation::validate_cd_extras(&s, form.cue.as_deref().unwrap_or("")).map(|()| {
                        disc_service::parse_cd_extras(&s, normal_track_count)
                    })
                } else if media_has_ss {
                    // XGD extras
                    disc_service::parse_typed_extras(&s, validation::dvd_extra_file_types())
                } else if system.is_some_and(|system| system.has_dec_iso) && !media_is_cd {
                    // Decrypted ISO hashes
                    disc_service::parse_dec_iso_extras(&s)
                } else {
                    Ok(Vec::new())
                };
                match extras {
                    Ok(extras) => disc_service::format_extras_lines(&extras),
                    Err(_) => s.lines().map(str::to_string).collect(),
                }
            })
            .unwrap_or_default(),
        "regions": new_regions,
        "languages": new_languages,
        "ring_codes": new_ring_codes,
        "sector_ranges": new_sector_ranges,
        "status": normalized_disc_status(&form.status),
    })
}

fn is_empty_json(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.trim().is_empty(),
        serde_json::Value::Array(a) => a.is_empty(),
        serde_json::Value::Object(o) => o.is_empty(),
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) => false,
    }
}

fn scalar_operation_change(
    old: &serde_json::Value,
    new: &serde_json::Value,
) -> Option<serde_json::Value> {
    if old == new {
        return None;
    }
    if is_empty_json(old) && is_empty_json(new) {
        return None;
    }
    if is_empty_json(old) {
        return Some(serde_json::json!({ "add": { "new": new } }));
    }
    if is_empty_json(new) {
        return Some(serde_json::json!({ "remove": { "old": old } }));
    }
    Some(serde_json::json!({ "modify": { "old": old, "new": new } }))
}

fn json_str_vec(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn set_operation_change(
    old_values: &[String],
    new_values: &[String],
    allow_removal: bool,
) -> Option<serde_json::Value> {
    let mut out = serde_json::Map::new();
    let add_values: Vec<String> = new_values
        .iter()
        .filter(|value| !old_values.iter().any(|old| old == *value))
        .cloned()
        .collect();
    let remove_values: Vec<String> = if allow_removal {
        old_values
            .iter()
            .filter(|value| !new_values.iter().any(|new| new == *value))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    if !add_values.is_empty() {
        out.insert("add".to_string(), serde_json::json!(add_values));
    }
    if !remove_values.is_empty() {
        out.insert("remove".to_string(), serde_json::json!(remove_values));
    }
    if out.is_empty() {
        None
    } else {
        Some(serde_json::Value::Object(out))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DatTrackDigest {
    size: i64,
    crc: String,
    md5: String,
    sha1: String,
}

fn dat_attr(line: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = line.find(&needle)? + needle.len();
    let end = line[start..].find('"')? + start;
    Some(line[start..end].to_string())
}

fn dat_track_map(dat: &str) -> Option<std::collections::BTreeMap<String, DatTrackDigest>> {
    let mut out = std::collections::BTreeMap::new();
    for raw_line in dat.lines() {
        let line = raw_line.trim();
        if !line.starts_with("<rom ") {
            continue;
        }
        let name = dat_attr(line, "name")?;
        let track = extract_track_from_filename(&name)?;
        let size = dat_attr(line, "size")?.parse::<i64>().ok()?;
        let crc = dat_attr(line, "crc")?.to_ascii_lowercase();
        let md5 = dat_attr(line, "md5")?.to_ascii_lowercase();
        let sha1 = dat_attr(line, "sha1")?.to_ascii_lowercase();
        if out.contains_key(&track) {
            return None;
        }
        out.insert(
            track,
            DatTrackDigest {
                size,
                crc,
                md5,
                sha1,
            },
        );
    }
    Some(out)
}

fn dat_tracks_differ(old: &str, new: &str) -> bool {
    match (dat_track_map(old), dat_track_map(new)) {
        (Some(a), Some(b)) => a != b,
        _ => normalize_multiline(Some(old)) != normalize_multiline(Some(new)),
    }
}

fn parse_csv_items(value: &str) -> Vec<String> {
    let mut items: Vec<String> = value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    items.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    items.dedup();
    items
}

fn normalize_csv_field(value: &str) -> String {
    parse_csv_items(value).join(", ")
}

fn ring_layer_change(
    old_layer: Option<&serde_json::Value>,
    new_layer: Option<&serde_json::Value>,
    layer_index: usize,
    _allow_removal: bool,
) -> Option<serde_json::Value> {
    let old_default = serde_json::json!({
        "mastering_code": "",
        "mastering_sid": "",
        "toolstamps": "",
        "mould_sids": "",
        "additional_moulds": ""
    });
    let new_default = old_default.clone();
    let old_layer = old_layer.unwrap_or(&old_default);
    let new_layer = new_layer.unwrap_or(&new_default);

    let mut out = serde_json::Map::new();
    out.insert("index".to_string(), serde_json::json!(layer_index));

    for field in ["mastering_code", "mastering_sid"] {
        if let Some(change) = scalar_operation_change(&old_layer[field], &new_layer[field]) {
            out.insert(field.to_string(), change);
        }
    }

    for field in ["toolstamps", "mould_sids", "additional_moulds"] {
        let old_csv = normalize_csv_field(old_layer[field].as_str().unwrap_or(""));
        let new_csv = normalize_csv_field(new_layer[field].as_str().unwrap_or(""));
        if let Some(change) =
            scalar_operation_change(&serde_json::json!(old_csv), &serde_json::json!(new_csv))
        {
            out.insert(field.to_string(), change);
        }
    }

    if out.len() > 1 {
        Some(serde_json::Value::Object(out))
    } else {
        None
    }
}

fn ring_entry_change(
    old_entry: Option<&serde_json::Value>,
    new_entry: Option<&serde_json::Value>,
    allow_removal: bool,
    entry_id: Option<i32>,
) -> Option<serde_json::Value> {
    let is_removal = old_entry.is_some() && new_entry.is_none();
    let old_default = serde_json::json!({
        "offset_value": "",
        "offset_extra_value": "",
        "sample_start": "",
        "comment": "",
        "cue_variant": "",
        "layers": []
    });
    let new_default = old_default.clone();
    let old_entry = old_entry.unwrap_or(&old_default);
    let new_entry = new_entry.unwrap_or(&new_default);

    let mut out = serde_json::Map::new();
    if let Some(id) = entry_id {
        out.insert("id".to_string(), serde_json::json!(id));
    }
    if is_removal {
        out.insert("remove".to_string(), serde_json::json!(true));
        for key in [
            "offset_value",
            "offset_extra_value",
            "sample_start",
            "comment",
            "cue_variant",
        ] {
            let val = old_entry[key].as_str().unwrap_or("");
            if !val.is_empty() {
                out.insert(key.to_string(), serde_json::json!(val));
            }
        }
        let old_layers = old_entry["layers"].as_array().cloned().unwrap_or_default();
        let layer_summaries: Vec<serde_json::Value> = old_layers
            .iter()
            .enumerate()
            .filter_map(|(idx, layer)| {
                let ma_code = layer["mastering_code"].as_str().unwrap_or("");
                let ma_sid = layer["mastering_sid"].as_str().unwrap_or("");
                let toolstamp = layer["toolstamps"].as_str().unwrap_or("");
                let mo_sid = layer["mould_sids"].as_str().unwrap_or("");
                let mo_other = layer["additional_moulds"].as_str().unwrap_or("");
                if ma_code.is_empty() && ma_sid.is_empty() && toolstamp.is_empty() && mo_sid.is_empty() && mo_other.is_empty() {
                    return None;
                }
                let mut summary = serde_json::json!({ "index": idx, "mastering_code": ma_code, "mastering_sid": ma_sid });
                if !toolstamp.is_empty() {
                    summary["toolstamps"] = serde_json::json!(toolstamp);
                }
                if !mo_sid.is_empty() {
                    summary["mould_sids"] = serde_json::json!(mo_sid);
                }
                if !mo_other.is_empty() {
                    summary["additional_moulds"] = serde_json::json!(mo_other);
                }
                Some(summary)
            })
            .collect();
        if !layer_summaries.is_empty() {
            out.insert("layers".to_string(), serde_json::json!(layer_summaries));
        }
        return Some(serde_json::Value::Object(out));
    }

    for (history_field, old_key, new_key) in [
        ("offset_value", "offset_value", "offset_value"),
        (
            "offset_extra_value",
            "offset_extra_value",
            "offset_extra_value",
        ),
        ("sample_data_start", "sample_start", "sample_start"),
        ("comment", "comment", "comment"),
    ] {
        if let Some(change) = scalar_operation_change(&old_entry[old_key], &new_entry[new_key]) {
            out.insert(history_field.to_string(), change);
        }
    }
    if let Some(change) =
        scalar_operation_change(&old_entry["cue_variant"], &new_entry["cue_variant"])
    {
        out.insert("cue_variant".to_string(), change);
    }

    let old_layers = old_entry["layers"].as_array().cloned().unwrap_or_default();
    let new_layers = new_entry["layers"].as_array().cloned().unwrap_or_default();
    let max_len = old_layers.len().max(new_layers.len());
    let mut layer_changes: Vec<serde_json::Value> = Vec::new();
    for idx in 0..max_len {
        let old_layer = old_layers.get(idx);
        let new_layer = new_layers.get(idx);
        if let Some(layer_change) = ring_layer_change(old_layer, new_layer, idx, allow_removal) {
            layer_changes.push(layer_change);
        }
    }
    if !layer_changes.is_empty() {
        out.insert("layers".to_string(), serde_json::json!(layer_changes));
    }

    if out.is_empty() || (out.len() == 1 && out.contains_key("id")) {
        None
    } else {
        let _ = allow_removal;
        Some(serde_json::Value::Object(out))
    }
}

fn ring_codes_history_changes(
    old_ring_codes: &serde_json::Value,
    new_ring_codes: &serde_json::Value,
    allow_removal: bool,
) -> serde_json::Value {
    let mut old_arr = old_ring_codes.as_array().cloned().unwrap_or_default();
    let mut new_arr = new_ring_codes.as_array().cloned().unwrap_or_default();
    let max_layers = old_arr
        .iter()
        .chain(new_arr.iter())
        .map(|e| e["layers"].as_array().map(|a| a.len()).unwrap_or(0))
        .max()
        .unwrap_or(0);
    disc_service::sort_ring_codes_json(&mut old_arr, max_layers);
    disc_service::sort_ring_codes_json(&mut new_arr, max_layers);
    let mut changes: Vec<serde_json::Value> = Vec::new();
    let mut old_by_id: std::collections::HashMap<i32, &serde_json::Value> =
        std::collections::HashMap::new();
    for old_entry in &old_arr {
        if let Some(id) = old_entry
            .get("id")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32)
        {
            old_by_id.insert(id, old_entry);
        }
    }
    let mut seen_old_ids = std::collections::HashSet::new();

    for new_entry in &new_arr {
        let maybe_id = new_entry
            .get("id")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32);
        if let Some(id) = maybe_id {
            if let Some(old_entry) = old_by_id.get(&id) {
                seen_old_ids.insert(id);
                if let Some(change) =
                    ring_entry_change(Some(old_entry), Some(new_entry), allow_removal, Some(id))
                {
                    changes.push(change);
                }
            } else if let Some(change) =
                ring_entry_change(None, Some(new_entry), allow_removal, None)
            {
                changes.push(change);
            }
        } else if let Some(change) = ring_entry_change(None, Some(new_entry), allow_removal, None) {
            changes.push(change);
        }
    }

    if allow_removal {
        for old_entry in &old_arr {
            if let Some(id) = old_entry
                .get("id")
                .and_then(|v| v.as_i64())
                .map(|v| v as i32)
            {
                if !seen_old_ids.contains(&id) {
                    if let Some(change) = ring_entry_change(Some(old_entry), None, true, Some(id)) {
                        changes.push(change);
                    }
                }
            }
        }
    }

    serde_json::json!(changes)
}

fn ring_layer_is_empty(layer: &serde_json::Value) -> bool {
    [
        "mastering_code",
        "mastering_sid",
        "toolstamps",
        "mould_sids",
        "additional_moulds",
    ]
    .iter()
    .all(|field| {
        layer
            .get(*field)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    })
}

fn ring_entry_is_empty(entry: &serde_json::Value) -> bool {
    [
        "offset_value",
        "offset_extra_value",
        "sample_start",
        "comment",
        "cue_variant",
    ]
    .iter()
    .all(|field| {
        entry
            .get(*field)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    }) && entry
        .get("layers")
        .and_then(serde_json::Value::as_array)
        .map(|layers| layers.iter().all(ring_layer_is_empty))
        .unwrap_or(true)
}

fn filter_ring_codes_for_capabilities(
    ring_codes_json: Option<&str>,
    media_layers: usize,
    media_is_cd: bool,
    has_offset_extra: bool,
    has_sample_start: bool,
) -> Option<String> {
    let raw = ring_codes_json?;
    let Ok(mut ring_codes) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Some(raw.to_string());
    };
    let Some(entries) = ring_codes.as_array_mut() else {
        return Some(raw.to_string());
    };

    for entry in entries.iter_mut() {
        let Some(entry_obj) = entry.as_object_mut() else {
            continue;
        };
        if !media_is_cd {
            entry_obj.insert("offset_value".to_string(), serde_json::json!(""));
            entry_obj.insert("cue_variant".to_string(), serde_json::json!(""));
        }
        if !media_is_cd || !has_offset_extra {
            entry_obj.insert("offset_extra_value".to_string(), serde_json::json!(""));
        }
        if !media_is_cd || !has_sample_start {
            entry_obj.insert("sample_start".to_string(), serde_json::json!(""));
        }

        let Some(layers) = entry_obj
            .get_mut("layers")
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        let supported_layer_count = media_layers.saturating_add(1);
        if layers.len() > supported_layer_count {
            let label_side = layers.pop().expect("non-empty layers");
            layers.truncate(media_layers);
            layers.push(label_side);
        }
    }
    entries.retain(|entry| !ring_entry_is_empty(entry));

    Some(ring_codes.to_string())
}

fn filter_unsupported_fields_for_changes(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
) -> DiscEditForm {
    let mut filtered = form.clone();
    let Some(system) = all_systems
        .iter()
        .find(|system| system.code == form.system_code)
    else {
        return filtered;
    };
    let Some(media) = all_media_types
        .iter()
        .find(|media| media.code == form.media_type)
    else {
        return filtered;
    };
    if !system
        .media_types
        .iter()
        .any(|media_code| media_code == &media.code)
    {
        return filtered;
    }

    if !system.has_title_foreign {
        filtered.title_foreign = None;
    }
    if !system.has_disc_number {
        filtered.disc_number = None;
    }
    if !system.has_disc_title {
        filtered.disc_title = None;
    }
    if !system.has_disc_title_foreign {
        filtered.disc_title_foreign = None;
    }
    if !system.has_serial {
        filtered.serial.clear();
    }
    if !system.has_version {
        filtered.version = None;
    }
    if !system.has_edition {
        filtered.edition.clear();
        filtered.edition_foreign.clear();
    }
    if !system.has_barcode {
        filtered.barcode.clear();
    }
    if !system.has_exe_date {
        filtered.exe_date = None;
    }
    if !system.has_internal_serial {
        filtered.internal_serial = None;
    }
    if !system.has_volume_label {
        filtered.volume_label = None;
    }
    if !system.has_edc {
        filtered.edc.clear();
    }
    if !system.has_pvd {
        filtered.pvd = None;
    }
    if !system.has_header {
        filtered.header = None;
    }
    if !system.has_bca {
        filtered.bca = None;
    }
    if !validation::media_allows_bca_mastering(&media.code) {
        filtered.bca_mastering.clear();
    }
    if !system.has_universal_hash {
        filtered.universal_hash = None;
    }
    if !system.has_protection {
        filtered.protection = None;
    }
    if !system.has_sector_ranges {
        filtered.sector_ranges = None;
    }

    let media_is_cd = is_cd_rom_extension(&media.rom_extension);
    if !(system.has_error_count && media_is_cd) {
        filtered.error_count = None;
    }
    if !(system.has_sbi && media_is_cd) {
        filtered.sbi = None;
    }
    if !media.pic {
        filtered.pic = None;
    }
    if !(system.has_dmi && media.dmi) {
        filtered.dmi = None;
    }
    if !media_is_cd {
        filtered.cue = None;
    }

    let layerbreak_layers = if media.has_dummy_layer {
        (media.layer_count - 1).max(1) as usize
    } else {
        media.layer_count.max(1) as usize
    };
    let media_layers = media.layer_count.max(1) as usize;
    filtered.layerbreak.truncate(layerbreak_layers.saturating_sub(1));
    filtered.ring_codes_json = filter_ring_codes_for_capabilities(
        filtered.ring_codes_json.as_deref(),
        media_layers,
        media_is_cd,
        system.has_offset_extra,
        system.has_sample_start,
    );

    filtered
}

fn build_history_changes(
    form: &DiscEditForm,
    detail: Option<&DiscDetail>,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
    include_status: bool,
) -> serde_json::Value {
    let db_snapshot = detail
        .map(disc_service::build_snapshot_from_disc)
        .unwrap_or_else(|| serde_json::json!({}));
    let filtered_form = filter_unsupported_fields_for_changes(form, all_media_types, all_systems);
    let form_snapshot = build_flat_changes(&filtered_form, all_media_types, all_systems);

    let Some(db_obj) = db_snapshot.as_object() else {
        return serde_json::json!({});
    };
    let Some(form_obj) = form_snapshot.as_object() else {
        return serde_json::json!({});
    };

    let mut changes = serde_json::Map::new();
    let allow_removal = detail.is_some();

    for key in [
        "system_code",
        "media_type",
        "category",
        "title",
        "title_foreign",
        "title_alternative",
        "disc_number",
        "disc_title",
        "disc_title_foreign",
        "filename_suffix",
        "version",
        "error_count",
        "exe_date",
        "internal_serial",
        "volume_label",
        "edc",
        "comments",
        "contents",
        "protection",
        "sector_ranges",
        "sbi",
        "universal_hash",
        "pvd",
        "header",
        "bca",
        "pic",
        "dmi",
        "cuesheet",
        "status",
        "layerbreaks",
    ] {
        if key == "status" && !include_status {
            continue;
        }
        if key == "dmi"
            && form.dmi.is_none()
            && dmi_available_for_selection(
                all_systems,
                all_media_types,
                &form.system_code,
                &form.media_type,
            )
        {
            continue;
        }
        let old = db_obj.get(key).unwrap_or(&serde_json::Value::Null);
        let new = form_obj.get(key).unwrap_or(&serde_json::Value::Null);
        if key == "pvd" && disc_service::pvd_values_equal(old, new) {
            continue;
        }
        let Some(change) = scalar_operation_change(old, new) else {
            continue;
        };
        changes.insert(key.to_string(), change);
    }

    {
        let key = "bca_mastering";
        let old = db_obj.get(key).unwrap_or(&serde_json::Value::Null);
        let new = form_obj.get(key).unwrap_or(&serde_json::Value::Null);
        let old_values = json_str_vec(old);
        let new_values = json_str_vec(new);
        if let Some(change) = set_operation_change(&old_values, &new_values, allow_removal) {
            changes.insert(key.to_string(), change);
        }
    }

    {
        let key = "extras";
        let old_values = json_str_vec(db_obj.get(key).unwrap_or(&serde_json::Value::Null));
        let new_values = json_str_vec(form_obj.get(key).unwrap_or(&serde_json::Value::Null));
        let cue_changed = db_obj.get("cuesheet") != form_obj.get("cuesheet");
        if let Some(change) = set_operation_change(&old_values, &new_values, allow_removal && (include_status || cue_changed)) {
            changes.insert(key.to_string(), change);
        }
    }

    {
        let key = "dat";
        let old = db_obj.get(key).unwrap_or(&serde_json::Value::Null);
        let new = form_obj.get(key).unwrap_or(&serde_json::Value::Null);
        let different = match (old.as_str(), new.as_str()) {
            (Some(o), Some(n)) => dat_tracks_differ(o, n),
            _ => old != new,
        };
        if different {
            if let Some(change) = scalar_operation_change(old, new) {
                changes.insert(key.to_string(), change);
            }
        }
    }

    let edition_fields = ["edition", "edition_foreign"];
    if edition_fields.iter().any(|key| {
        let old = db_obj.get(*key).unwrap_or(&serde_json::Value::Null);
        let new = form_obj.get(*key).unwrap_or(&serde_json::Value::Null);
        old != new && !(is_empty_json(old) && is_empty_json(new))
    }) {
        for key in edition_fields {
            changes.insert(
                key.to_string(),
                serde_json::json!({
                    "modify": {
                        "old": db_obj.get(key).unwrap_or(&serde_json::Value::Null),
                        "new": form_obj.get(key).unwrap_or(&serde_json::Value::Null)
                    }
                }),
            );
        }
    }

    for key in ["regions", "languages", "tags", "serial", "barcode"] {
        let old = db_obj.get(key).unwrap_or(&serde_json::Value::Null);
        let new = form_obj.get(key).unwrap_or(&serde_json::Value::Null);
        let old_values = json_str_vec(old);
        let new_values = json_str_vec(new);
        if let Some(change) = set_operation_change(&old_values, &new_values, allow_removal) {
            changes.insert(key.to_string(), change);
        }
    }

    {
        let old_ring_codes_ui = detail
            .map(build_ring_codes_json_from_detail)
            .unwrap_or_else(|| serde_json::json!([]));
        let new_ring_codes = form_obj
            .get("ring_codes")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        let list = ring_codes_history_changes(&old_ring_codes_ui, &new_ring_codes, allow_removal);
        if list.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
            changes.insert("ring_codes".to_string(), list);
        }
    }

    serde_json::Value::Object(changes)
}

pub(crate) fn build_sparse_edit_changes(
    form: &DiscEditForm,
    detail: &DiscDetail,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
) -> serde_json::Value {
    build_history_changes(form, Some(detail), all_media_types, all_systems, true)
}

pub(crate) fn build_sparse_disc_submission_changes(
    form: &DiscEditForm,
    detail: &DiscDetail,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
) -> serde_json::Value {
    build_history_changes(form, Some(detail), all_media_types, all_systems, false)
}

pub(crate) fn build_new_disc_changes(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
) -> serde_json::Value {
    build_history_changes(form, None, all_media_types, all_systems, false)
}

fn populate_xbox_internal_serial(form: &mut DiscEditForm) {
    let Some(text) = form.dmi.as_deref().filter(|text| !text.trim().is_empty()) else {
        return;
    };
    let Ok(dmi) = disc_service::parse_binary_hex_input(text) else {
        return;
    };

    let (mid, _, ringcode) = crate::routes::disc_view::parse_xbox_dmi(Some(&dmi));
    let prefix_length = if ringcode.is_empty() { 5 } else { 6 };
    let Some(prefix) = mid
        .get(..prefix_length)
        .filter(|prefix| prefix.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    else {
        return;
    };
    form.internal_serial = Some(format!("{}-{}", &prefix[..2], &prefix[2..]));
}

fn derive_bca_mastering_tail(bytes: &[u8]) -> Option<String> {
    (bytes.len() >= 16).then(|| {
        bytes[bytes.len() - 16..]
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<String>()
    })
}

fn build_add_submission_changes(
    form: &DiscEditForm,
    all_media_types: &[EditMediaTypeRow],
    all_systems: &[System],
    add_match: Option<&AddDiscMatch>,
) -> serde_json::Value {
    let system_code = add_match
        .map(|matched| matched.system_code.as_str())
        .unwrap_or_else(|| form.system_code.trim());
    let media_code = add_match
        .map(|matched| matched.media_type.as_str())
        .unwrap_or_else(|| form.media_type.trim());
    let mut add_form = form.clone();
    add_form.system_code = system_code.to_string();
    add_form.media_type = media_code.to_string();
    let bca_input = form.bca.as_deref().map(str::trim).filter(|bca| !bca.is_empty());
    let preserve_existing_bca = bca_input.is_none();
    let mut derived_bca_mastering = None;

    if validation::media_allows_bca_mastering(media_code) {
        if let Some(bca) = bca_input {
            if let Ok(bytes) = disc_service::parse_binary_hex_input(bca) {
                derived_bca_mastering = derive_bca_mastering_tail(&bytes);
                add_form.bca = if !bytes.is_empty() && bytes.len() == 192 {
                    Some(format_compact_hex(&bytes))
                } else {
                    None
                };
            }
        }
    }

    let mut changes = build_new_disc_changes(&add_form, all_media_types, all_systems);
    if add_match.is_some() {
        if let Some(obj) = changes.as_object_mut() {
            if form.system_code.trim().is_empty() {
                obj.remove("system_code");
            }
            if form.media_type.trim().is_empty() {
                obj.remove("media_type");
            }
        }
    }
    if preserve_existing_bca {
        if let Some(obj) = changes.as_object_mut() {
            obj.remove("bca");
            obj.remove("bca_mastering");
        }
    } else if let Some(record) = derived_bca_mastering {
        if let Some(obj) = changes.as_object_mut() {
            obj.insert("bca_mastering".to_string(), serde_json::json!({ "add": [record] }));
        }
    }
    if add_match.is_some() {
        if let Some(obj) = changes.as_object_mut() {
            if form_edc_selection(form).is_none() {
                obj.remove("edc");
            }
            if form.layerbreak.iter().all(|s| s.trim().is_empty()) {
                obj.remove("layerbreaks");
            }
        }
    }
    changes
}

fn attach_draft_form_snapshot(
    changes: &mut serde_json::Value,
    form: &DiscEditForm,
) -> AppResult<()> {
    let mut draft_form = form.clone();
    draft_form.submission_token.clear();
    draft_form.draft_submission_id = None;
    draft_form.submission_revision = None;
    draft_form.submission_comment = None;
    let draft_form = serde_json::to_value(draft_form)
        .map_err(|error| AppError::Internal(format!("failed to serialize draft form: {error}")))?;
    let Some(changes) = changes.as_object_mut() else {
        return Err(AppError::Internal(
            "draft changes are not a JSON object".into(),
        ));
    };
    changes.insert("draft_form".to_string(), draft_form);
    Ok(())
}

#[cfg(test)]
mod operation_delta_tests {
    use super::*;

    #[test]
    fn xbox_internal_serial_is_derived_from_xmid_and_xemid() {
        let mut xbox_dmi = vec![0u8; 0x804];
        xbox_dmi[12..20].copy_from_slice(b"AB12301A");
        let mut xbox_form = new_disc_form();
        xbox_form.internal_serial = Some("MANUAL".to_string());
        xbox_form.dmi = Some(format_compact_hex(&xbox_dmi));
        populate_xbox_internal_serial(&mut xbox_form);
        assert_eq!(xbox_form.internal_serial.as_deref(), Some("AB-123"));

        let mut xbox360_dmi = vec![0u8; 0x804];
        xbox360_dmi[48..52].copy_from_slice(&[1, 2, 3, 4]);
        xbox360_dmi[68..80].copy_from_slice(b"AB123403E0BX");
        let mut xbox360_form = new_disc_form();
        xbox360_form.dmi = Some(format_compact_hex(&xbox360_dmi));
        populate_xbox_internal_serial(&mut xbox360_form);
        assert_eq!(xbox360_form.internal_serial.as_deref(), Some("AB-1234"));
    }

    #[test]
    fn optional_binary_hex_fields_do_not_autofill_blank_values() {
        assert_eq!(normalize_hex_dump_for_render(None, HexStyle::Pvd), "");

        for blank in ["", "   ", "\r\n\t"] {
            assert_eq!(
                normalize_hex_dump_for_render(Some(blank), HexStyle::Pvd),
                "",
                "PVD"
            );
            for (field, style) in [
                ("Header", HexStyle::Header),
                ("BCA", HexStyle::Compact),
                ("PIC", HexStyle::Compact),
                ("DMI", HexStyle::Compact),
            ] {
                assert_eq!(
                    normalize_hex_dump_for_render(Some(blank), style),
                    "",
                    "{field}"
                );
            }
        }
    }

    #[test]
    fn nonempty_pvd_is_canonicalized_for_render() {
        assert_eq!(
            normalize_hex_dump_for_render(Some("a1 b2"), HexStyle::Pvd),
            "a1 b2"
        );
    }

    #[test]
    fn compact_fields_render_as_space_separated_hex_from_either_input_format() {
        let expected = "A1 B2 C3";
        let hex_dump = format_header_hex_dump(&[0xa1, 0xb2, 0xc3]);
        for input in [hex_dump.as_str(), "a1 b2 c3", "a1b2c3"] {
            assert_eq!(
                normalize_hex_dump_for_render(Some(input), HexStyle::Compact),
                expected
            );
            assert_eq!(normalize_compact_hex(input), expected);
        }
        assert_eq!(
            normalize_hex_dump_for_render(Some("a1 b2 c3"), HexStyle::Header),
            format_header_hex_dump(&[0xa1, 0xb2, 0xc3])
        );
    }

    #[test]
    fn invalid_binary_hex_input_is_preserved_for_render() {
        assert_eq!(
            normalize_hex_dump_for_render(Some("not hex"), HexStyle::Pvd),
            "not hex"
        );
    }

    #[test]
    fn submission_tokens_are_generated_and_preserved_for_rerenders() {
        let token = generate_submission_token();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(submission_token_for_render(&token), token);

        let replacement = submission_token_for_render("invalid");
        assert_eq!(replacement.len(), 64);
        assert_ne!(replacement, "invalid");
    }

    #[test]
    fn disc_forms_lock_submit_buttons_and_preserve_the_clicked_action() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");

        assert!(template.contains(
            r#"<input type="hidden" name="submission_token" value="{{ submission_token }}">"#
        ));
        assert!(template.contains("{% if !is_review_mode %}"));
        assert!(script.contains("if (form.dataset.submitting === 'true')"));
        assert!(script.contains("event.preventDefault()"));
        assert!(script.contains("var submitter = event.submitter"));
        assert!(script.contains("preservedAction.name = submitter.name"));
        assert!(script.contains("preservedAction.value = submitter.value"));
        assert!(script.contains("form.setAttribute('aria-busy', 'true')"));
        assert!(script.contains("button.disabled = true"));
    }

    fn media_rows() -> Vec<EditMediaTypeRow> {
        vec![EditMediaTypeRow {
            code: "DVD".to_string(),
            name: "DVD-ROM".to_string(),
            layer_count: 2,
            pic: false,
            dmi: false,
            rom_extension: "iso".to_string(),
            has_dummy_layer: false,
            has_ss: false,
        }]
    }

    fn media_type() -> MediaType {
        MediaTypeRow {
            code: "DVD".to_string(),
            name: "DVD-ROM".to_string(),
            layer_count: 2,
            pic: false,
            dmi: false,
            rom_extension: "iso".to_string(),
            has_dummy_layer: false,
            has_ss: false,
            dmi_length: 0x804,
            dmi_trailer: None,
        }
        .into()
    }

    fn add_match_target(disc_id: i32, system_code: &str, media_type: &str) -> AddDiscMatchTarget {
        AddDiscMatchTarget {
            disc_id,
            system_code: system_code.to_string(),
            media_type: media_type.to_string(),
            cue: None,
        }
    }

    fn add_match(
        disc_id: i32,
        source: AddDiscMatchSource,
        system_code: &str,
        media_type: &str,
    ) -> AddDiscMatch {
        AddDiscMatch {
            disc_id,
            source,
            system_code: system_code.to_string(),
            media_type: media_type.to_string(),
            cue: None,
        }
    }

    fn test_system() -> System {
        System {
            code: "SYS".to_string(),
            system_type: "Console".to_string(),
            manufacturer: "VG".to_string(),
            name: "Index".to_string(),
            short_name: "VGI".to_string(),
            media_types: vec!["DVD".to_string()],
            has_extras: false,
            has_exe_date: true,
            has_main_exe: false,
            has_sbi: true,
            has_pvd: true,
            has_edc: true,
            has_error_count: true,
            has_universal_hash: true,
            has_title_foreign: true,
            has_disc_title: true,
            has_disc_title_foreign: true,
            has_disc_number: true,
            has_serial: true,
            has_barcode: true,
            has_version: true,
            has_edition: true,
            has_protection: true,
            has_sector_ranges: true,
            has_header: true,
            has_bca: true,
            has_dmi: false,
            has_sample_start: true,
            has_offset_extra: true,
            has_primary_dmi: false,
            has_internal_serial: true,
            has_volume_label: true,
            has_dec_iso: false,
            archives_dirty: false,
            dmi_lengths: Default::default(),
        }
    }

    fn region(code: &str) -> Region {
        Region {
            code: code.to_string(),
            name: code.to_string(),
            flag_code: code.to_string(),
            sort_order: 0,
        }
    }

    fn language(code: &str) -> Language {
        Language {
            code: code.to_string(),
            name: code.to_string(),
            flag_code: code.to_string(),
            sort_order: 0,
            base_code: None,
        }
    }

    fn ring_layer(
        entry_id: i32,
        layer: i32,
        mastering: &str,
        toolstamps: &str,
    ) -> DiscRingCodeLayer {
        DiscRingCodeLayer {
            id: entry_id * 10 + layer,
            entry_id,
            layer,
            mastering_code: Some(mastering.to_string()),
            mastering_sid: Some(format!("SID-{mastering}")),
            mould_sids: String::new(),
            toolstamps: toolstamps.to_string(),
            additional_moulds: String::new(),
        }
    }

    fn ring_entry(id: i32, mastering: &str, toolstamps: &str, comment: &str) -> RingEntryView {
        RingEntryView {
            id,
            offset_value: None,
            offset_extra_value: None,
            sample_data_start: None,
            comment: Some(comment.to_string()),
            cue_variant: None,
            layers: vec![ring_layer(id, 0, mastering, toolstamps)],
        }
    }

    fn base_detail() -> DiscDetail {
        DiscDetail {
            disc: Disc {
                id: 1,
                system_code: "SYS".to_string(),
                media_type: media_type(),
                title: "Old Game".to_string(),
                title_foreign: Some("Old Foreign".to_string()),
                title_alternative: None,
                disc_title: Some("Old Disc Title".to_string()),
                disc_title_foreign: Some("Old Foreign Disc Title".to_string()),
                disc_number: Some("1".to_string()),
                serial: vec!["OLD-001".to_string(), "KEEP-002".to_string()],
                category: Category::Games,
                version: Some("1.0".to_string()),
                edition: vec!["Original".to_string()],
                edition_foreign: vec![String::new()],
                barcode: vec!["111111111111".to_string()],
                comments: Some("old comment".to_string()),
                contents: Some("old contents".to_string()),
                filename_suffix: Some("Old Suffix".to_string()),
                error_count: Some(1),
                exe_date: Some("2020-01-01".to_string()),
                internal_serial: None,
                volume_label: None,
                edc: true,
                layerbreaks: Some(vec![10, 20]),
                protection: Some("old protection".to_string()),
                sbi: None,
                universal_hash: Some(vec![0xaa; 20]),
                cue: None,
                pvd: None,
                pic: None,
                header: None,
                bca: None,
                dmi: None,
                dmi_no_primary: false,
                status: DiscStatus::Unverified,
            },
            system: test_system(),
            regions: vec![region("Europe"), region("Americas")],
            languages: vec![language("en")],
            tags: vec!["Games".to_string()],
            ring_entries: vec![
                ring_entry(10, "MASTER-A", "T1", "old ring"),
                ring_entry(20, "MASTER-B", "T9", "remove ring"),
            ],
            files: vec![],
            dumpers: vec![],
            disc_submission_count: 0,
            sector_ranges: vec![],
            bca_mastering: vec![],
            extras: vec![],
            added_at: None,
            modified_at: None,
        }
    }

    fn form_from_detail(detail: &DiscDetail) -> DiscEditForm {
        DiscEditForm {
            submission_token: generate_submission_token(),
            draft_submission_id: None,
            submission_revision: None,
            system_code: detail.disc.system_code.clone(),
            media_type: detail.disc.media_type.code().to_string(),
            title: detail.disc.title.clone(),
            title_foreign: detail.disc.title_foreign.clone(),
            title_alternative: None,
            disc_number: detail.disc.disc_number.clone(),
            disc_title: detail.disc.disc_title.clone(),
            disc_title_foreign: detail.disc.disc_title_foreign.clone(),
            filename_suffix: detail.disc.filename_suffix.clone(),
            category: detail.disc.category.to_string(),
            tags: detail.tags.clone(),
            regions: detail.regions.iter().map(|r| r.code.clone()).collect(),
            languages: detail.languages.iter().map(|l| l.code.clone()).collect(),
            serial: detail.disc.serial.clone(),
            version: detail.disc.version.clone(),
            edition: detail.disc.edition.clone(),
            edition_foreign: detail.disc.edition_foreign.clone(),
            barcode: detail.disc.barcode.clone(),
            ring_codes_json: Some(build_ring_codes_json_from_detail(detail).to_string()),
            comments: detail.disc.comments.clone(),
            contents: detail.disc.contents.clone(),
            error_count: detail.disc.error_count.map(|v| v.to_string()),
            exe_date: detail.disc.exe_date.clone(),
            internal_serial: detail.disc.internal_serial.clone(),
            volume_label: detail.disc.volume_label.clone(),
            edc: if detail.disc.edc {
                vec!["true".to_string()]
            } else {
                vec!["false".to_string()]
            },
            layerbreak: detail
                .disc
                .layerbreaks
                .clone()
                .unwrap_or_default()
                .into_iter()
                .map(|v| v.to_string())
                .collect(),
            pvd: None,
            pic: None,
            bca: None,
            bca_mastering: vec![],
            header: None,
            dmi: detail.disc.dmi.as_ref().map(|data| format_compact_hex(data)),
            protection: detail.disc.protection.clone(),
            sector_ranges: None,
            sbi: detail.disc.sbi.clone(),
            universal_hash: detail.disc.universal_hash.as_ref().map(|bytes| {
                bytes
                    .iter()
                    .map(|b| format!("{:02x}", b))
                    .collect::<String>()
            }),
            cue: detail.disc.cue.clone(),
            files_xml: None,
            extras: None,
            status: detail.disc.status.to_string(),
            submission_comment: None,
            submit_as: None,
            dump_log: None,
            extra_upload_url: None,
        }
    }

    fn new_disc_form() -> DiscEditForm {
        DiscEditForm {
            submission_token: generate_submission_token(),
            draft_submission_id: None,
            submission_revision: None,
            system_code: "SYS".to_string(),
            media_type: "DVD".to_string(),
            title: "New Game".to_string(),
            title_foreign: Some("New Foreign".to_string()),
            title_alternative: None,
            disc_number: Some("2".to_string()),
            disc_title: Some("Install Disc".to_string()),
            disc_title_foreign: Some("Install Disc Foreign".to_string()),
            filename_suffix: None,
            category: "Games".to_string(),
            tags: vec![],
            regions: vec![
                "Europe".to_string(),
                "Asia".to_string(),
                "Europe".to_string(),
            ],
            languages: vec!["en".to_string(), "ja".to_string(), "en".to_string()],
            serial: vec!["ABC-001".to_string(), "DEF-002".to_string(), "ABC-001".to_string()],
            version: Some("1.0".to_string()),
            edition: vec!["Original".to_string()],
            edition_foreign: vec![String::new()],
            barcode: vec!["1234567890123".to_string()],
            ring_codes_json: Some(
                serde_json::json!([{
                    "offset_value": "0",
                    "offset_extra_value": "",
                    "sample_start": "123",
                    "comment": "new ring",
                    "layers": [{
                        "mastering_code": "MASTER-N",
                        "mastering_sid": "SID-N",
                        "toolstamps": "T2, T1, T2",
                        "mould_sids": "M2, M1",
                        "additional_moulds": ""
                    }]
                }])
                .to_string(),
            ),
            comments: Some("new comment".to_string()),
            contents: Some("new contents".to_string()),
            error_count: Some("7".to_string()),
            exe_date: Some("2024-01-01".to_string()),
            internal_serial: None,
            volume_label: None,
            edc: vec!["true".to_string()],
            layerbreak: vec!["12345".to_string(), "67890".to_string()],
            pvd: None,
            pic: None,
            bca: None,
            bca_mastering: vec![],
            header: None,
            dmi: None,
            protection: Some("new protection".to_string()),
            sector_ranges: None,
            sbi: Some("new sbi".to_string()),
            universal_hash: Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_string()),
            cue: None,
            files_xml: Some(
                r#"<rom name="New Game.iso" size="1" crc="11111111" md5="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" sha1="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" />"#.to_string(),
            ),
            extras: None,
            status: "Verified".to_string(),
            submission_comment: None,
            submit_as: None,
            dump_log: None,
            extra_upload_url: None,
        }
    }

    fn systems_with_edc(has_edc: bool) -> Vec<System> {
        let mut system = test_system();
        system.has_edc = has_edc;
        vec![system]
    }

    fn media_rows_with_cd() -> Vec<EditMediaTypeRow> {
        let mut rows = media_rows();
        rows.push(EditMediaTypeRow {
            code: "CD".to_string(),
            name: "CD-ROM".to_string(),
            layer_count: 1,
            pic: false,
            dmi: false,
            rom_extension: "bin".to_string(),
            has_dummy_layer: false,
            has_ss: false,
        });
        rows
    }

    fn systems_with_sbi_media(has_sbi: bool, media_types: &[&str]) -> Vec<System> {
        let mut system = test_system();
        system.has_sbi = has_sbi;
        system.media_types = media_types.iter().map(|code| code.to_string()).collect();
        vec![system]
    }

    fn systems_with_error_count_media(has_error_count: bool, media_types: &[&str]) -> Vec<System> {
        let mut system = test_system();
        system.has_error_count = has_error_count;
        system.media_types = media_types.iter().map(|code| code.to_string()).collect();
        vec![system]
    }

    fn system_without_optional_fields(media_types: &[&str]) -> System {
        let mut system = test_system();
        system.media_types = media_types.iter().map(|code| code.to_string()).collect();
        system.has_exe_date = false;
        system.has_sbi = false;
        system.has_pvd = false;
        system.has_edc = false;
        system.has_error_count = false;
        system.has_universal_hash = false;
        system.has_title_foreign = false;
        system.has_disc_title = false;
        system.has_disc_number = false;
        system.has_serial = false;
        system.has_barcode = false;
        system.has_version = false;
        system.has_edition = false;
        system.has_protection = false;
        system.has_sector_ranges = false;
        system.has_header = false;
        system.has_bca = false;
        system.has_sample_start = false;
        system.has_offset_extra = false;
        system
    }

    #[test]
    fn build_systems_json_preserves_media_type_preference_order() {
        let mut system = test_system();
        system.media_types = vec!["bd50".to_string(), "cd".to_string(), "dvd9".to_string()];

        let (systems_media_json, systems_flags_json) = build_systems_json(&[system]);
        let systems_media: serde_json::Value = serde_json::from_str(&systems_media_json).unwrap();
        let systems_flags: serde_json::Value = serde_json::from_str(&systems_flags_json).unwrap();
        let media_codes: Vec<_> = systems_media["SYS"]
            .as_array()
            .unwrap()
            .iter()
            .map(|code| code.as_str().unwrap())
            .collect();

        assert_eq!(media_codes, vec!["bd50", "cd", "dvd9"]);
        assert_eq!(systems_flags["SYS"]["has_error_count"], true);
    }

    #[test]
    fn error_count_availability_requires_system_flag_and_cd_media() {
        let media = media_rows_with_cd();
        let supported = systems_with_error_count_media(true, &["DVD", "CD"]);
        let unsupported = systems_with_error_count_media(false, &["DVD", "CD"]);

        assert!(error_count_available_for_selection(
            &supported, &media, "SYS", "CD"
        ));
        assert!(!error_count_available_for_selection(
            &supported, &media, "SYS", "DVD"
        ));
        assert!(!error_count_available_for_selection(
            &unsupported,
            &media,
            "SYS",
            "CD"
        ));
    }

    #[test]
    fn error_count_field_combines_system_and_media_visibility() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");

        assert!(template.contains(r#"data-field-flag="has_error_count""#));
        assert!(script.contains(
            "var showErrorCount = !!MEDIA_IS_CD[code] && systemHasFlag('has_error_count');"
        ));
    }

    #[test]
    fn ring_layers_adds_label_side_layer() {
        assert_eq!(ring_layers(1), 2);
        assert_eq!(ring_layers(2), 3);
        assert_eq!(ring_layers(3), 4);
    }

    #[test]
    fn build_ring_codes_json_includes_label_side_slot() {
        let detail = base_detail();

        let ring_codes = build_ring_codes_json_from_detail(&detail);
        let first_entry = &ring_codes.as_array().unwrap()[0];
        let layers = first_entry["layers"].as_array().unwrap();

        assert_eq!(layers.len(), 3);
        assert_eq!(layers[0]["mastering_code"], "MASTER-A");
        assert_eq!(layers[2]["mastering_code"], "");
    }

    #[test]
    fn validate_form_reports_missing_required_fields_in_red_box_errors() {
        let mut form = new_disc_form();
        form.system_code = String::new();
        form.media_type = String::new();
        form.category = String::new();
        form.title = String::new();
        form.regions = vec![];

        let errors = validate_form(&form, &media_rows(), &systems_with_edc(true));

        assert!(errors.contains(&"System: must be selected".to_string()));
        assert!(errors.contains(&"Media: must be selected".to_string()));
        assert!(errors.contains(&"Category: must be selected".to_string()));
        assert!(errors.contains(&"Title: cannot be empty".to_string()));
        assert!(errors.contains(&"Regions: at least one region must be selected".to_string()));
    }

    #[test]
    fn validate_form_rejects_commas_in_identifier_arrays() {
        let mut form = new_disc_form();
        form.serial = vec![
            "ABC-001, DEF-002".to_string(),
            "GHI-003,JLK-004".to_string(),
        ];
        form.edition = vec!["Original, Rerelease".to_string()];
        form.barcode = vec!["1234567890123, 9876543210987".to_string()];

        let errors = validate_form(&form, &media_rows(), &systems_with_edc(true));

        let serial_error =
            "Disc Serials: commas are not allowed; enter each value separately".to_string();
        let edition_error =
            "Editions: commas are not allowed; enter each value separately".to_string();
        let barcode_error =
            "Barcodes: commas are not allowed; enter each value separately".to_string();

        assert_eq!(
            errors
                .iter()
                .filter(|error| *error == &serial_error)
                .count(),
            1
        );
        assert!(errors.contains(&edition_error));
        assert!(errors.contains(&barcode_error));
    }

    #[test]
    fn validate_form_ignores_blank_identifier_values_for_comma_check() {
        let mut form = new_disc_form();
        form.serial = vec!["".to_string()];
        form.edition = vec!["  ".to_string()];
        form.barcode = vec!["\t".to_string()];

        let errors = validate_form(&form, &media_rows(), &systems_with_edc(true));

        assert!(!errors
            .iter()
            .any(|error| error.contains("commas are not allowed")));
    }

    #[test]
    fn validate_add_submission_form_requires_metadata_for_new_disc() {
        let mut form = new_disc_form();
        form.system_code = String::new();
        form.media_type = String::new();
        form.category = String::new();
        form.title = String::new();
        form.regions = vec![];

        let errors =
            validate_add_submission_form(&form, &media_rows(), &systems_with_edc(true), false, false);

        assert!(errors.contains(&"System: must be selected".to_string()));
        assert!(errors.contains(&"Media: must be selected".to_string()));
        assert!(errors.contains(&"Category: must be selected".to_string()));
        assert!(errors.contains(&"Title: cannot be empty".to_string()));
        assert!(errors.contains(&"Regions: at least one region must be selected".to_string()));
    }

    #[test]
    fn validate_add_submission_form_allows_blank_metadata_for_verification() {
        let mut form = new_disc_form();
        form.system_code = String::new();
        form.media_type = String::new();
        form.category = String::new();
        form.title = String::new();
        form.regions = Vec::new();

        let errors =
            validate_add_submission_form(&form, &media_rows(), &systems_with_edc(true), true, false);

        assert!(!errors.contains(&"System: must be selected".to_string()));
        assert!(!errors.contains(&"Media: must be selected".to_string()));
        assert!(!errors.contains(&"Category: must be selected".to_string()));
        assert!(!errors.contains(&"Title: cannot be empty".to_string()));
        assert!(!errors.contains(&"Regions: at least one region must be selected".to_string()));
    }

    #[test]
    fn validate_add_submission_form_allows_blank_edc_for_verification() {
        let mut form = new_disc_form();
        form.edc = vec![];

        let errors =
            validate_add_submission_form(&form, &media_rows(), &systems_with_edc(true), true, false);

        assert!(!errors.contains(&"EDC: select Yes or No".to_string()));
    }

    #[test]
    fn validate_add_submission_form_allows_blank_cuesheet_only_for_verification() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.cue = None;
        let media = media_rows_with_cd();
        let systems = systems_with_sbi_media(true, &["DVD", "CD"]);
        let required_error = "Cuesheet: required for this media type".to_string();

        let verification_errors = validate_add_submission_form(&form, &media, &systems, true, false);
        assert!(!verification_errors.contains(&required_error));

        let new_disc_errors = validate_add_submission_form(&form, &media, &systems, false, false);
        assert!(new_disc_errors.contains(&required_error));

        let edit_errors = validate_form(&form, &media, &systems);
        assert!(edit_errors.contains(&required_error));
    }

    #[test]
    fn add_disc_requires_ring_offset_for_new_cd_regardless_of_role() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.ring_codes_json = Some(
            serde_json::json!([{
                "offset_value": " ",
                "layers": [{"mastering_code": "MASTER-N"}]
            }])
            .to_string(),
        );
        let media = media_rows_with_cd();
        let required_error = "Ring Code #1: Offset: cannot be empty".to_string();

        for can_moderate in [false, true] {
            let errors = validate_add_submission_ring_offsets(&form, &media, None, can_moderate);
            assert_eq!(errors, vec![required_error.clone()]);
        }
    }

    #[test]
    fn add_disc_requires_ring_offset_for_non_moderator_cd_verification() {
        let mut form = new_disc_form();
        form.media_type = String::new();
        form.ring_codes_json = Some(
            serde_json::json!([{
                "offset_value": "",
                "layers": [{"mastering_code": "MASTER-N"}]
            }])
            .to_string(),
        );
        let media = media_rows_with_cd();

        assert_eq!(
            validate_add_submission_ring_offsets(&form, &media, Some("CD"), false),
            vec!["Ring Code #1: Offset: cannot be empty".to_string()]
        );
        assert!(validate_add_submission_ring_offsets(&form, &media, Some("CD"), true).is_empty());
    }

    #[test]
    fn add_disc_ring_offset_validation_requires_an_entry_with_offset() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.ring_codes_json = Some("[]".to_string());
        let required_error = "Ring Code #1: Offset: cannot be empty".to_string();

        assert_eq!(
            validate_add_submission_ring_offsets(&form, &media_rows_with_cd(), None, false),
            vec![required_error.clone()]
        );

        form.ring_codes_json = None;
        assert_eq!(
            validate_add_submission_ring_offsets(&form, &media_rows_with_cd(), None, false),
            vec![required_error]
        );
    }

    #[test]
    fn ring_offset_is_not_required_for_non_cd_adds_or_disc_edits() {
        let mut form = new_disc_form();
        form.ring_codes_json = Some(
            serde_json::json!([{
                "offset_value": "",
                "layers": [{"mastering_code": "MASTER-N"}]
            }])
            .to_string(),
        );

        assert!(validate_add_submission_ring_offsets(&form, &media_rows(), None, false).is_empty());

        form.media_type = "CD".to_string();
        let media = media_rows_with_cd();
        let systems = systems_with_sbi_media(true, &["DVD", "CD"]);
        assert!(!validate_form(&form, &media, &systems)
            .contains(&"Ring Code #1: Offset: cannot be empty".to_string()));
    }

    #[test]
    fn add_disc_requires_error_count_for_new_cd_regardless_of_role() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.error_count = None;
        let systems = systems_with_error_count_media(true, &["DVD", "CD"]);
        let media = media_rows_with_cd();
        let required_error = "Error Count: cannot be empty".to_string();

        for can_moderate in [false, true] {
            assert_eq!(
                validate_add_submission_error_count(&form, &systems, &media, None, can_moderate),
                vec![required_error.clone()]
            );
        }
    }

    #[test]
    fn moderator_verification_may_omit_error_count() {
        let mut form = new_disc_form();
        form.system_code = String::new();
        form.media_type = String::new();
        form.error_count = Some(" ".to_string());
        let systems = systems_with_error_count_media(true, &["DVD", "CD"]);
        let media = media_rows_with_cd();
        let matched_selection = Some(("SYS", "CD"));

        assert_eq!(
            validate_add_submission_error_count(&form, &systems, &media, matched_selection, false),
            vec!["Error Count: cannot be empty".to_string()]
        );
        assert!(validate_add_submission_error_count(
            &form,
            &systems,
            &media,
            matched_selection,
            true
        )
        .is_empty());
    }

    #[test]
    fn add_disc_does_not_require_inapplicable_error_count() {
        let mut form = new_disc_form();
        form.error_count = None;
        let media = media_rows_with_cd();

        assert!(validate_add_submission_error_count(
            &form,
            &systems_with_error_count_media(true, &["DVD", "CD"]),
            &media,
            None,
            false
        )
        .is_empty());

        form.media_type = "CD".to_string();
        assert!(validate_add_submission_error_count(
            &form,
            &systems_with_error_count_media(false, &["DVD", "CD"]),
            &media,
            None,
            false
        )
        .is_empty());
    }

    #[test]
    fn ordinary_edits_keep_error_count_optional_and_validate_supplied_values() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.error_count = None;
        let media = media_rows_with_cd();
        let systems = systems_with_error_count_media(true, &["DVD", "CD"]);
        let required_error = "Error Count: cannot be empty".to_string();

        assert!(!validate_form(&form, &media, &systems).contains(&required_error));

        form.error_count = Some("-1".to_string());
        assert!(validate_form(&form, &media, &systems)
            .contains(&"Error Count: must be a non-negative integer".to_string()));
    }

    #[test]
    fn validate_add_submission_form_rejects_identifier_commas_for_verification() {
        let mut form = new_disc_form();
        form.system_code = String::new();
        form.media_type = String::new();
        form.category = String::new();
        form.title = String::new();
        form.regions = Vec::new();
        form.serial = vec!["ABC-001, DEF-002".to_string()];

        let errors =
            validate_add_submission_form(&form, &media_rows(), &systems_with_edc(true), true, false);

        assert!(errors.contains(
            &"Disc Serials: commas are not allowed; enter each value separately".to_string()
        ));
        assert!(!errors.contains(&"System: must be selected".to_string()));
        assert!(!errors.contains(&"Media: must be selected".to_string()));
        assert!(!errors.contains(&"Category: must be selected".to_string()));
        assert!(!errors.contains(&"Title: cannot be empty".to_string()));
        assert!(!errors.contains(&"Regions: at least one region must be selected".to_string()));
    }

    #[test]
    fn validate_add_submission_form_couples_system_and_media_for_verification() {
        let mut form = new_disc_form();
        form.system_code = String::new();
        form.media_type = "DVD".to_string();

        let errors =
            validate_add_submission_form(&form, &media_rows(), &systems_with_edc(true), true, false);
        assert!(errors.contains(&"Media: select a system first".to_string()));

        form.system_code = "SYS".to_string();
        form.media_type = String::new();
        let errors =
            validate_add_submission_form(&form, &media_rows(), &systems_with_edc(true), true, false);
        assert!(errors.contains(&"Media: must be selected".to_string()));

        form.media_type = "BAD".to_string();
        let errors =
            validate_add_submission_form(&form, &media_rows(), &systems_with_edc(true), true, false);
        assert!(errors.contains(&"Media: must be valid for the selected system".to_string()));
    }

    #[test]
    fn add_disc_match_lookup_error_is_generic_form_error() {
        assert_eq!(
            add_disc_match_lookup_errors(),
            vec!["Disc matching: could not check existing discs. Please try again.".to_string()]
        );
    }

    #[test]
    fn add_disc_select_options_start_blank_and_restrict_media_until_system_selected() {
        let systems = build_add_system_options(&[test_system()], "");
        assert_eq!(systems.first().unwrap().code, "");
        assert!(systems.first().unwrap().selected);

        let media = build_add_media_options(&media_rows(), "", "");
        assert_eq!(media.first().unwrap().code, "");
        assert!(media.first().unwrap().selected);
        assert!(media.iter().skip(1).all(|option| option.hidden));

        let media = build_add_media_options(&media_rows(), "SYS", "DVD");
        assert!(media.first().unwrap().hidden);
        assert!(media.iter().skip(1).all(|option| !option.hidden));

        let categories = build_add_category_options(
            &[CategoryRow {
                id: 1,
                name: "Games".to_string(),
            }],
            "",
        );
        assert_eq!(categories.first().unwrap().value, "");
        assert!(categories.first().unwrap().selected);
    }

    #[test]
    fn add_minimal_mode_requires_complete_system_media_selection() {
        assert!(add_requires_system_media(true, "", ""));
        assert!(add_requires_system_media(true, "SYS", ""));
        assert!(add_requires_system_media(true, "", "DVD"));
        assert!(!add_requires_system_media(true, "SYS", "DVD"));
        assert!(!add_requires_system_media(false, "", ""));
    }

    #[test]
    fn validate_form_requires_edc_choice_for_edc_systems() {
        let mut form = new_disc_form();
        form.edc = vec![];

        let errors = validate_form(&form, &media_rows(), &systems_with_edc(true));

        assert!(errors.contains(&"EDC: select Yes or No".to_string()));
    }

    #[test]
    fn validate_form_accepts_yes_or_no_edc_choices() {
        let mut form = new_disc_form();

        form.edc = vec!["true".to_string()];
        assert!(
            !validate_form(&form, &media_rows(), &systems_with_edc(true))
                .contains(&"EDC: select Yes or No".to_string())
        );

        form.edc = vec!["false".to_string()];
        assert!(
            !validate_form(&form, &media_rows(), &systems_with_edc(true))
                .contains(&"EDC: select Yes or No".to_string())
        );
    }

    #[test]
    fn validate_form_does_not_require_edc_for_non_edc_systems() {
        let mut form = new_disc_form();
        form.edc = vec![];

        let errors = validate_form(&form, &media_rows(), &systems_with_edc(false));

        assert!(!errors.contains(&"EDC: select Yes or No".to_string()));
    }

    #[test]
    fn sbi_availability_requires_system_flag_and_cd_media() {
        let media = media_rows_with_cd();

        assert!(!sbi_available_for_selection(
            &systems_with_sbi_media(true, &["DVD", "CD"]),
            &media,
            "SYS",
            "DVD"
        ));
        assert!(sbi_available_for_selection(
            &systems_with_sbi_media(true, &["DVD", "CD"]),
            &media,
            "SYS",
            "CD"
        ));
        assert!(!sbi_available_for_selection(
            &systems_with_sbi_media(false, &["DVD", "CD"]),
            &media,
            "SYS",
            "CD"
        ));
        assert!(!sbi_available_for_selection(
            &systems_with_sbi_media(true, &["DVD"]),
            &media,
            "SYS",
            "CD"
        ));
    }

    #[test]
    fn validate_form_ignores_sbi_when_media_is_not_cd() {
        let mut form = new_disc_form();
        form.sbi = Some("not sbi data".to_string());

        let errors = validate_form(
            &form,
            &media_rows(),
            &systems_with_sbi_media(true, &["DVD"]),
        );

        assert!(!errors.iter().any(|error| error.starts_with("SBI:")));
    }

    #[test]
    fn build_flat_changes_gates_sbi_by_media_and_system_flag() {
        let valid_sbi = "MSF: 02:03:04 Q-Data: 410102 03:04:05 00 06:07:08 ABCD";
        let media = media_rows_with_cd();

        let mut dvd_form = new_disc_form();
        dvd_form.sbi = Some(valid_sbi.to_string());
        let dvd_snapshot = build_flat_changes(
            &dvd_form,
            &media,
            &systems_with_sbi_media(true, &["DVD", "CD"]),
        );
        assert!(dvd_snapshot["sbi"].is_null());

        let mut cd_form = new_disc_form();
        cd_form.media_type = "CD".to_string();
        cd_form.sbi = Some(valid_sbi.to_string());
        let cd_snapshot = build_flat_changes(
            &cd_form,
            &media,
            &systems_with_sbi_media(true, &["DVD", "CD"]),
        );
        assert_eq!(cd_snapshot["sbi"], serde_json::json!(valid_sbi));

        let no_flag_snapshot = build_flat_changes(
            &cd_form,
            &media,
            &systems_with_sbi_media(false, &["DVD", "CD"]),
        );
        assert!(no_flag_snapshot["sbi"].is_null());
    }

    #[test]
    fn final_change_filter_preserves_live_form_and_unsanitized_flat_snapshot() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.ring_codes_json = Some(
            serde_json::json!([{
                "offset_value": "12",
                "offset_extra_value": "34",
                "sample_start": "56",
                "comment": "",
                "layers": [{
                    "mastering_code": "MASTER",
                    "mastering_sid": "",
                    "toolstamps": "",
                    "mould_sids": "",
                    "additional_moulds": ""
                }]
            }])
            .to_string(),
        );
        let mut system = test_system();
        system.media_types = vec!["CD".to_string()];
        system.has_offset_extra = false;
        system.has_sample_start = false;
        let media = media_rows_with_cd();

        let flat_snapshot = build_flat_changes(&form, &media, &[system.clone()]);
        let final_changes = build_new_disc_changes(&form, &media, &[system]);
        let original_rings: serde_json::Value =
            serde_json::from_str(form.ring_codes_json.as_deref().unwrap()).unwrap();
        let final_ring = &final_changes["ring_codes"][0];

        assert_eq!(original_rings[0]["offset_extra_value"], "34");
        assert_eq!(original_rings[0]["sample_start"], "56");
        assert_eq!(flat_snapshot["ring_codes"][0]["offset_extra_value"], "34");
        assert_eq!(flat_snapshot["ring_codes"][0]["sample_start"], "56");
        assert_eq!(
            final_ring["offset_value"],
            serde_json::json!({ "add": { "new": "12" } })
        );
        assert!(final_ring.get("offset_extra_value").is_none());
        assert!(final_ring.get("sample_data_start").is_none());
    }

    #[test]
    fn final_change_filter_clears_unsupported_system_and_media_fields() {
        let mut form = new_disc_form();
        form.pvd = Some("00000000  00".to_string());
        form.pic = Some("AA".to_string());
        form.bca = Some("BB".to_string());
        form.header = Some("CC".to_string());
        form.sector_ranges = Some("1-2".to_string());
        form.cue = Some("FILE \"Track.bin\" BINARY".to_string());
        form.ring_codes_json = Some(
            serde_json::json!([
                {
                    "offset_value": "1",
                    "offset_extra_value": "2",
                    "sample_start": "3",
                    "comment": "keep",
                    "layers": [
                        {
                            "mastering_code": "L0",
                            "mastering_sid": "",
                            "toolstamps": "",
                            "mould_sids": "",
                            "additional_moulds": ""
                        },
                        {
                            "mastering_code": "L1",
                            "mastering_sid": "",
                            "toolstamps": "",
                            "mould_sids": "",
                            "additional_moulds": ""
                        },
                        {
                            "mastering_code": "UNSUPPORTED",
                            "mastering_sid": "",
                            "toolstamps": "",
                            "mould_sids": "",
                            "additional_moulds": ""
                        },
                        {
                            "mastering_code": "LABEL",
                            "mastering_sid": "",
                            "toolstamps": "",
                            "mould_sids": "",
                            "additional_moulds": ""
                        }
                    ]
                },
                {
                    "offset_value": "",
                    "offset_extra_value": "",
                    "sample_start": "99",
                    "comment": "",
                    "layers": []
                }
            ])
            .to_string(),
        );
        let system = system_without_optional_fields(&["DVD"]);

        let filtered = filter_unsupported_fields_for_changes(&form, &media_rows(), &[system]);
        let rings: serde_json::Value =
            serde_json::from_str(filtered.ring_codes_json.as_deref().unwrap()).unwrap();

        assert!(filtered.title_foreign.is_none());
        assert!(filtered.disc_number.is_none());
        assert!(filtered.disc_title.is_none());
        assert!(filtered.serial.is_empty());
        assert!(filtered.version.is_none());
        assert!(filtered.edition.is_empty());
        assert!(filtered.barcode.is_empty());
        assert!(filtered.error_count.is_none());
        assert!(filtered.exe_date.is_none());
        assert!(filtered.edc.is_empty());
        assert!(filtered.pvd.is_none());
        assert!(filtered.pic.is_none());
        assert!(filtered.bca.is_none());
        assert!(filtered.header.is_none());
        assert!(filtered.protection.is_none());
        assert!(filtered.sector_ranges.is_none());
        assert!(filtered.sbi.is_none());
        assert!(filtered.universal_hash.is_none());
        assert!(filtered.cue.is_none());
        assert_eq!(filtered.layerbreak, vec!["12345"]);
        assert_eq!(rings.as_array().unwrap().len(), 1);
        assert_eq!(rings[0]["offset_value"], "");
        assert_eq!(rings[0]["offset_extra_value"], "");
        assert_eq!(rings[0]["sample_start"], "");
        assert_eq!(rings[0]["layers"].as_array().unwrap().len(), 3);
        assert_eq!(rings[0]["layers"][0]["mastering_code"], "L0");
        assert_eq!(rings[0]["layers"][1]["mastering_code"], "L1");
        assert_eq!(rings[0]["layers"][2]["mastering_code"], "LABEL");

        assert_eq!(form.title_foreign.as_deref(), Some("New Foreign"));
        assert!(form.ring_codes_json.as_deref().unwrap().contains("\"99\""));
    }

    #[test]
    fn edit_and_approval_changes_remove_existing_unsupported_data() {
        let mut detail = base_detail();
        detail.ring_entries[0].offset_value = Some(1);
        detail.ring_entries[0].offset_extra_value = Some(2);
        detail.ring_entries[0].sample_data_start = Some(3);
        let form = form_from_detail(&detail);
        let systems = [system_without_optional_fields(&["DVD"])];
        let media = media_rows();

        let edit_changes = build_sparse_edit_changes(&form, &detail, &media, &systems);
        let approval_changes =
            build_sparse_disc_submission_changes(&form, &detail, &media, &systems);

        for changes in [&edit_changes, &approval_changes] {
            assert_eq!(
                changes["title_foreign"],
                serde_json::json!({ "remove": { "old": "Old Foreign" } })
            );
            assert_eq!(
                changes["serial"],
                serde_json::json!({ "remove": ["OLD-001", "KEEP-002"] })
            );
            assert_eq!(
                changes["error_count"],
                serde_json::json!({ "remove": { "old": 1 } })
            );

            let ring_change = changes["ring_codes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["id"].as_i64() == Some(10))
                .unwrap();
            assert_eq!(
                ring_change["offset_value"],
                serde_json::json!({ "remove": { "old": "1" } })
            );
            assert_eq!(
                ring_change["offset_extra_value"],
                serde_json::json!({ "remove": { "old": "2" } })
            );
            assert_eq!(
                ring_change["sample_data_start"],
                serde_json::json!({ "remove": { "old": "3" } })
            );
        }
    }

    #[test]
    fn build_sparse_edit_changes_removes_legacy_non_cd_sbi_on_edit() {
        let mut detail = base_detail();
        detail.disc.sbi =
            Some("MSF: 02:03:04 Q-Data: 410102 03:04:05 00 06:07:08 ABCD".to_string());
        let form = form_from_detail(&detail);

        let changes =
            build_sparse_edit_changes(&form, &detail, &media_rows(), &systems_with_edc(true));

        assert_eq!(
            changes["sbi"],
            serde_json::json!({
                "remove": {
                    "old": "MSF: 02:03:04 Q-Data: 410102 03:04:05 00 06:07:08 ABCD"
                }
            })
        );
    }

    #[test]
    fn validate_form_requires_universal_hash_to_be_sha1_hex() {
        let mut form = new_disc_form();

        form.universal_hash = Some("abc123".to_string());
        let errors = validate_form(&form, &media_rows(), &systems_with_edc(true));
        assert!(errors.contains(&"Universal Hash: must be 40 hexadecimal characters".to_string()));

        form.universal_hash = Some("g".repeat(40));
        let errors = validate_form(&form, &media_rows(), &systems_with_edc(true));
        assert!(errors
            .contains(&"Universal Hash: must contain only hexadecimal characters".to_string()));
    }

    #[test]
    fn universal_hash_matching_input_accepts_only_valid_sha1_hex() {
        let mut form = new_disc_form();

        form.universal_hash = Some("  AABBCCDDEEFF00112233445566778899AABBCCDD  ".to_string());
        assert_eq!(
            valid_universal_hash_for_matching(&form),
            Some("AABBCCDDEEFF00112233445566778899AABBCCDD")
        );

        form.universal_hash = Some("abc123".to_string());
        assert!(valid_universal_hash_for_matching(&form).is_none());

        form.universal_hash = Some("g".repeat(40));
        assert!(valid_universal_hash_for_matching(&form).is_none());

        form.universal_hash = None;
        assert!(valid_universal_hash_for_matching(&form).is_none());
    }

    #[test]
    fn add_disc_match_prefers_universal_hash_over_dat() {
        assert_eq!(
            resolve_add_disc_match(
                Some(add_match_target(10, "AUDIO-CD", "cd")),
                Some(add_match_target(20, "SYS", "DVD")),
            ),
            Some(add_match(
                10,
                AddDiscMatchSource::UniversalHash,
                "AUDIO-CD",
                "cd",
            ))
        );
        assert_eq!(
            resolve_add_disc_match(None, Some(add_match_target(20, "SYS", "DVD"))),
            Some(add_match(20, AddDiscMatchSource::Dat, "SYS", "DVD"))
        );
        assert_eq!(resolve_add_disc_match(None, None), None);
    }

    #[test]
    fn add_form_for_render_uses_matched_disc_system_media() {
        let mut form = new_disc_form();
        form.system_code = "WRONG".to_string();
        form.media_type = "BAD".to_string();
        form.version = Some("v1.23".to_string());
        form.pvd = Some("0000: 00".to_string());
        let matched = add_match(44, AddDiscMatchSource::Dat, "SYS", "DVD");

        let render_form = add_form_for_render(&form, Some(&matched));

        assert_eq!(render_form.system_code, "SYS");
        assert_eq!(render_form.media_type, "DVD");
        assert_eq!(render_form.version.as_deref(), Some("v1.23"));
        assert_eq!(render_form.pvd.as_deref(), Some("0000: 00"));
        assert_eq!(form.system_code, "WRONG");
        assert_eq!(form.media_type, "BAD");
    }

    #[test]
    fn add_form_for_render_preserves_payload_without_a_match() {
        let mut form = new_disc_form();
        form.system_code.clear();
        form.media_type.clear();
        form.version = Some("v1.23".to_string());
        form.protection = Some("SafeDisc".to_string());

        let render_form = add_form_for_render(&form, None);

        assert!(render_form.system_code.is_empty());
        assert!(render_form.media_type.is_empty());
        assert_eq!(render_form.version.as_deref(), Some("v1.23"));
        assert_eq!(render_form.protection.as_deref(), Some("SafeDisc"));
    }

    #[test]
    fn add_validation_result_message_reflects_match_state() {
        let matched = add_validation_result_for_match(Some((
            123,
            "Game Title (Disc 2) (Bonus Disc)".to_string(),
            AddDiscMatchSource::Dat,
        )));
        assert_eq!(matched.text, "This is a verification submission for");
        assert_eq!(matched.disc_id, 123);
        assert_eq!(matched.disc_title, "Game Title (Disc 2) (Bonus Disc)");
        assert_eq!(matched.suffix, "");

        let universal_hash_matched = add_validation_result_for_match(Some((
            456,
            "Audio Title".to_string(),
            AddDiscMatchSource::UniversalHash,
        )));
        assert_eq!(
            universal_hash_matched.text,
            "This is a verification submission for"
        );
        assert_eq!(universal_hash_matched.disc_id, 456);
        assert_eq!(universal_hash_matched.disc_title, "Audio Title");
        assert_eq!(universal_hash_matched.suffix, " (Universal Hash)");

        let unmatched = add_validation_result_for_match(None);
        assert_eq!(unmatched.text, "This is a new disc submission.");
        assert_eq!(unmatched.disc_id, 0);
        assert_eq!(unmatched.disc_title, "");
        assert_eq!(unmatched.suffix, "");
    }

    #[test]
    fn add_validation_result_skips_invalid_or_missing_dat() {
        let mut form = new_disc_form();
        form.files_xml = None;
        assert!(valid_dat_for_matching(&form).is_none());

        form.files_xml = Some("not dat".to_string());
        assert!(valid_dat_for_matching(&form).is_none());

        form.files_xml = Some(
            r#"<rom name="New Game.iso" size="1" crc="11111111" md5="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" sha1="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" />"#.to_string(),
        );
        assert!(valid_dat_for_matching(&form).is_some());
    }

    #[test]
    fn build_flat_changes_normalizes_all_hexadecimal_fields() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        let pvd_bytes: Vec<u8> = (0u8..96).collect();
        form.pvd = Some(
            pvd_bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(""),
        );
        form.header = Some("a1 b2\nc3 d4".to_string());
        form.bca = Some("a1b2c3d4".to_string());
        form.pic = Some("a1 b2 c3 d4".to_string());
        let mut dmi_bytes = vec![0x11; 0x804];
        dmi_bytes[..6].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef, 0x01, 0x23]);
        form.dmi = Some(dmi_bytes.iter().map(|byte| format!("{byte:02x}")).collect());
        form.sbi = Some("MSF: 02:03:04 Q-Data: a1b2c3 0a:0b:0c 00 0d:0e:0f abcd".to_string());
        form.universal_hash = Some("ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD".to_string());
        form.files_xml = Some(
            r#"<rom name="MixedCase.iso" size="1" crc="ABCDEF12" md5="AABBCCDDEEFF00112233445566778899" sha1="ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD" />"#.to_string(),
        );

        let snapshot = build_flat_changes(
            &form,
            &media_rows_with_cd(),
            &systems_with_sbi_media(true, &["DVD", "CD"]),
        );
        let expected = format_header_hex_dump(&[0xa1, 0xb2, 0xc3, 0xd4]);
        let expected_pvd = format_hex_dump_edit(&pvd_bytes, 0x0320);
        let expected_compact = format_compact_hex(&[0xa1, 0xb2, 0xc3, 0xd4]);
        let expected_dmi = format_compact_hex(&dmi_bytes);

        assert_eq!(snapshot["pvd"].as_str().unwrap(), expected_pvd);
        assert_eq!(snapshot["header"].as_str().unwrap(), expected);
        assert_eq!(snapshot["bca"].as_str().unwrap(), expected_compact);
        assert_eq!(snapshot["pic"].as_str().unwrap(), expected_compact);
        assert_eq!(snapshot["dmi"].as_str().unwrap(), expected_dmi);
        assert_eq!(
            snapshot["sbi"],
            "MSF: 02:03:04 Q-Data: A1B2C3 0A:0B:0C 00 0D:0E:0F ABCD"
        );
        assert_eq!(
            snapshot["universal_hash"],
            "abcdefabcdefabcdefabcdefabcdefabcdefabcd"
        );
        let dat = snapshot["dat"].as_str().unwrap();
        assert!(dat.contains(r#"crc="abcdef12""#));
        assert!(dat.contains(r#"md5="aabbccddeeff00112233445566778899""#));
        assert!(dat.contains(r#"sha1="abcdefabcdefabcdefabcdefabcdefabcdefabcd""#));
    }

    #[test]
    fn generated_disc_name_uses_canonical_rom_name_parts() {
        let region_names = vec!["Japan".to_string(), "USA".to_string()];
        let language_codes = vec!["en".to_string(), "ja".to_string()];

        assert_eq!(
            generated_disc_name(
                "  Sample Game  ",
                &region_names,
                &language_codes,
                Some(" 2 "),
                Some(" Bonus Disc "),
                Some(" Rev 1 "),
            ),
            "Sample Game (Japan, USA) (En,Ja) (Disc 2) (Bonus Disc) (Rev 1)"
        );

        assert_eq!(
            generated_disc_name(
                "Sample Game",
                &region_names,
                &["en".to_string()],
                None,
                None,
                None,
            ),
            "Sample Game (Japan, USA)"
        );
    }

    #[test]
    fn generated_name_key_is_case_insensitive() {
        assert_eq!(
            generated_name_key("Sample Game (USA)"),
            generated_name_key("sample game (usa)")
        );
    }

    #[test]
    fn scalar_operation_change_writes_add_modify_and_remove() {
        assert_eq!(
            scalar_operation_change(&serde_json::Value::Null, &serde_json::json!("New")),
            Some(serde_json::json!({ "add": { "new": "New" } }))
        );
        assert_eq!(
            scalar_operation_change(&serde_json::json!("Old"), &serde_json::json!("New")),
            Some(serde_json::json!({ "modify": { "old": "Old", "new": "New" } }))
        );
        assert_eq!(
            scalar_operation_change(&serde_json::json!("Old"), &serde_json::Value::Null),
            Some(serde_json::json!({ "remove": { "old": "Old" } }))
        );
    }

    #[test]
    fn set_operation_change_is_case_sensitive_and_uses_add_remove() {
        let old = vec!["Original".to_string(), "Europe".to_string()];
        let new = vec!["original".to_string(), "Asia".to_string()];

        assert_eq!(
            set_operation_change(&old, &new, true),
            Some(serde_json::json!({
                "add": ["original", "Asia"],
                "remove": ["Original", "Europe"]
            }))
        );
    }

    #[test]
    fn build_new_disc_changes_preserves_case_distinct_ring_csv_values() {
        let mut form = new_disc_form();
        let mut ring_codes: serde_json::Value =
            serde_json::from_str(form.ring_codes_json.as_deref().unwrap()).unwrap();
        let layer = &mut ring_codes[0]["layers"][0];
        layer["toolstamps"] = serde_json::json!("stamp, STAMP, stamp");
        layer["mould_sids"] = serde_json::json!("mould, MOULD, mould");
        layer["additional_moulds"] = serde_json::json!("additional, ADDITIONAL, additional");
        form.ring_codes_json = Some(ring_codes.to_string());

        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();
        let changes = build_new_disc_changes(&form, &media, &systems_with_edc(true));
        let layer = &changes["ring_codes"][0]["layers"][0];

        assert_eq!(
            layer["toolstamps"],
            serde_json::json!({ "add": { "new": "STAMP, stamp" } })
        );
        assert_eq!(
            layer["mould_sids"],
            serde_json::json!({ "add": { "new": "MOULD, mould" } })
        );
        assert_eq!(
            layer["additional_moulds"],
            serde_json::json!({ "add": { "new": "ADDITIONAL, additional" } })
        );
    }

    #[test]
    fn build_new_disc_changes_writes_explicit_add_delta_without_db_dedup() {
        let form = new_disc_form();
        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();

        let changes = build_new_disc_changes(&form, &media, &systems_with_edc(true));

        assert_eq!(
            changes["title"],
            serde_json::json!({ "add": { "new": "New Game" } })
        );
        assert_eq!(
            changes["error_count"],
            serde_json::json!({ "add": { "new": 7 } })
        );
        assert_eq!(
            changes["edc"],
            serde_json::json!({ "add": { "new": true } })
        );
        assert_eq!(
            changes["universal_hash"],
            serde_json::json!({
                "add": {
                    "new": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                }
            })
        );
        assert_eq!(
            changes["layerbreaks"],
            serde_json::json!({ "add": { "new": [12345] } })
        );
        assert_eq!(
            changes["regions"],
            serde_json::json!({ "add": ["Europe", "Asia", "Europe"] })
        );
        assert_eq!(
            changes["languages"],
            serde_json::json!({ "add": ["en", "ja"] })
        );
        assert_eq!(
            changes["serial"],
            serde_json::json!({ "add": ["ABC-001", "DEF-002", "ABC-001"] })
        );
        assert!(changes["regions"].get("remove").is_none());
        assert_eq!(
            changes["ring_codes"][0]["layers"][0]["toolstamps"],
            serde_json::json!({ "add": { "new": "T1, T2" } })
        );
        assert!(changes.get("status").is_none());
        assert_eq!(
            changes["dat"],
            serde_json::json!({
                "add": {
                    "new": r#"<rom name="Track.bin" size="1" crc="11111111" md5="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" sha1="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" />"#
                }
            })
        );
    }

    #[test]
    fn build_new_disc_changes_normalizes_ringcode_horizontal_whitespace_runs() {
        let mut form = new_disc_form();
        form.ring_codes_json = Some(
            serde_json::json!([{
                "offset_value": "",
                "offset_extra_value": "",
                "sample_start": "",
                "comment": "",
                "layers": [{
                    "mastering_code": "AB  CD",
                    "mastering_sid": "IFPI L123",
                    "toolstamps": "TS  02, TS  01",
                    "mould_sids": "MO \t  01",
                    "additional_moulds": "AM  01"
                }]
            }])
            .to_string(),
        );

        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();
        let changes = build_new_disc_changes(&form, &media, &systems_with_edc(true));
        let layer = &changes["ring_codes"][0]["layers"][0];

        assert_eq!(
            layer["mastering_code"],
            serde_json::json!({ "add": { "new": "AB\tCD" } })
        );
        assert_eq!(
            layer["mastering_sid"],
            serde_json::json!({ "add": { "new": "IFPI L123" } })
        );
        assert_eq!(
            layer["toolstamps"],
            serde_json::json!({ "add": { "new": "TS\t01, TS\t02" } })
        );
        assert_eq!(
            layer["mould_sids"],
            serde_json::json!({ "add": { "new": "MO\t01" } })
        );
        assert_eq!(
            layer["additional_moulds"],
            serde_json::json!({ "add": { "new": "AM\t01" } })
        );
    }

    #[test]
    fn build_new_disc_changes_normalizes_ringcode_signed_integer_fields() {
        let mut form = new_disc_form();
        form.ring_codes_json = Some(
            serde_json::json!([{
                "offset_value": "+1",
                "offset_extra_value": "-2",
                "sample_start": "",
                "comment": "",
                "layers": [{
                    "mastering_code": "MASTER-N",
                    "mastering_sid": "",
                    "toolstamps": "",
                    "mould_sids": "",
                    "additional_moulds": ""
                }]
            }])
            .to_string(),
        );

        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();
        let changes = build_new_disc_changes(&form, &media, &systems_with_edc(true));
        let ring = &changes["ring_codes"][0];

        assert_eq!(
            ring["offset_value"],
            serde_json::json!({ "add": { "new": "1" } })
        );
        assert_eq!(
            ring["offset_extra_value"],
            serde_json::json!({ "add": { "new": "-2" } })
        );
        assert!(ring.get("sample_data_start").is_none());
    }

    #[test]
    fn add_submission_adds_bca_mastering_tail() {
        let mut form = new_disc_form();
        form.media_type = "dvd5gc".to_string();
        let mut bytes: Vec<u8> = (0..176).map(|byte| byte as u8).collect();
        bytes.extend([0x10; 16]);
        form.bca = Some(
            bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
        let mut media = media_rows();
        media[0].code = "dvd5gc".to_string();
        assert_eq!(
            disc_service::parse_binary_hex_input(form.bca.as_deref().unwrap()).unwrap(),
            bytes
        );
        form.bca = Some(
            bytes[..191]
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
        assert_eq!(
            disc_service::parse_binary_hex_input(form.bca.as_deref().unwrap()).unwrap(),
            bytes[..191]
        );
        form.bca = Some(
            bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" "),
        );

        let changes = build_add_submission_changes(
            &form,
            &media,
            &systems_with_edc(true),
            None,
        );

        assert_eq!(
            changes["bca"]["add"]["new"],
            format_compact_hex(&bytes[..192])
        );
        assert_eq!(changes["bca_mastering"], serde_json::json!({ "add": ["10".repeat(16)] }));
        let resolved = queue_service::resolve_submission_snapshot(
            &serde_json::json!({ "bca": null, "bca_mastering": [] }),
            &changes,
        )
        .unwrap();
        assert_eq!(resolved["bca"], format_compact_hex(&bytes[..192]));
        assert_eq!(resolved["bca_mastering"], serde_json::json!(["10".repeat(16)]));
    }

    #[test]
    fn build_add_submission_changes_preserves_explicit_payload_for_verification() {
        let form = new_disc_form();
        let media = media_rows();
        let new_disc_changes = build_add_submission_changes(&form, &media, &systems_with_edc(true), None);

        for source in [AddDiscMatchSource::Dat, AddDiscMatchSource::UniversalHash] {
            let matched = add_match(1, source, "SYS", "DVD");
            let verification_changes = build_add_submission_changes(
                &form,
                &media,
                &systems_with_edc(true),
                Some(&matched),
            );

            assert_eq!(verification_changes, new_disc_changes);
            let restored = queue_service::resolve_submission_snapshot(
                &serde_json::json!({}),
                &verification_changes,
            )
            .unwrap();
            assert_eq!(restored["system_code"], "SYS");
            assert_eq!(restored["media_type"], "DVD");
            assert_eq!(restored["dat"], new_disc_changes["dat"]["add"]["new"]);
        }
    }

    #[test]
    fn build_add_submission_changes_omits_blank_metadata_but_preserves_dat() {
        let mut form = new_disc_form();
        form.system_code = String::new();
        form.media_type = String::new();
        form.category = String::new();
        form.title = String::new();
        form.regions = vec![];
        let matched = add_match(1, AddDiscMatchSource::Dat, "SYS", "DVD");

        let verification_changes = build_add_submission_changes(
            &form,
            &media_rows(),
            &systems_with_edc(true),
            Some(&matched),
        );

        assert!(verification_changes.get("dat").is_some());
        assert!(verification_changes.get("system_code").is_none());
        assert!(verification_changes.get("media_type").is_none());
        assert!(verification_changes.get("category").is_none());
        assert!(verification_changes.get("title").is_none());
        assert!(verification_changes.get("regions").is_none());
    }

    #[test]
    fn build_add_submission_changes_omits_blank_edc_for_verification() {
        let mut form = new_disc_form();
        form.edc = vec![];
        let matched = add_match(1, AddDiscMatchSource::Dat, "SYS", "DVD");

        let changes = build_add_submission_changes(
            &form,
            &media_rows(),
            &systems_with_edc(true),
            Some(&matched),
        );

        assert!(changes.get("edc").is_none());

        let existing = serde_json::json!({ "edc": true });
        let verification = queue_service::resolve_submission_snapshot(&existing, &changes).unwrap();
        assert_eq!(verification["edc"], serde_json::json!(true));
    }

    #[test]
    fn build_add_submission_changes_preserves_explicit_edc_for_verification() {
        let matched = add_match(1, AddDiscMatchSource::Dat, "SYS", "DVD");

        for (selection, expected) in [("true", true), ("false", false)] {
            let mut form = new_disc_form();
            form.edc = vec![selection.to_string()];

            let changes = build_add_submission_changes(
                &form,
                &media_rows(),
                &systems_with_edc(true),
                Some(&matched),
            );

            assert_eq!(
                changes["edc"],
                serde_json::json!({ "add": { "new": expected } })
            );
        }
    }

    #[test]
    fn build_add_submission_changes_omits_blank_cuesheet_for_verification() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.cue = None;
        let media = media_rows_with_cd();
        let systems = systems_with_sbi_media(true, &["DVD", "CD"]);
        let matched = add_match(1, AddDiscMatchSource::Dat, "SYS", "CD");

        let changes = build_add_submission_changes(&form, &media, &systems, Some(&matched));

        assert!(changes.get("cuesheet").is_none());

        let existing = serde_json::json!({ "cuesheet": "existing cuesheet" });
        let verification = queue_service::resolve_submission_snapshot(&existing, &changes).unwrap();
        assert_eq!(
            verification["cuesheet"],
            serde_json::json!("existing cuesheet")
        );
    }

    #[test]
    fn build_add_submission_changes_preserves_supplied_cuesheet_for_verification() {
        let mut form = new_disc_form();
        form.media_type = "CD".to_string();
        form.cue = Some(
            "FILE \"Track.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00".to_string(),
        );
        let media = media_rows_with_cd();
        let systems = systems_with_sbi_media(true, &["DVD", "CD"]);
        let matched = add_match(1, AddDiscMatchSource::Dat, "SYS", "CD");

        let changes = build_add_submission_changes(&form, &media, &systems, Some(&matched));

        assert!(changes.get("cuesheet").is_some());
    }

    #[test]
    fn generated_add_disc_delta_resolves_against_empty_or_existing_snapshot() {
        let changes =
            build_new_disc_changes(&new_disc_form(), &media_rows(), &systems_with_edc(true));

        let new_disc =
            queue_service::resolve_submission_snapshot(&serde_json::json!({}), &changes).unwrap();
        assert_eq!(new_disc["regions"], serde_json::json!(["Europe", "Asia"]));
        assert_eq!(new_disc["languages"], serde_json::json!(["en", "ja"]));
        assert_eq!(
            new_disc["serial"],
            serde_json::json!(["ABC-001", "DEF-002"])
        );

        let existing = serde_json::json!({
            "title": "Existing Game",
            "regions": ["Europe"],
            "languages": ["en"],
            "serial": ["ABC-001"],
            "edition": ["Original"],
            "barcode": ["1234567890123"],
            "ring_codes": []
        });
        let verification = queue_service::resolve_submission_snapshot(&existing, &changes).unwrap();

        assert_eq!(
            verification["regions"],
            serde_json::json!(["Europe", "Asia"])
        );
        assert_eq!(verification["languages"], serde_json::json!(["en", "ja"]));
        assert_eq!(
            verification["serial"],
            serde_json::json!(["ABC-001", "DEF-002"])
        );
        assert_eq!(verification["edition"], serde_json::json!(["Original"]));
        assert_eq!(
            verification["barcode"],
            serde_json::json!(["1234567890123"])
        );
    }

    #[test]
    fn verification_delta_without_metadata_preserves_existing_title_and_regions() {
        let mut form = new_disc_form();
        form.title = String::new();
        form.regions = vec![];
        let matched = add_match(1, AddDiscMatchSource::Dat, "SYS", "DVD");
        let changes = build_add_submission_changes(
            &form,
            &media_rows(),
            &systems_with_edc(true),
            Some(&matched),
        );
        let existing = serde_json::json!({
            "title": "Existing Game",
            "regions": ["Europe"],
            "languages": ["en"],
            "serial": [],
            "edition": [],
            "barcode": [],
            "ring_codes": []
        });

        let verification = queue_service::resolve_submission_snapshot(&existing, &changes).unwrap();

        assert_eq!(verification["title"], serde_json::json!("Existing Game"));
        assert_eq!(verification["regions"], serde_json::json!(["Europe"]));
    }

    #[test]
    fn build_sparse_edit_changes_returns_empty_delta_for_identical_form() {
        let detail = base_detail();
        let form = form_from_detail(&detail);
        let mut media = media_rows();
        media[0].layer_count = 3;
        media[0].rom_extension = "bin".to_string();

        let changes = build_sparse_edit_changes(&form, &detail, &media, &systems_with_edc(true));

        assert_eq!(changes, serde_json::json!({}));
    }

    #[test]
    fn final_edit_changes_remove_error_count_when_capability_is_inapplicable() {
        let detail = base_detail();
        let mut form = form_from_detail(&detail);
        form.error_count = None;

        let changes =
            build_sparse_edit_changes(&form, &detail, &media_rows(), &systems_with_edc(true));

        assert_eq!(
            changes["error_count"],
            serde_json::json!({ "remove": { "old": 1 } })
        );
    }

    #[test]
    fn build_sparse_edit_changes_ignores_hexadecimal_case_only_differences() {
        let mut detail = base_detail();
        detail.disc.media_type = MediaTypeRow {
            code: "CD".to_string(),
            name: "CD-ROM".to_string(),
            layer_count: 1,
            pic: false,
            dmi: false,
            rom_extension: "bin".to_string(),
            has_dummy_layer: false,
            has_ss: false,
            dmi_length: 0x804,
            dmi_trailer: None,
        }
        .into();
        detail.disc.layerbreaks = None;
        detail.disc.sbi =
            Some("MSF: 02:03:04 Q-Data: a1b2c3 0a:0b:0c 00 0d:0e:0f abcd".to_string());
        detail.files = vec![File {
            id: 1,
            disc_id: detail.disc.id,
            track_number: Some("1".to_string()),
            size: 1,
            crc32: "ABCDEF12".to_string(),
            md5: "AABBCCDDEEFF00112233445566778899".to_string(),
            sha1: "ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD".to_string(),
        }];

        let mut form = form_from_detail(&detail);
        form.universal_hash = Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string());
        form.sbi = Some("MSF: 02:03:04 Q-Data: A1B2C3 0A:0B:0C 00 0D:0E:0F ABCD".to_string());
        form.files_xml = Some(
            r#"<rom name="Track.bin" size="1" crc="abcdef12" md5="aabbccddeeff00112233445566778899" sha1="abcdefabcdefabcdefabcdefabcdefabcdefabcd" />"#.to_string(),
        );

        let changes = build_sparse_edit_changes(
            &form,
            &detail,
            &media_rows_with_cd(),
            &systems_with_sbi_media(true, &["DVD", "CD"]),
        );

        assert_eq!(changes, serde_json::json!({}));
    }

    #[test]
    fn build_sparse_edit_changes_ignores_ringcode_space_runs_matching_stored_tabs() {
        let mut detail = base_detail();
        let layer = &mut detail.ring_entries[0].layers[0];
        layer.mastering_code = Some("AB\tCD".to_string());
        layer.mastering_sid = Some("IFPI L123".to_string());
        layer.toolstamps = "TS\t01".to_string();

        let mut form = form_from_detail(&detail);
        let mut ring_codes: serde_json::Value =
            serde_json::from_str(form.ring_codes_json.as_deref().unwrap()).unwrap();
        ring_codes[0]["layers"][0]["mastering_code"] = serde_json::json!("AB  CD");
        ring_codes[0]["layers"][0]["toolstamps"] = serde_json::json!("TS  01");
        form.ring_codes_json = Some(ring_codes.to_string());
        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();

        let changes = build_sparse_edit_changes(&form, &detail, &media, &systems_with_edc(true));

        assert!(changes.get("ring_codes").is_none());
    }

    #[test]
    fn build_sparse_edit_changes_ignores_ringcode_plus_prefix_matching_stored_integer() {
        let mut detail = base_detail();
        detail.ring_entries[0].offset_value = Some(1);
        detail.ring_entries[0].offset_extra_value = Some(1);
        detail.ring_entries[0].sample_data_start = Some(1);
        let mut form = form_from_detail(&detail);
        let mut ring_codes: serde_json::Value =
            serde_json::from_str(form.ring_codes_json.as_deref().unwrap()).unwrap();
        ring_codes[0]["offset_value"] = serde_json::json!("+1");
        ring_codes[0]["offset_extra_value"] = serde_json::json!("1");
        ring_codes[0]["sample_start"] = serde_json::json!("+1");
        form.ring_codes_json = Some(ring_codes.to_string());
        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();

        let changes = build_sparse_edit_changes(&form, &detail, &media, &systems_with_edc(true));

        assert!(changes.get("ring_codes").is_none());
    }

    #[test]
    fn non_direct_edit_preserves_existing_status() {
        let detail = base_detail();
        let mut form = form_from_detail(&detail);
        form.status = String::new();

        preserve_existing_status_for_submission(&mut form, &detail, false);

        assert_eq!(form.status, "Unverified");
        assert!(form_status_is_active(&form));
        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();
        let changes = build_sparse_edit_changes(&form, &detail, &media, &systems_with_edc(true));
        assert!(changes.get("status").is_none());
    }

    #[test]
    fn direct_edit_keeps_submitted_status() {
        let detail = base_detail();
        let mut form = form_from_detail(&detail);
        form.status = "Disabled".to_string();

        preserve_existing_status_for_submission(&mut form, &detail, true);

        assert_eq!(form.status, "Disabled");
        assert!(!form_status_is_active(&form));
        let changes =
            build_sparse_edit_changes(&form, &detail, &media_rows(), &systems_with_edc(true));
        assert_eq!(
            changes["status"],
            serde_json::json!({ "modify": { "old": "Unverified", "new": "Disabled" } })
        );
    }

    #[test]
    fn verification_form_changes_do_not_emit_status() {
        let detail = base_detail();
        let mut form = form_from_detail(&detail);
        form.status = "Disabled".to_string();

        let changes = build_sparse_disc_submission_changes(
            &form,
            &detail,
            &media_rows(),
            &systems_with_edc(true),
        );

        assert!(changes.get("status").is_none());
    }

    #[test]
    fn dmi_edit_delta_preserves_omitted_adds_modifies_and_removes_effective_values() {
        let mut detail = base_detail();
        detail.system.has_dmi = true;
        detail.disc.media_type = {
            let row = MediaTypeRow {
                code: "dvd5wii".to_string(),
                name: "DVD-ROM".to_string(),
                layer_count: 2,
                pic: false,
                rom_extension: "iso".to_string(),
                has_dummy_layer: false,
                has_ss: false,
                dmi_length: 0x804,
                dmi_trailer: None,
                dmi: true,
            };
            row.into()
        };
        detail.system.media_types = vec!["dvd5wii".to_string()];
        let mut original_dmi = vec![0x11; 0x54];
        original_dmi[..5].copy_from_slice(&[1, 2, 3, 4, 5]);
        detail.disc.dmi = Some(original_dmi.clone());
        let dmi_text = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<String>()
        };
        let mut media = media_rows();
        media[0].code = "dvd5wii".to_string();
        media[0].dmi = true;
        let mut systems = systems_with_edc(true);
        systems[0].has_dmi = true;
        systems[0].media_types = vec!["dvd5wii".to_string()];
        systems[0].dmi_lengths.insert("dvd5wii".to_string(), 0x54);

        let mut form = form_from_detail(&detail);
        form.dmi = None;
        let omitted = build_sparse_edit_changes(&form, &detail, &media, &systems);
        assert!(omitted.get("dmi").is_none());

        form.dmi = Some("  ".to_string());
        let blank = build_sparse_edit_changes(&form, &detail, &media, &systems);
        assert_eq!(blank["dmi"], serde_json::json!({ "remove": { "old": format_compact_hex(&original_dmi) } }));

        let mut changed_dmi = original_dmi.clone();
        changed_dmi[4] = 6;
        form.dmi = Some(dmi_text(&changed_dmi));
        let changed = build_sparse_edit_changes(&form, &detail, &media, &systems);
        assert_eq!(changed["dmi"], serde_json::json!({
            "modify": {
                "old": format_compact_hex(&original_dmi),
                "new": format_compact_hex(&changed_dmi)
            }
        }));

        let mut zeroed_dmi = original_dmi.clone();
        zeroed_dmi[4..].fill(0);
        form.dmi = Some(dmi_text(&zeroed_dmi));
        let discarded = build_sparse_edit_changes(&form, &detail, &media, &systems);
        assert_eq!(discarded["dmi"], blank["dmi"]);

        media[0].dmi = false;
        form.dmi = Some(String::new());
        let unavailable = build_sparse_edit_changes(&form, &detail, &media, &systems);
        assert_eq!(
            unavailable["dmi"],
            serde_json::json!({ "remove": { "old": format_compact_hex(&original_dmi) } })
        );
    }

    #[test]
    fn dmi_add_and_resolve_uses_truncated_xgd_effective_value() {
        let mut form = new_disc_form();
        form.system_code = "SYS".to_string();
        form.media_type = "xgd".to_string();
        let mut media = media_rows();
        media[0].code = "xgd".to_string();
        media[0].dmi = true;
        let mut systems = systems_with_edc(true);
        systems[0].has_dmi = true;
        systems[0].media_types = vec!["xgd".to_string()];
        systems[0].dmi_lengths.insert("xgd".to_string(), 0x54);
        let mut bytes = vec![0x11; 0x55];
        bytes[4] = 0x22;
        form.dmi = Some(bytes.iter().map(|byte| format!("{byte:02X}")).collect());

        let changes = build_new_disc_changes(&form, &media, &systems);
        let effective = queue_service::resolve_submission_snapshot(&serde_json::json!({}), &changes).unwrap();
        assert_eq!(changes["dmi"]["add"]["new"], format_compact_hex(&bytes[..0x54]));
        assert_eq!(effective["dmi"], format_compact_hex(&bytes[..0x54]));

        bytes[4..0x54].fill(0);
        bytes[0x54] = 0x22;
        form.dmi = Some(bytes.iter().map(|byte| format!("{byte:02X}")).collect());
        let discarded = build_new_disc_changes(&form, &media, &systems);
        assert!(discarded.get("dmi").is_none());
        let effective = queue_service::resolve_submission_snapshot(&serde_json::json!({}), &discarded).unwrap();
        assert!(effective["dmi"].is_null());
    }

    #[test]
    fn build_sparse_edit_changes_writes_modify_remove_and_set_deltas() {
        let detail = base_detail();
        let mut form = form_from_detail(&detail);
        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();
        media[0].layer_count = 3;
        form.title = "Edited Game".to_string();
        form.version = Some("2.0".to_string());
        form.comments = None;
        form.error_count = None;
        form.edc = vec![];
        form.layerbreak = vec!["10".to_string(), "30".to_string()];
        form.regions = vec!["Europe".to_string(), "Asia".to_string()];
        form.languages = vec!["en".to_string(), "ja".to_string()];
        form.serial = vec!["KEEP-002".to_string(), "NEW-003".to_string()];
        form.edition = vec!["Original".to_string(), "original".to_string()];
        form.barcode = vec![];
        form.universal_hash = Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string());

        let changes = build_sparse_edit_changes(&form, &detail, &media, &systems_with_edc(true));

        assert_eq!(
            changes["title"],
            serde_json::json!({ "modify": { "old": "Old Game", "new": "Edited Game" } })
        );
        assert_eq!(
            changes["version"],
            serde_json::json!({ "modify": { "old": "1.0", "new": "2.0" } })
        );
        assert_eq!(
            changes["comments"],
            serde_json::json!({ "remove": { "old": "old comment" } })
        );
        assert_eq!(
            changes["error_count"],
            serde_json::json!({ "remove": { "old": 1 } })
        );
        assert_eq!(
            changes["edc"],
            serde_json::json!({ "modify": { "old": true, "new": false } })
        );
        assert_eq!(
            changes["layerbreaks"],
            serde_json::json!({ "modify": { "old": [10, 20], "new": [10, 30] } })
        );
        assert_eq!(
            changes["regions"],
            serde_json::json!({ "add": ["Asia"], "remove": ["Americas"] })
        );
        assert_eq!(changes["languages"], serde_json::json!({ "add": ["ja"] }));
        assert_eq!(
            changes["serial"],
            serde_json::json!({ "add": ["NEW-003"], "remove": ["OLD-001"] })
        );
        assert_eq!(
            changes["edition"],
            serde_json::json!({
                "modify": {
                    "old": ["Original"],
                    "new": ["Original", "original"]
                }
            })
        );
        assert_eq!(
            changes["barcode"],
            serde_json::json!({ "remove": ["111111111111"] })
        );
        assert_eq!(
            changes["universal_hash"],
            serde_json::json!({
                "modify": {
                    "old": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "new": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                }
            })
        );
    }

    #[test]
    fn edition_inputs_remain_text_fields_with_native_selector() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");

        assert!(template.contains("const EDITION_SUGGESTIONS ="));
        assert!(!template.contains("<datalist"));
        assert!(!template.contains("list=\"edition-suggestions\""));
        assert!(template.contains(r#"name="edition" autocomplete="off""#));
        assert!(script.contains("function attachEditionSelector(input)"));
        assert!(script.contains("input.removeAttribute('list')"));
        assert!(script.contains("input.setAttribute('autocomplete', 'off')"));
        assert!(script.contains("function ensureEditionSelectorGroup(input)"));
        assert!(script.contains("group.className = 'edition-value-picker'"));
        assert!(script.contains("select.className = 'edition-suggestion-select'"));
        assert!(script.contains("function populateEditionSelect(select)"));
        assert!(script.contains("function refreshEditionSelectors()"));
        assert!(script.contains("var selectedEdition = select.value"));
        assert!(script.contains("input.value = selectedEdition"));
        assert!(script.contains("select.value = ''"));
        assert!(!script.contains("select.name"));
        assert!(!script.contains("select.setAttribute('name'"));
        assert!(script.contains("var INDEPENDENT_INLINE_FIELDS"));
        assert!(script.contains("'serial': true"));
        assert!(script.contains("'edition': true"));
        assert!(script.contains("'barcode': true"));
        assert!(script.contains("'universal_hash': true"));
        assert!(script.contains("'universal_hash': 18"));
        assert!(script.contains("'bca_mastering': 18"));
        assert!(script.contains("function initInlineFieldResizing()"));
        assert!(script.contains("form.addEventListener('input', refit);"));
        assert!(script.contains("return Math.max(defaultWidthPx(input, font)"));
        assert!(script.contains("var TEXT_BUFFER_CHARS = 1;"));
        assert!(script.contains("function inputExtraPx(input, font)"));
        assert!(!script.contains("INPUT_PADDING"));
        assert!(script.contains("if (!hasValue && RING_DEFAULT_WIDTHS[cls])"));
        assert!(script.contains(
            "var RING_CSV_COL_CLASSES = ['ring-tools', 'ring-moulds', 'ring-addmoulds'];"
        ));
        assert!(script.contains("return widest > 0 ? measureText(', ', font) + widest : 0;"));
        assert!(script.contains("function fitInlineInput(input)"));
        assert!(script.contains("function fitInlineInputSoon(input)"));
        assert!(script.contains("window.requestAnimationFrame"));
        assert!(script.contains("isIndependentlySizedInlineField(input.name)"));
        assert!(!script.contains("function updateEditionDatalist"));
        assert!(!script.contains("prepareEditionPicker"));
        assert!(script.contains("function fitInlineGroupForInput(input)"));
    }

    #[test]
    fn serial_and_barcode_plus_buttons_are_available_on_add_disc() {
        let template = include_str!("../../templates/disc_edit.html").replace("\r\n", "\n");

        assert!(template.contains(
            r#"<button type="button" class="outline secondary array-add-btn" onclick="addInlineEntry('serial-list','serial')">+</button>"#
        ));
        assert!(template.contains(
            "{% if !is_add_mode %}\n        <button type=\"button\" class=\"outline secondary array-add-btn\" onclick=\"addInlineEntry('edition-list','edition')\">+</button>\n        {% endif %}"
        ));
        assert!(template.contains(
            r#"<button type="button" class="outline secondary array-add-btn" onclick="addInlineEntry('barcode-list','barcode')">+</button>"#
        ));
        assert!(!template.contains("{% if barcodes.is_empty() %}"));
        assert!(!template
            .contains("{% if loop.first %}\n            <input type=\"text\" name=\"barcode\""));
    }

    #[test]
    fn add_disc_minimal_mode_marks_only_non_minimal_fields() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");
        let css = include_str!("../../static/css/app.css");

        assert!(template.contains("disc-add-minimal"));
        assert!(template.contains("data-add-requires-system-media data-field-flag=\"has_serial\""));
        assert!(template
            .contains("aria-label=\"Regions and languages\" data-add-requires-system-media"));
        assert!(template.contains("aria-label=\"Ring codes\" data-add-requires-system-media"));
        assert!(template.contains("id=\"cue-field\" data-add-requires-system-media"));
        assert!(template.contains("textarea name=\"dat\""));
        assert!(script.contains("function addNeedsSystemMediaSelection()"));
        assert!(script.contains("function enforceAddMinimalMode()"));
        assert!(script.contains("refreshSelectionDependentUi()"));
        assert!(css.contains(".disc-edit.disc-add-minimal [data-add-requires-system-media]"));

        let universal_hash_line = template
            .lines()
            .find(|line| line.contains("data-field-flag=\"has_universal_hash\""))
            .unwrap();
        assert!(!universal_hash_line.contains("data-add-requires-system-media"));

        let dat_line = template
            .lines()
            .find(|line| line.contains("highlight_class(\"files_xml\")"))
            .unwrap();
        assert!(!dat_line.contains("data-add-requires-system-media"));
    }

    #[test]
    fn disc_meta_layout_is_template_native_without_legacy_normalizer() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");

        assert!(template.contains(r#"<div class="disc-meta-fields">"#));
        assert!(template.contains(r#"<label class="disc-meta-row{% if"#));
        assert!(template.contains(r#"<span class="disc-meta-label">System:</span>"#));
        assert!(!script.contains("normalizeLegacyDiscMetaLayout"));
        assert!(!script.contains("splitDiscMetaLabel"));
        assert!(!script.contains("form.insertBefore(metaFields"));
        assert!(script.contains("function fitDiscMetaFields()"));
    }

    #[test]
    fn submit_as_uses_text_field_with_native_selector() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");
        let css = include_str!("../../static/css/app.css");

        assert!(template.contains("const SUBMIT_AS_USERNAMES ="));
        assert!(template.contains("{% if show_submit_as %}"));
        assert!(template.contains(r#"<label>Submit As"#));
        assert!(template.contains(
            r#"<input type="text" name="submit_as" id="submit-as-input" autocomplete="off""#
        ));
        assert!(!template.contains("<datalist"));
        assert!(!template.contains("list=\"submit-as"));
        assert!(!template.contains("select name=\"submit_as\""));

        let comment_pos = template.find(r#"name="submission_comment""#).unwrap();
        let submit_as_pos = template.find(r#"<label>Submit As"#).unwrap();
        let validate_pos = template.find(r#"name="action" value="validate""#).unwrap();
        assert!(comment_pos < submit_as_pos);
        assert!(submit_as_pos < validate_pos);

        assert!(script.contains("function attachSubmitAsSelector(input)"));
        assert!(script.contains("input.removeAttribute('list')"));
        assert!(script.contains("input.setAttribute('autocomplete', 'off')"));
        assert!(script.contains("function ensureSubmitAsSelectorGroup(input)"));
        assert!(script.contains("group.className = 'submit-as-picker'"));
        assert!(script.contains("select.className = 'submit-as-user-select'"));
        assert!(script.contains("function populateSubmitAsSelect(select)"));
        assert!(script.contains("var selectedUser = select.value"));
        assert!(script.contains("input.value = selectedUser"));
        assert!(!script.contains("select.name"));
        assert!(!script.contains("select.setAttribute('name'"));

        assert!(css.contains(".disc-edit .submit-as-picker"));
        assert!(css.contains(".disc-edit .submit-as-picker select.submit-as-user-select"));
    }

    #[test]
    fn add_form_queue_button_is_gated_orange_and_after_submit() {
        let template = include_str!("../../templates/disc_edit.html");
        let css = include_str!("../../static/css/app.css");

        let guard_pos = template.find("{% if show_submit_to_queue %}").unwrap();
        let queue_pos = template
            .find(r#"<button type="submit" name="action" value="queue" class="btn-draft">Queue</button>"#)
            .unwrap();
        let submit_pos = template
            .find(r#"<button type="submit" name="action" value="save">{{ submit_button_text }}</button>"#)
            .unwrap();
        assert!(submit_pos < guard_pos);
        assert!(guard_pos < queue_pos);
        assert!(css.contains(".disc-edit .form-actions .btn-draft"));
    }

    #[test]
    fn submit_as_validation_is_moderator_only_and_preserves_default() {
        let mut form = new_disc_form();

        assert_eq!(
            submit_as_username_for_form("CurrentUser", &form, true),
            "CurrentUser"
        );
        assert_eq!(submit_as_username_for_form("CurrentUser", &form, false), "");

        form.submit_as = Some("  ".to_string());
        assert_eq!(
            validate_submit_as_for_add(&form, true),
            vec!["Submit As: cannot be empty".to_string()]
        );
        assert!(validate_submit_as_for_add(&form, false).is_empty());

        form.submit_as = Some("OtherUser".to_string());
        assert!(validate_submit_as_for_add(&form, true).is_empty());
        assert_eq!(
            submit_as_username_for_form("CurrentUser", &form, true),
            "OtherUser"
        );

        form.submit_as = Some("a".repeat(65));
        assert_eq!(
            validate_submit_as_for_add(&form, true),
            vec!["Submit As: must be 64 characters or fewer".to_string()]
        );
    }

    #[test]
    fn add_submission_logs_are_required_unless_moderator_or_admin() {
        let mut form = new_disc_form();

        assert_eq!(
            validate_add_submission_logs(&form, false),
            vec![
                "Dump Log: cannot be empty".to_string(),
                "Logs Archive URL: cannot be empty".to_string()
            ]
        );
        assert!(validate_add_submission_logs(&form, true).is_empty());

        form.dump_log = Some("  ".to_string());
        form.extra_upload_url = Some("\n\t".to_string());
        assert_eq!(
            validate_add_submission_logs(&form, false),
            vec![
                "Dump Log: cannot be empty".to_string(),
                "Logs Archive URL: cannot be empty".to_string()
            ]
        );

        form.dump_log = Some("  redumper log  ".to_string());
        form.extra_upload_url = Some("  https://example.test/logs  ".to_string());
        assert!(validate_add_submission_logs(&form, false).is_empty());

        form.extra_upload_url = Some("not a url".to_string());
        assert_eq!(
            validate_add_submission_logs(&form, false),
            vec!["Logs Archive URL: must be a valid URL".to_string()]
        );
        assert_eq!(
            validate_add_submission_logs(&form, true),
            vec!["Logs Archive URL: must be a valid URL".to_string()]
        );

        form.extra_upload_url = Some("example.test/logs".to_string());
        assert_eq!(
            validate_add_submission_logs(&form, false),
            vec!["Logs Archive URL: must be a valid URL".to_string()]
        );

        form.extra_upload_url = Some("ftp://example.test/logs".to_string());
        assert_eq!(
            validate_add_submission_logs(&form, false),
            vec!["Logs Archive URL: must be a valid URL".to_string()]
        );

        form.extra_upload_url = Some("http://example.test/logs".to_string());
        assert!(validate_add_submission_logs(&form, false).is_empty());

        assert!(!UserRole::UserPlus.can_moderate());
        assert!(UserRole::Moderator.can_moderate());
        assert!(UserRole::Admin.can_moderate());
    }

    #[test]
    fn queued_edits_require_a_submission_comment() {
        let mut form = new_disc_form();

        assert_eq!(
            validate_edit_submission_comment(&form, false),
            vec!["Submission Comment: required when submitting an edit".to_string()]
        );

        form.submission_comment = Some(" \r\n ".to_string());
        assert_eq!(
            validate_edit_submission_comment(&form, false),
            vec!["Submission Comment: required when submitting an edit".to_string()]
        );

        form.submission_comment = Some("Corrected the title spelling".to_string());
        assert!(validate_edit_submission_comment(&form, false).is_empty());

        form.submission_comment = None;
        assert!(validate_edit_submission_comment(&form, true).is_empty());

        let template = include_str!("../../templates/disc_edit.html");
        assert!(template.contains("Required comment describing this edit"));
        assert!(template.contains(r#"submit_button_text == "Submit" %} required{% endif %}"#));
    }

    #[test]
    fn add_filename_suffix_is_restricted_to_user_plus_and_higher() {
        let mut ordinary_form = new_disc_form();
        ordinary_form.filename_suffix = Some("forged suffix".to_string());
        enforce_add_filename_suffix_access(&mut ordinary_form, None, false).unwrap();
        assert_eq!(ordinary_form.filename_suffix, None);

        let mut privileged_form = new_disc_form();
        privileged_form.filename_suffix = Some("Rev 2".to_string());
        enforce_add_filename_suffix_access(&mut privileged_form, None, true).unwrap();
        assert_eq!(privileged_form.filename_suffix.as_deref(), Some("Rev 2"));

        let draft = DiscSubmission {
            id: 99,
            submission_type: SubmissionType::Disc,
            submitter_id: 1,
            submission_comment: None,
            target_disc_id: None,
            changes_original: None,
            changes: serde_json::json!({
                "filename_suffix": { "add": { "new": "Original suffix" } }
            }),
            dump_log: None,
            extra_upload_url: None,
            submission_token: None,
            submission_fingerprint: None,
            submission_revision: 0,
            status: SubmissionStatus::Draft,
            reviewer_id: None,
            review_comment: None,
            created_at: chrono::Utc::now(),
            reviewed_at: None,
        };
        let mut draft_form = new_disc_form();
        draft_form.filename_suffix = Some("forged replacement".to_string());
        enforce_add_filename_suffix_access(&mut draft_form, Some(&draft), false).unwrap();
        assert_eq!(
            draft_form.filename_suffix.as_deref(),
            Some("Original suffix")
        );

        let template = include_str!("../../templates/disc_edit.html");
        assert!(template.contains("{% if show_filename_suffix %}"));
    }

    #[test]
    fn submit_as_user_resolution_matches_oidc_exact_case_behavior() {
        assert!(FIND_OR_CREATE_USER_SQL.contains("ON CONFLICT (username)"));
        assert!(FIND_OR_CREATE_USER_SQL.contains("RETURNING id"));
        assert!(!FIND_OR_CREATE_USER_SQL
            .to_ascii_lowercase()
            .contains("lower(username)"));

        assert_eq!(
            normalize_submit_as_username(Some("  Alice  ")).unwrap(),
            "Alice"
        );
        assert_eq!(
            normalize_submit_as_username(Some("alice")).unwrap(),
            "alice"
        );
    }

    #[test]
    fn multiline_metadata_textareas_are_not_collapsible() {
        let template = include_str!("../../templates/disc_edit.html");
        let css = include_str!("../../static/css/app.css");

        assert!(template.contains(r#"<label>Contents"#));
        assert!(template.contains(r#"<label>Protection"#));
        assert!(template.contains(r#"<label>SBI"#));
        assert!(!template.contains(
            r#"<details class="collapsible-review-field{% if !self.highlight_class("contents")"#
        ));
        assert!(!template.contains(
            r#"<details class="collapsible-review-field{% if !self.highlight_class("protection")"#
        ));
        assert!(!template.contains(
            r#"<details class="collapsible-review-field{% if !self.highlight_class("sbi")"#
        ));
        assert!(
            !css.contains(".disc-edit .disc-form-section-multiline > .collapsible-review-field")
        );
    }

    #[test]
    fn dump_log_uses_submission_comment_textarea_style() {
        let template = include_str!("../../templates/disc_edit.html").replace("\r\n", "\n");
        let css = include_str!("../../static/css/app.css").replace("\r\n", "\n");
        let script = include_str!("../../static/js/disc_edit.js");

        assert!(template.contains(
            r#"<textarea name="submission_comment" rows="2" class="auto-expand fixed-80""#
        ));
        assert!(template.contains(
            r#"<label>Logs Archive URL
        <input type="text" name="extra_upload_url" value="{{ extra_upload_url }}" maxlength="512">"#
        ));
        assert!(template.contains(
            r#"<textarea name="dump_log" rows="9" class="auto-expand full-width-textarea fixed-80""#
        ));
        assert!(css.contains(
            ".disc-edit textarea[name=\"dump_log\"] {\n    font-family: var(--pico-font-family-monospace);\n}"
        ));
        assert!(!template.contains(
            r#"<textarea name="dump_log" rows="5" class="hex-dump-input auto-expand fixed-80">"#
        ));
        assert!(!template.contains(concat!(
            r#"<details class=""#,
            "dump",
            "-log",
            "-collapsible"
        )));
        assert!(!css.contains(concat!(".dump", "-log", "-collapsible")));
        assert!(!script.contains(concat!("init", "CollapsibleReviewFields")));
        assert!(css.contains("textarea.full-width-textarea {\n    width: 100%;\n}"));
    }

    #[test]
    fn add_disc_dump_log_has_fill_helper() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");
        let css = include_str!("../../static/css/app.css").replace("\r\n", "\n");

        assert!(template.contains(r#"<input type="file" id="dump-log-file-input" accept=".log,.zip" hidden>"#));
        assert!(!template.contains(r#"<small id="dump-log-fill-status""#));
        assert!(template.contains(r#"<button type="button" id="dump-log-upload-btn">"#));
        assert!(template.contains(r#"<button type="button" id="dump-log-fill-btn">"#));
        assert!(!template.contains("dump-log-clear-btn"));
        assert!(!script.contains("dump-log-clear-btn"));
        assert!(!script.contains("uploadButton.hidden"));
        assert!(!script.contains("fillButton.hidden"));
        assert!(script.contains("setDumpLogBusy(form.dataset.submitting === 'true');"));
        assert!(script.contains("status.scrollIntoView({ block: 'center' });"));
        assert!(script.contains("seedOverrides: textarea.dumpLogSeedOverrides || null"));
        assert!(script.contains("textarea.dumpLogSeedOverrides = saved.seedOverrides || null;"));

        assert!(script.contains("function initDumpLogFill()"));
        assert!(script.contains("fetch('/api/parse-redumper-log'"));
        assert!(script.contains("var requestBody = JSON.stringify({ log: textarea.value });"));
        assert!(script.contains("body: requestBody"));
        assert!(script.contains("function applyParsedRedumperLog(data)"));
        assert!(script.contains("saveRingFromDom();"));
        assert!(script.contains("ringEntries[0].offset_value = String(data.offset_value)"));
        assert!(script.contains("ringEntries[0].sample_start = String(data.sample_start)"));
        assert!(script.contains("systemSelect.dispatchEvent(new Event('change'"));
        assert!(script.contains("applyParsedField('media_type', data.media_type)"));
        assert!(
            script
                .find("systemSelect.dispatchEvent(new Event('change'")
                .unwrap()
                < script
                    .find("applyParsedField('media_type', data.media_type)")
                    .unwrap()
        );
        assert!(script.contains("data.edc ? 'true' : 'false'"));
        assert!(script.contains("'protection'"));
        assert!(script.contains("function restoreDumpLogFillStatus()"));
        assert!(script.contains("className = 'validation-result validation-result-new'"));
        assert!(script.contains("preserveDumpLogFillStatus(message);"));
        assert!(script.contains("form.requestSubmit(validateButton);"));
        assert!(script.contains("function enableAddMinimalFieldsForSubmit(form)"));
        assert!(script.contains("[data-add-requires-system-media] input:disabled"));
        assert!(script.contains("[data-add-requires-system-media] select:disabled"));
        assert!(script.contains("[data-add-requires-system-media] textarea:disabled"));
        assert!(script.contains("if (!systemSelect || !(systemSelect.value || '').trim())"));
        assert!(script.contains("enableAddMinimalFieldsForSubmit(form);"));
        assert!(
            script
                .find("enableAddMinimalFieldsForSubmit(form);")
                .unwrap()
                < script.find("form.requestSubmit(validateButton);").unwrap()
        );
        assert!(
            !script.contains("System was not detected; choose the system, then click Validate.")
        );
        assert!(script.contains("response.status === 422"));
        assert!(script.contains("data.error === 'unsupported_redumper_build'"));
        assert!(script.contains("error.dumpLogFillMessage = data.message"));
        assert!(script.contains("warningMessage += ' ' + data.build_warning;"));
        assert!(script.contains("restoreDumpLogFillStatus();"));
        assert!(script.contains("initDumpLogFill();"));
        assert!(css.contains(".disc-edit .dump-log-fill-controls"));
    }

    #[test]
    fn ringcode_add_controls_follow_template_capability() {
        let template = include_str!("../../templates/disc_edit.html");
        let script = include_str!("../../static/js/disc_edit.js");

        assert!(
            template.contains("const CAN_ADD_RINGCODE_ENTRIES = {{ can_add_ringcode_entries }};")
        );
        assert!(template.contains("{% if !is_add_mode && can_add_ringcode_entries %}"));
        assert!(script.contains("function canAddRingcodeEntries()"));
        assert_eq!(
            script
                .matches("if (!canAddRingcodeEntries()) return;")
                .count(),
            2
        );
    }

    #[test]
    fn ringcode_review_highlights_follow_entries_across_structural_edits() {
        let script = include_str!("../../static/js/disc_edit.js").replace("\r\n", "\n");

        assert!(script.contains("var ringEntryHighlights = [];"));
        assert!(script.contains("ringEntryHighlights = ringEntries.map(function (_, idx)"));
        assert!(script.contains("var entryHighlight = ringEntryHighlights[ei] || null;"));
        assert!(!script.contains("RING_HIGHLIGHTS[ei]"));
        assert!(
            script.contains("ringEntries.splice(idx, 1);\n    ringEntryHighlights.splice(idx, 1);")
        );
        assert!(script.contains("ringEntryHighlights.push(highlight || null);"));
        assert!(script.contains("ringEntryHighlights = [ringEntryHighlights[keepIndex] || null];"));
        assert_eq!(script.matches("pushRingEntry(emptyEntry").count(), 3);
        assert!(script.contains(
            "entryHighlight && Array.isArray(entryHighlight.layers) && entryHighlight.layers[li]"
        ));
    }

    #[test]
    fn plain_users_may_modify_or_remove_existing_ringcodes() {
        let changes = serde_json::json!({
            "ring_codes": [
                {
                    "id": 10,
                    "comment": { "modify": { "old": "old", "new": "updated" } }
                },
                { "id": 20, "remove": true }
            ]
        });

        assert!(
            validate_edit_ringcode_additions(&changes, UserRole::User.can_edit_directly())
                .is_empty()
        );
    }

    #[test]
    fn only_plain_users_are_blocked_from_adding_ringcodes_on_edit() {
        let changes = serde_json::json!({
            "ring_codes": [{
                "comment": { "add": { "new": "new pressing" } }
            }]
        });

        assert_eq!(
            validate_edit_ringcode_additions(&changes, UserRole::User.can_edit_directly()),
            vec![NEW_RINGCODE_EDIT_ERROR.to_string()]
        );
        for role in [UserRole::UserPlus, UserRole::Moderator, UserRole::Admin] {
            assert!(
                validate_edit_ringcode_additions(&changes, role.can_edit_directly()).is_empty()
            );
        }
    }

    #[test]
    fn unknown_ringcode_id_is_treated_as_a_blocked_addition() {
        let detail = base_detail();
        let mut form = form_from_detail(&detail);
        let mut ring_codes: serde_json::Value =
            serde_json::from_str(form.ring_codes_json.as_deref().unwrap()).unwrap();
        ring_codes[0]["id"] = serde_json::json!(999);
        ring_codes[0]["comment"] = serde_json::json!("unknown ring");
        form.ring_codes_json = Some(ring_codes.to_string());

        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();
        let changes = build_sparse_edit_changes(&form, &detail, &media, &systems_with_edc(true));

        assert_eq!(
            validate_edit_ringcode_additions(&changes, UserRole::User.can_edit_directly()),
            vec![NEW_RINGCODE_EDIT_ERROR.to_string()]
        );
        assert!(changes["ring_codes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry.get("id").is_none()));
    }

    #[test]
    fn build_sparse_edit_changes_can_add_modify_and_remove_ring_codes() {
        let detail = base_detail();
        let mut form = form_from_detail(&detail);
        form.ring_codes_json = Some(
            serde_json::json!([
                {
                    "id": 10,
                    "offset_value": "",
                    "offset_extra_value": "",
                    "sample_start": "",
                    "comment": "updated ring",
                    "layers": [{
                        "mastering_code": "MASTER-A",
                        "mastering_sid": "SID-MASTER-A",
                        "toolstamps": "T1, T3",
                        "mould_sids": "",
                        "additional_moulds": ""
                    }]
                },
                {
                    "offset_value": "88",
                    "offset_extra_value": "",
                    "sample_start": "",
                    "comment": "new ring",
                    "layers": [{
                        "mastering_code": "MASTER-C",
                        "mastering_sid": "SID-C",
                        "toolstamps": "T5",
                        "mould_sids": "",
                        "additional_moulds": ""
                    }]
                }
            ])
            .to_string(),
        );

        let mut media = media_rows();
        media[0].rom_extension = "bin".to_string();
        let changes = build_sparse_edit_changes(&form, &detail, &media, &systems_with_edc(true));
        let rings = changes["ring_codes"].as_array().unwrap();

        let modified = rings
            .iter()
            .find(|entry| entry["id"].as_i64() == Some(10))
            .unwrap();
        assert_eq!(
            modified["comment"],
            serde_json::json!({ "modify": { "old": "old ring", "new": "updated ring" } })
        );
        assert_eq!(
            modified["layers"][0]["toolstamps"],
            serde_json::json!({ "modify": { "old": "T1", "new": "T1, T3" } })
        );

        let removed = rings
            .iter()
            .find(|entry| entry["id"].as_i64() == Some(20))
            .unwrap();
        assert_eq!(removed["remove"], true);

        let added = rings
            .iter()
            .find(|entry| entry.get("id").is_none())
            .unwrap();
        assert_eq!(
            added["offset_value"],
            serde_json::json!({ "add": { "new": "88" } })
        );
        assert_eq!(
            added["layers"][0]["mastering_code"],
            serde_json::json!({ "add": { "new": "MASTER-C" } })
        );
    }
}

fn format_hex_dump_edit(data: &[u8], base_addr: usize) -> String {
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

/// Submitted PVD bytes as typed, at their own address, in canonical hex dump form.
pub(crate) fn normalize_pvd_hex_dump(text: &str) -> String {
    let bytes = disc_service::parse_binary_hex_input(text)
        .expect("binary hex fields should be validated before normalization");
    let (layout, _) = disc_service::pvd_input_layout(text, &bytes);
    let base_addr = disc_service::hex_dump_first_offset(text).unwrap_or(layout.dump_offset);
    format_hex_dump_edit(&bytes, base_addr)
}

fn validate_pvd_input(text: &str) -> Result<(), String> {
    let bytes = disc_service::parse_binary_hex_input(text)?;
    if bytes.len() != disc_service::PVD_DISPLAY_SIZE {
        return Err(format!(
            "must be exactly {} bytes, got {} bytes",
            disc_service::PVD_DISPLAY_SIZE,
            bytes.len()
        ));
    }
    disc_service::parse_pvd_hex_dump(text).map(|_| ())
}

pub(crate) fn normalize_binary_hex_dump(text: &str) -> String {
    let bytes = disc_service::parse_binary_hex_input(text)
        .expect("binary hex fields should be validated before normalization");
    format_header_hex_dump(&bytes)
}

pub(crate) fn normalize_compact_hex(text: &str) -> String {
    let bytes = disc_service::parse_binary_hex_input(text)
        .expect("binary hex fields should be validated before normalization");
    format_compact_hex(&bytes)
}

fn normalize_pic_hex(text: &str) -> String {
    let bytes = disc_service::parse_binary_hex_input(text)
        .expect("PIC should be validated before normalization");
    let mut pic = bytes.as_slice();
    if let Some(layout) = crate::routes::disc_view::pic_di_layout(&bytes) {
        if let Some(block_count) = layout.block_count {
            let trimmed_length = 4 + block_count * layout.block_size;
            let trim_check_end = bytes.len().min(4 + 2048);
            if let Some(trailing) = bytes.get(trimmed_length..trim_check_end) {
                if trailing.iter().all(|byte| *byte == 0) {
                    pic = &bytes[..trimmed_length];
                }
            }
        }
    }
    format_compact_hex(pic)
}

pub(crate) fn format_compact_hex(data: &[u8]) -> String {
    disc_service::format_space_separated_hex(data)
}

pub(crate) fn format_pvd_hex_dump(data: &[u8]) -> String {
    format_pvd_hex_dump_with_layout(data, disc_service::pvd_layout(data))
}

fn format_pvd_hex_dump_with_layout(data: &[u8], layout: disc_service::PvdLayout) -> String {
    format_hex_dump_edit(&layout.display_bytes(data), layout.dump_offset)
}

pub(crate) fn format_header_hex_dump(data: &[u8]) -> String {
    format_hex_dump_edit(data, 0x0000)
}
