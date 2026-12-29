use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha1::Digest;
use unicode_normalization::UnicodeNormalization;

// --- Enums ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaType {
    code: String,
    name: String,
    layer_count: i32,
    pic: bool,
    dmi: bool,
    rom_extension: String,
    has_dummy_layer: bool,
    #[serde(default)]
    has_ss: bool,
    #[serde(default = "default_dmi_length")]
    dmi_length: i32,
    #[serde(default)]
    dmi_trailer: Option<Vec<u8>>,
}

pub const FULL_DMI_LENGTH: i32 = 0x804;

fn default_dmi_length() -> i32 {
    FULL_DMI_LENGTH
}

impl MediaType {
    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_cd(&self) -> bool {
        is_cd_rom_extension(&self.rom_extension)
    }

    pub fn has_pic(&self) -> bool {
        self.pic
    }

    pub fn has_dmi(&self) -> bool {
        self.dmi
    }

    pub fn has_ss(&self) -> bool {
        self.has_ss
    }

    pub fn dmi_length(&self) -> usize {
        self.dmi_length.max(0) as usize
    }

    pub fn dmi_is_padded(&self) -> bool {
        self.dmi_length < FULL_DMI_LENGTH
    }

    pub fn dmi_is_complete(&self) -> bool {
        !self.dmi_is_padded() || self.dmi_length().saturating_sub(4) + self.dmi_trailer().len() == 2048
    }

    pub fn dmi_trailer(&self) -> &[u8] {
        self.dmi_trailer.as_deref().unwrap_or_default()
    }

    pub fn rom_extension(&self) -> &str {
        &self.rom_extension
    }

    pub fn max_layers(&self) -> u32 {
        self.layer_count as u32
    }
}

pub fn is_cd_rom_extension(rom_extension: &str) -> bool {
    rom_extension.eq_ignore_ascii_case("bin")
}

impl std::fmt::Display for MediaType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name)
    }
}

impl sqlx::Type<sqlx::Postgres> for MediaType {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <String as sqlx::Type<sqlx::Postgres>>::type_info()
    }

    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <String as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Postgres> for MediaType {
    fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        let code = <String as sqlx::Decode<sqlx::Postgres>>::decode(value)?;
        Ok(Self {
            code: code.trim().to_string(),
            name: String::new(),
            layer_count: 1,
            pic: false,
            dmi: false,
            rom_extension: String::new(),
            has_dummy_layer: false,
            has_ss: false,
            dmi_length: FULL_DMI_LENGTH,
            dmi_trailer: None,
        })
    }
}

impl<'q> sqlx::Encode<'q, sqlx::Postgres> for MediaType {
    fn encode_by_ref(
        &self,
        buf: &mut sqlx::postgres::PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <&str as sqlx::Encode<sqlx::Postgres>>::encode(&self.code, buf)
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MediaTypeRow {
    pub code: String,
    pub name: String,
    pub layer_count: i32,
    pub pic: bool,
    pub dmi: bool,
    pub rom_extension: String,
    pub has_dummy_layer: bool,
    pub has_ss: bool,
    pub dmi_length: i32,
    pub dmi_trailer: Option<Vec<u8>>,
}

impl From<MediaTypeRow> for MediaType {
    fn from(row: MediaTypeRow) -> Self {
        Self {
            code: row.code,
            name: row.name,
            layer_count: row.layer_count,
            pic: row.pic,
            dmi: row.dmi,
            rom_extension: row.rom_extension,
            has_dummy_layer: row.has_dummy_layer,
            has_ss: row.has_ss,
            dmi_length: row.dmi_length,
            dmi_trailer: row.dmi_trailer,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[repr(i32)]
pub enum Category {
    Games = 1,
    Demos = 2,
    Coverdiscs = 3,
    #[serde(rename = "Bonus Discs")]
    BonusDiscs = 4,
    Applications = 5,
    Multimedia = 6,
    #[serde(rename = "Add-Ons")]
    AddOns = 7,
    Educational = 8,
    Preproduction = 9,
    Video = 10,
    Audio = 11,
}

impl std::fmt::Display for Category {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BonusDiscs => write!(f, "Bonus Discs"),
            Self::AddOns => write!(f, "Add-Ons"),
            other => write!(f, "{:?}", other),
        }
    }
}

impl Category {
    pub const ALL: &[Category] = &[
        Self::Games,
        Self::Demos,
        Self::Coverdiscs,
        Self::BonusDiscs,
        Self::Applications,
        Self::Multimedia,
        Self::AddOns,
        Self::Educational,
        Self::Preproduction,
        Self::Video,
        Self::Audio,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "disc_status_enum", rename_all = "PascalCase")]
pub enum DiscStatus {
    Disabled,
    Questionable,
    Unverified,
    Verified,
}

impl DiscStatus {
    pub fn css_class(&self) -> &'static str {
        match self {
            Self::Disabled => "bad",
            Self::Questionable => "questionable",
            Self::Unverified => "unverified",
            Self::Verified => "verified",
        }
    }

    pub fn emoji(&self) -> &'static str {
        match self {
            Self::Disabled => "🔴",
            Self::Questionable => "🟡",
            Self::Unverified => "🔵",
            Self::Verified => "🟢",
        }
    }
}

impl std::fmt::Display for DiscStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type,
)]
#[sqlx(type_name = "user_role_enum")]
pub enum UserRole {
    User,
    #[sqlx(rename = "User+")]
    #[serde(rename = "User+")]
    UserPlus,
    Moderator,
    Admin,
}

impl UserRole {
    pub fn can_edit_directly(&self) -> bool {
        *self >= Self::UserPlus
    }

    pub fn can_moderate(&self) -> bool {
        *self >= Self::Moderator
    }

    pub fn can_admin(&self) -> bool {
        *self >= Self::Admin
    }

    pub fn can_submit(&self) -> bool {
        *self >= Self::User
    }

    pub fn can_edit_wiki(&self) -> bool {
        *self >= Self::UserPlus
    }

    pub fn can_view_disabled_discs(&self) -> bool {
        *self >= Self::UserPlus
    }
}

impl std::fmt::Display for UserRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User => write!(f, "User"),
            Self::UserPlus => write!(f, "User+"),
            Self::Moderator => write!(f, "Moderator"),
            Self::Admin => write!(f, "Admin"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "submission_type_enum")]
pub enum SubmissionType {
    Disc,
    Edit,
}

impl std::fmt::Display for SubmissionType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disc => write!(f, "Disc"),
            Self::Edit => write!(f, "Edit"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmissionDisplayKind {
    Edit,
    Disc,
    NewDisc,
    Verification,
}

impl SubmissionDisplayKind {
    pub fn from_parts(
        submission_type: SubmissionType,
        status: SubmissionStatus,
        has_target_disc: bool,
    ) -> Self {
        match submission_type {
            SubmissionType::Edit => Self::Edit,
            SubmissionType::Disc if status.is_public_history() => Self::Disc,
            SubmissionType::Disc if has_target_disc => Self::Verification,
            SubmissionType::Disc => Self::NewDisc,
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "Edit" => Some(Self::Edit),
            "Disc" => Some(Self::Disc),
            "New Disc" => Some(Self::NewDisc),
            "Verification" => Some(Self::Verification),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Edit => "Edit",
            Self::Disc => "Disc",
            Self::NewDisc => "New Disc",
            Self::Verification => "Verification",
        }
    }
}

impl std::fmt::Display for SubmissionDisplayKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "submission_status_enum", rename_all = "PascalCase")]
pub enum SubmissionStatus {
    Pending,
    Draft,
    Approved,
    Rejected,
    Legacy,
}

impl SubmissionStatus {
    pub fn is_unprocessed(self) -> bool {
        matches!(self, Self::Pending | Self::Draft)
    }

    pub fn is_public_history(self) -> bool {
        matches!(self, Self::Approved | Self::Legacy)
    }

    pub fn css_class(&self) -> &'static str {
        match self {
            Self::Pending => "status-pending",
            Self::Draft => "status-draft",
            Self::Approved => "status-approved",
            Self::Rejected => "status-rejected",
            Self::Legacy => "status-legacy",
        }
    }
}

impl std::fmt::Display for SubmissionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

// --- Row structs ---

/// Platform row from `systems` (`code` is the PK, VARCHAR(16)).
///
/// Display naming is derived from `type` / `manufacturer` / `name` via
/// [`build_system_name`] and [`build_dat_system_name`]; do not concatenate
/// these fields by hand at call sites.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct System {
    pub code: String,
    #[sqlx(rename = "type")]
    pub system_type: String,
    pub manufacturer: String,
    pub name: String,
    pub short_name: String,
    pub media_types: Vec<String>,
    pub has_extras: bool,
    pub has_exe_date: bool,
    pub has_main_exe: bool,
    pub has_sbi: bool,
    pub has_pvd: bool,
    pub has_edc: bool,
    pub has_error_count: bool,
    pub has_universal_hash: bool,
    pub has_title_foreign: bool,
    pub has_disc_title: bool,
    pub has_disc_title_foreign: bool,
    pub has_disc_number: bool,
    pub has_serial: bool,
    pub has_barcode: bool,
    pub has_version: bool,
    pub has_edition: bool,
    pub has_protection: bool,
    pub has_sector_ranges: bool,
    pub has_header: bool,
    pub has_bca: bool,
    pub has_dmi: bool,
    pub has_sample_start: bool,
    pub has_offset_extra: bool,
    pub has_primary_dmi: bool,
    pub has_internal_serial: bool,
    pub has_volume_label: bool,
    pub has_dec_iso: bool,
    pub archives_dirty: bool,
    #[sqlx(skip)]
    pub dmi_lengths: std::collections::HashMap<String, i32>,
}

impl System {
    pub fn exe_date_label(&self) -> &'static str {
        if self.has_main_exe {
            "EXE Date"
        } else {
            "Latest File Date"
        }
    }

    pub fn supports_media_type(&self, media_type: &MediaType) -> bool {
        self.media_types
            .iter()
            .any(|code| code.eq_ignore_ascii_case(media_type.code()))
    }

    pub fn has_cue_for_media_type(&self, media_type: &MediaType) -> bool {
        media_type.is_cd() && self.supports_media_type(media_type)
    }

    pub fn has_sbi_for_media_type(&self, media_type: &MediaType) -> bool {
        self.has_sbi && media_type.is_cd() && self.supports_media_type(media_type)
    }

    pub fn has_error_count_for_media_type(&self, media_type: &MediaType) -> bool {
        self.has_error_count && media_type.is_cd() && self.supports_media_type(media_type)
    }

    pub fn dmi_length_for_media_code(&self, media_code: &str) -> usize {
        self.dmi_lengths
            .get(media_code)
            .copied()
            .unwrap_or(FULL_DMI_LENGTH)
            .max(0) as usize
    }

    pub fn dmi_download_for_media_type(&self, media_type: &MediaType) -> bool {
        self.has_dmi && media_type.dmi && media_type.dmi_is_complete()
    }
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct Region {
    pub code: String,
    pub name: String,
    pub flag_code: String,
    pub sort_order: i32,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct Language {
    pub code: String,
    pub name: String,
    pub flag_code: String,
    pub sort_order: i32,
    #[serde(skip)]
    pub base_code: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct User {
    pub id: i32,
    pub username: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Session {
    pub id: String,
    pub user_id: Option<i32>,
    pub role: Option<UserRole>,
    pub csrf_token: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_active_at: DateTime<Utc>,
    pub oidc_validated_at: DateTime<Utc>,
    pub oidc_revalidation_attempted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Disc {
    pub id: i32,
    pub system_code: String,
    #[sqlx(rename = "media_type_code")]
    pub media_type: MediaType,
    pub title: String,
    pub title_foreign: Option<String>,
    pub title_alternative: Option<String>,
    pub disc_title: Option<String>,
    pub disc_title_foreign: Option<String>,
    pub disc_number: Option<String>,
    pub serial: Vec<String>,
    #[sqlx(rename = "category_id")]
    pub category: Category,
    pub version: Option<String>,
    pub edition: Vec<String>,
    pub edition_foreign: Vec<String>,
    pub barcode: Vec<String>,
    pub comments: Option<String>,
    pub contents: Option<String>,
    pub filename_suffix: Option<String>,
    pub error_count: Option<i32>,
    pub exe_date: Option<String>,
    pub internal_serial: Option<String>,
    pub volume_label: Option<String>,
    pub edc: bool,
    pub layerbreaks: Option<Vec<i32>>,
    pub protection: Option<String>,
    pub sbi: Option<String>,
    pub universal_hash: Option<Vec<u8>>,
    pub cue: Option<String>,
    pub pvd: Option<Vec<u8>>,
    pub pic: Option<Vec<u8>>,
    pub header: Option<Vec<u8>>,
    pub bca: Option<Vec<u8>>,
    pub dmi: Option<Vec<u8>>,
    pub dmi_no_primary: bool,
    pub status: DiscStatus,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DiscRingCodeEntry {
    pub id: i32,
    pub disc_id: i32,
    pub offset_value: Option<i32>,
    pub offset_extra_value: Option<i32>,
    pub sample_data_start: Option<i32>,
    pub comment: Option<String>,
    pub cue_variant: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DiscRingCodeLayer {
    pub id: i32,
    pub entry_id: i32,
    pub layer: i32,
    pub mastering_code: Option<String>,
    pub mastering_sid: Option<String>,
    pub mould_sids: String,
    pub toolstamps: String,
    pub additional_moulds: String,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct File {
    pub id: i32,
    pub disc_id: i32,
    pub track_number: Option<String>,
    pub size: i64,
    pub crc32: String,
    pub md5: String,
    pub sha1: String,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct DiscExtra {
    pub file_type: String,
    pub size: i64,
    pub crc32: String,
    pub md5: String,
    pub sha1: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DiscSubmission {
    pub id: i32,
    pub submission_type: SubmissionType,
    pub submitter_id: i32,
    pub submission_comment: Option<String>,
    pub target_disc_id: Option<i32>,
    pub changes_original: Option<serde_json::Value>,
    pub changes: serde_json::Value,
    pub dump_log: Option<String>,
    pub extra_upload_url: Option<String>,
    pub submission_token: Option<String>,
    pub submission_fingerprint: Option<String>,
    pub submission_revision: i64,
    pub status: SubmissionStatus,
    pub reviewer_id: Option<i32>,
    pub review_comment: Option<String>,
    pub created_at: DateTime<Utc>,
    pub reviewed_at: Option<DateTime<Utc>>,
}

impl DiscSubmission {
    pub fn display_kind(&self) -> SubmissionDisplayKind {
        SubmissionDisplayKind::from_parts(
            self.submission_type,
            self.status,
            self.target_disc_id.is_some(),
        )
    }
}

// --- Composite/view structs for rendering ---

#[derive(Debug, Clone)]
pub struct DiscListRow {
    pub id: i32,
    pub title: String,
    pub system_code: String,
    pub system_full: String,
    pub media_type: MediaType,
    pub version: Option<String>,
    pub edition: Vec<String>,
    pub status: DiscStatus,
    pub dumper_count: i64,
    pub region_flags: Vec<FlagInfo>,
    pub language_flags: Vec<FlagInfo>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct FlagInfo {
    pub code: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct DiscDetail {
    pub disc: Disc,
    pub system: System,
    pub regions: Vec<Region>,
    pub languages: Vec<Language>,
    pub tags: Vec<String>,
    pub ring_entries: Vec<RingEntryView>,
    pub files: Vec<File>,
    pub extras: Vec<DiscExtra>,
    pub dumpers: Vec<DumperInfo>,
    pub disc_submission_count: i64,
    pub sector_ranges: Vec<ProtectionRange>,
    pub bca_mastering: Vec<Vec<u8>>,
    pub added_at: Option<DateTime<Utc>>,
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ProtectionRange {
    pub range_start: i32,
    pub range_end: i32,
}

#[derive(Debug, Clone)]
pub struct RingEntryView {
    pub id: i32,
    pub offset_value: Option<i32>,
    pub offset_extra_value: Option<i32>,
    pub sample_data_start: Option<i32>,
    pub comment: Option<String>,
    pub cue_variant: Option<String>,
    pub layers: Vec<DiscRingCodeLayer>,
}

#[derive(Debug, Clone)]
pub struct DumperInfo {
    pub user_id: i32,
    pub username: String,
}

pub fn format_display_title(
    title: &str,
    disc_number: Option<&str>,
    disc_title: Option<&str>,
    filename_suffix: Option<&str>,
) -> String {
    let mut result = title.to_string();
    if let Some(n) = disc_number {
        if !n.is_empty() {
            result.push_str(&format!(" (Disc {n})"));
        }
    }
    if let Some(d) = disc_title {
        if !d.is_empty() {
            result.push_str(&format!(" ({d})"));
        }
    }
    if let Some(s) = filename_suffix {
        if !s.is_empty() {
            result.push_str(&format!(" ({s})"));
        }
    }
    result
}

pub fn sanitize_filename(s: &str) -> String {
    const ASCII_REPLACEMENTS: &[(&str, &str)] = &[
        ("²", "^2"),
        ("³", "^3"),
        ("α", "Alpha"),
        ("Δ", "Delta"),
        ("μ", "Mu"),
        ("¡", ""),
        ("¿", ""),
        ("°", ""),
        ("«", ""),
        ("»", ""), // treat guillemets same as double quotation marks
    ];
    // Longer multi-char replacements first (order matters before single-char fallbacks).
    const FILESYSTEM_REPLACEMENTS: &[(&str, &str)] = &[
        (" : ", " - "),
        (": ", " - "),
        (" / ", " & "),
        (":", "-"),
        ("/", "-"),
        ("\\", "-"),
        ("<", "_"),
        (">", "_"),
        ("\"", ""),
        ("*", "-"),
        (" ?", ""),
        ("?", ""),
        ("|", "+"),
    ];
    const STYLE_REPLACEMENTS: &[(&str, &str)] = &[];

    let mut result: String = s.nfc().collect();
    for &(from, to) in ASCII_REPLACEMENTS {
        result = result.replace(from, to);
    }
    result = transliterate_non_ascii(&result);
    for replacements in [FILESYSTEM_REPLACEMENTS, STYLE_REPLACEMENTS] {
        for &(from, to) in replacements {
            result = result.replace(from, to);
        }
    }
    result.retain(|c| matches!(c as u32, 0x20..=0x7E));
    result.trim_start().to_string()
}

fn transliterate_non_ascii(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii() {
            result.push(ch);
            continue;
        }
        let replacement = any_ascii::any_ascii_char(ch);
        if replacement.is_empty() {
            result.push('-');
        } else {
            result.push_str(replacement);
        }
    }
    result
}

/// Join non-empty parts with `separator`, dropping empties so we never end up
/// with leading/trailing/duplicated separators.
fn join_non_empty(parts: &[&str], separator: &str) -> String {
    parts
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// Canonical user-facing system name: `"{manufacturer} {name}"`, with empty
/// parts omitted (no leading or duplicate spaces).
pub fn build_system_name(manufacturer: &str, name: &str) -> String {
    join_non_empty(&[manufacturer, name], " ")
}

/// Canonical DAT/archive system name: `"{type} - {manufacturer} - {name}"`,
/// with empty parts (and their dashes) omitted, then run through the shared
/// filename sanitizer so it is safe to embed in zip/dat filenames.
pub fn build_dat_system_name(system_type: &str, manufacturer: &str, name: &str) -> String {
    let joined = join_non_empty(&[system_type, manufacturer, name], " - ");
    sanitize_filename(&joined)
}

impl System {
    /// Full human-readable system name (manufacturer + product name).
    pub fn system_name(&self) -> String {
        build_system_name(&self.manufacturer, &self.name)
    }

    /// Filename-safe system name used for DAT/archive zips and DAT XML.
    pub fn dat_system_name(&self) -> String {
        build_dat_system_name(&self.system_type, &self.manufacturer, &self.name)
    }

    /// Compact UI label: `short_name` if set, otherwise the system code.
    pub fn short_display(&self) -> String {
        if self.short_name.is_empty() {
            self.code.clone()
        } else {
            self.short_name.clone()
        }
    }
}

/// Compact UI label given a system's `short_name` and `code` columns.
/// Mirrors [`System::short_display`] for callers that only have the two
/// strings (e.g. raw query rows).
pub fn short_system_display(short_name: &str, code: &str) -> String {
    if short_name.is_empty() {
        code.to_string()
    } else {
        short_name.to_string()
    }
}

pub fn build_rom_base_name(
    title: &str,
    region_names: &[String],
    language_codes: &[String],
    disc_number: Option<&str>,
    disc_title: Option<&str>,
    filename_suffix: Option<&str>,
) -> String {
    build_rom_base_name_inner(title, region_names, language_codes, disc_number, disc_title, filename_suffix, true)
}

pub fn build_rom_base_description(
    title: &str,
    region_names: &[String],
    language_codes: &[String],
    disc_number: Option<&str>,
    disc_title: Option<&str>,
    filename_suffix: Option<&str>,
) -> String {
    build_rom_base_name_inner(title, region_names, language_codes, disc_number, disc_title, filename_suffix, false)
}

fn build_rom_base_name_inner(
    title: &str,
    region_names: &[String],
    language_codes: &[String],
    disc_number: Option<&str>,
    disc_title: Option<&str>,
    filename_suffix: Option<&str>,
    sanitize: bool,
) -> String {
    let clean_string = |s: &str| -> Option<String> {
        if sanitize {
            sanitize_filename_component(s)
        } else {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        }
    };

    let mut name = if sanitize { sanitize_filename(title) } else { title.to_string() };
    let regions: Vec<String> = region_names
        .iter()
        .filter_map(|r| clean_string(r))
        .collect();
    if !regions.is_empty() {
        push_parenthetical(&mut name, &regions.join(", "));
    }
    let languages: Vec<String> = language_codes
        .iter()
        .filter_map(|c| clean_string(c))
        .map(|c| {
            let mut chars = c.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase().collect::<String>(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    if languages.len() > 1 {
        push_parenthetical(&mut name, &languages.join(","));
    }
    if let Some(n) = disc_number.and_then(|s| clean_string(s)) {
        push_parenthetical(&mut name, &format!("Disc {n}"));
    }
    if let Some(d) = disc_title.and_then(|s| clean_string(s)) {
        push_parenthetical(&mut name, &d);
    }
    if let Some(s) = filename_suffix.and_then(|s| clean_string(s)) {
        push_parenthetical(&mut name, &s);
    }
    name
}

fn sanitize_filename_component(s: &str) -> Option<String> {
    let sanitized = sanitize_filename(s);
    if sanitized.is_empty() {
        None
    } else {
        Some(sanitized)
    }
}

fn push_parenthetical(name: &mut String, value: &str) {
    if name.is_empty() {
        name.push_str(&format!("({value})"));
    } else {
        name.push_str(&format!(" ({value})"));
    }
}

pub fn build_rom_name(
    base_name: &str,
    track_number: Option<&str>,
    total_tracks: usize,
    extension: &str,
) -> String {
    let mut name = base_name.to_string();
    if total_tracks > 1 {
        if let Some(t) = track_number {
            let n: u32 = t.parse().unwrap_or(0);
            if total_tracks >= 10 {
                name.push_str(&format!(" (Track {n:02})"));
            } else {
                name.push_str(&format!(" (Track {n})"));
            }
        }
    }
    name.push('.');
    name.push_str(extension);
    name
}

pub fn build_simple_track_name(
    track_number: Option<&str>,
    total_tracks: usize,
    extension: &str,
) -> String {
    let mut name = String::from("Track");
    if total_tracks > 1 {
        if let Some(t) = track_number {
            let n: u32 = t.parse().unwrap_or(0);
            if total_tracks >= 10 {
                name.push_str(&format!(" {n:02}"));
            } else {
                name.push_str(&format!(" {n}"));
            }
        }
    }
    name.push('.');
    name.push_str(extension);
    name
}

/// Returns true for `REM LEAD-OUT|LEAD-IN|PREGAP|POSTGAP` lines (case-insensitive,
/// whitespace-delimited) which carry no information beyond the multi-session
/// structure itself and are therefore dropped during cue canonicalization.
fn is_strippable_rem(trimmed: &str) -> bool {
    let upper = trimmed.to_ascii_uppercase();
    let rest = match upper.strip_prefix("REM ") {
        Some(r) => r.trim_start(),
        None => return false,
    };
    let tag = rest.split_whitespace().next().unwrap_or("");
    matches!(tag, "LEAD-OUT" | "LEAD-IN" | "PREGAP" | "POSTGAP")
}

fn ensure_single_trailing_newline(mut s: String) -> String {
    while s.ends_with('\n') || s.ends_with('\r') {
        s.pop();
    }
    s.push('\n');
    s
}

pub fn simplify_cue(raw_cue: &str, extension: &str) -> String {
    let normalized = raw_cue.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let total_tracks = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("TRACK "))
        .count();

    let mut result = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if is_strippable_rem(trimmed) {
            i += 1;
            continue;
        }
        if trimmed.starts_with("FILE ") {
            let track_num = lines[i + 1..].iter().find_map(|l| {
                let lt = l.trim_start();
                if lt.starts_with("TRACK ") {
                    lt.split_whitespace()
                        .nth(1)
                        .map(|n| n.trim_start_matches('0'))
                        .map(|n| if n.is_empty() { "0" } else { n })
                } else {
                    None
                }
            });
            let simple_name = build_simple_track_name(track_num, total_tracks, extension);
            let file_type = trimmed.rsplit_once(' ').map(|(_, t)| t).unwrap_or("BINARY");
            result.push(format!("FILE \"{simple_name}\" {file_type}"));
        } else if trimmed.starts_with("ISRC ") {
            let mut line = lines[i].to_string();
            let start = line.len() - trimmed.len() + 5;
            if let Some(prefix) = line.get_mut(start..start + 5) {
                prefix.make_ascii_uppercase();
            }
            result.push(line);
        } else {
            result.push(lines[i].to_string());
        }
        i += 1;
    }
    ensure_single_trailing_newline(result.join("\n"))
}

pub fn simplify_files_xml(raw: &str, extension: &str) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let total_tracks = lines
        .iter()
        .filter(|l| l.trim().starts_with("<rom "))
        .count();

    lines
        .iter()
        .map(|line| {
            let trimmed = line.trim();
            if !trimmed.starts_with("<rom ") {
                return (*line).to_string();
            }
            let name = extract_rom_name_attr(trimmed);
            let track_num = name.as_deref().and_then(extract_track_from_filename);
            let track_str = track_num
                .as_deref()
                .map(|n| n.trim_start_matches('0'))
                .map(|n| if n.is_empty() { "0" } else { n });
            let simple_name = build_simple_track_name(track_str, total_tracks, extension);
            match name {
                Some(ref old_name) => trimmed.replacen(
                    &format!("name=\"{old_name}\""),
                    &format!("name=\"{simple_name}\""),
                    1,
                ),
                None => trimmed.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn extract_rom_name_attr(line: &str) -> Option<String> {
    let needle = "name=\"";
    let start = line.find(needle)? + needle.len();
    let end = line[start..].find('"')? + start;
    Some(line[start..end].to_string())
}

pub(crate) fn extract_track_from_filename(filename: &str) -> Option<String> {
    let lower = filename.to_lowercase();
    if lower.ends_with(".iso") {
        return Some("0".to_string());
    }
    if lower.starts_with("track.") {
        return Some("1".to_string());
    }
    if let Some(pos) = lower.rfind("track ") {
        let rest = &lower[pos + 6..];
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !num.is_empty() {
            return Some(num);
        }
    }
    None
}

pub fn finalize_cue(raw_cue: &str, base_name: &str, extension: &str) -> String {
    let lines: Vec<&str> = raw_cue.lines().collect();
    let total_tracks = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("TRACK "))
        .count();

    let mut result = Vec::with_capacity(lines.len());
    let mut seen_file = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if is_strippable_rem(line) {
            i += 1;
            continue;
        }
        if line.starts_with("FILE ") {
            // Find the next TRACK line to get the track number
            let track_num = lines[i + 1..].iter().find_map(|l| {
                let lt = l.trim_start();
                if lt.starts_with("TRACK ") {
                    lt.split_whitespace()
                        .nth(1)
                        .map(|n| n.trim_start_matches('0'))
                        .map(|n| if n.is_empty() { "0" } else { n })
                } else {
                    None
                }
            });
            let rom_name = build_rom_name(base_name, track_num, total_tracks, extension);
            let file_type = line.rsplit_once(' ').map(|(_, t)| t).unwrap_or("BINARY");
            result.push(format!("FILE \"{rom_name}\" {file_type}"));
            seen_file = true;
        } else {
            let indent = if line.starts_with("TRACK ") {
                "  "
            } else if !seen_file {
                ""
            } else if ["INDEX ", "FLAGS ", "ISRC ", "TITLE ", "PERFORMER ", "SONGWRITER "]
                .iter()
                .any(|prefix| line.starts_with(prefix))
            {
                "    "
            } else {
                ""
            };
            result.push(format!("{indent}{line}"));
        }
        i += 1;
    }
    ensure_single_trailing_newline(result.join("\n"))
}

pub fn parse_qdata_bytes(qdata: &str) -> Vec<u8> {
    let cleaned: String = qdata.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..cleaned.len() / 2)
        .filter_map(|i| u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

pub fn build_sbi_binary(sbi_text: &str) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(b"SBI\0");
    for line in sbi_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let msf_str = match line.strip_prefix("MSF: ") {
            Some(s) => s.split_whitespace().next().unwrap_or(""),
            None => continue,
        };
        let msf_parts: Vec<&str> = msf_str.split(':').collect();
        if msf_parts.len() != 3 {
            continue;
        }
        let msf_bytes: Vec<u8> = msf_parts
            .iter()
            .filter_map(|p| u8::from_str_radix(p, 16).ok())
            .collect();
        if msf_bytes.len() != 3 {
            continue;
        }
        let qdata_str = match line.find("Q-Data: ") {
            Some(i) => &line[i + 8..],
            None => continue,
        };
        let qdata = parse_qdata_bytes(qdata_str);
        if qdata.len() < 10 {
            continue;
        }
        buf.extend_from_slice(&msf_bytes);
        buf.push(0x01);
        buf.extend_from_slice(&qdata[..10]);
    }
    buf
}

pub fn build_lsd_binary(sbi_text: &str) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    for line in sbi_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let msf_str = match line.strip_prefix("MSF: ") {
            Some(s) => s.split_whitespace().next().unwrap_or(""),
            None => continue,
        };
        let msf_parts: Vec<&str> = msf_str.split(':').collect();
        if msf_parts.len() != 3 {
            continue;
        }
        let msf_bytes: Vec<u8> = msf_parts
            .iter()
            .filter_map(|p| u8::from_str_radix(p, 16).ok())
            .collect();
        if msf_bytes.len() != 3 {
            continue;
        }
        let qdata_str = match line.find("Q-Data: ") {
            Some(i) => &line[i + 8..],
            None => continue,
        };
        let qdata = parse_qdata_bytes(qdata_str);
        if qdata.len() < 12 {
            continue;
        }
        buf.extend_from_slice(&msf_bytes);
        buf.extend_from_slice(&qdata[..12]);
    }
    buf
}

pub fn html_escape(s: &str) -> String {
    let filtered: String = s
        .chars()
        .filter(|&c| matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}'))
        .collect();
    filtered.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn compute_file_hashes(data: &[u8]) -> (i64, String, String, String) {
    let size = data.len() as i64;

    let crc = crc32fast::hash(data);
    let crc32_hex = format!("{crc:08x}");

    let md5_hex = format!("{:x}", <md5::Md5 as Digest>::digest(data));
    let sha1_hex = format!("{:x}", <sha1::Sha1 as Digest>::digest(data));

    (size, crc32_hex, md5_hex, sha1_hex)
}

#[derive(Debug, Clone)]
pub struct SubmissionListRow {
    pub id: i32,
    pub submission_type: SubmissionType,
    pub display_kind: SubmissionDisplayKind,
    pub title: String,
    pub system_code: String,
    pub system_display: String,
    pub submitter: String,
    pub submitter_id: i32,
    pub reviewer: Option<String>,
    pub reviewer_id: Option<i32>,
    pub status: SubmissionStatus,
    pub target_disc_id: Option<i32>,
    pub date_at: DateTime<Utc>,
    pub region_flags: Vec<FlagInfo>,
    pub submission_comment: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media_type(code: &str, rom_extension: &str) -> MediaType {
        MediaType {
            code: code.to_string(),
            name: code.to_string(),
            layer_count: 1,
            pic: false,
            dmi: false,
            rom_extension: rom_extension.to_string(),
            has_dummy_layer: false,
            has_ss: false,
            dmi_length: FULL_DMI_LENGTH,
            dmi_trailer: None,
        }
    }

    fn system_with_media(media_types: &[&str]) -> System {
        System {
            code: "SYS".to_string(),
            system_type: "Console".to_string(),
            manufacturer: "Example".to_string(),
            name: "System".to_string(),
            short_name: String::new(),
            media_types: media_types.iter().map(|code| code.to_string()).collect(),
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
            dmi_lengths: Default::default(),
            archives_dirty: false,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn submission_display_kind_uses_status_and_target_presence() {
        for status in [
            SubmissionStatus::Pending,
            SubmissionStatus::Draft,
            SubmissionStatus::Approved,
            SubmissionStatus::Rejected,
            SubmissionStatus::Legacy,
        ] {
            for has_target_disc in [false, true] {
                let expected_disc_kind = if status.is_public_history() {
                    SubmissionDisplayKind::Disc
                } else {
                    if has_target_disc {
                        SubmissionDisplayKind::Verification
                    } else {
                        SubmissionDisplayKind::NewDisc
                    }
                };
                assert_eq!(
                    SubmissionDisplayKind::from_parts(
                        SubmissionType::Disc,
                        status,
                        has_target_disc,
                    ),
                    expected_disc_kind
                );
                assert_eq!(
                    SubmissionDisplayKind::from_parts(
                        SubmissionType::Edit,
                        status,
                        has_target_disc,
                    ),
                    SubmissionDisplayKind::Edit
                );
            }
        }
    }

    #[test]
    fn submission_display_kind_labels_round_trip() {
        for kind in [
            SubmissionDisplayKind::Edit,
            SubmissionDisplayKind::Disc,
            SubmissionDisplayKind::NewDisc,
            SubmissionDisplayKind::Verification,
        ] {
            assert_eq!(SubmissionDisplayKind::from_label(kind.label()), Some(kind));
        }
        assert_eq!(SubmissionDisplayKind::from_label("Unknown"), None);
    }

    #[test]
    fn disabled_disc_visibility_starts_at_user_plus() {
        assert!(!UserRole::User.can_view_disabled_discs());
        assert!(UserRole::UserPlus.can_view_disabled_discs());
        assert!(UserRole::Moderator.can_view_disabled_discs());
        assert!(UserRole::Admin.can_view_disabled_discs());
    }

    #[test]
    fn cue_capability_follows_bin_rom_extension_and_system_media() {
        let sys = system_with_media(&["cd", "gdrom", "dvd5"]);

        assert!(sys.has_cue_for_media_type(&media_type("cd", "bin")));
        assert!(sys.has_cue_for_media_type(&media_type("gdrom", "BIN")));
        assert!(!sys.has_cue_for_media_type(&media_type("dvd5", "iso")));
        assert!(!sys.has_cue_for_media_type(&media_type("other", "bin")));
    }

    #[test]
    fn error_count_capability_requires_flag_bin_media_and_system_media() {
        let mut sys = system_with_media(&["cd", "dvd5"]);
        let cd = media_type("cd", "bin");

        assert!(!sys.has_error_count_for_media_type(&cd));

        sys.has_error_count = true;
        assert!(sys.has_error_count_for_media_type(&cd));
        assert!(!sys.has_error_count_for_media_type(&media_type("dvd5", "iso")));
        assert!(!sys.has_error_count_for_media_type(&media_type("other", "bin")));
    }

    #[test]
    fn simplify_cue_outputs_lf_for_crlf_input() {
        let cue = "FILE \"Game.bin\" BINARY\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n";
        let simplified = simplify_cue(cue, "bin");

        assert_eq!(
            simplified,
            "FILE \"Track.bin\" BINARY\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n"
        );
        assert!(!simplified.contains('\r'));
    }

    #[test]
    fn simplify_cue_strips_lead_and_pregap_rems_keeps_others() {
        let cue = "REM SESSION 01\n\
FILE \"Track 01.bin\" BINARY\n\
  TRACK 01 AUDIO\n\
    INDEX 01 00:00:00\n\
REM LEAD-OUT 02:00:00\n\
REM SESSION 02\n\
  rem lead-in 01:00:00\n\
REM PREGAP 00:02:00\n\
FILE \"Track 02.bin\" BINARY\n\
  TRACK 02 AUDIO\n\
    INDEX 01 00:00:00\n";
        let simplified = simplify_cue(cue, "bin");

        let expected = "REM SESSION 01\n\
FILE \"Track 1.bin\" BINARY\n\
  TRACK 01 AUDIO\n\
    INDEX 01 00:00:00\n\
REM SESSION 02\n\
FILE \"Track 2.bin\" BINARY\n\
  TRACK 02 AUDIO\n\
    INDEX 01 00:00:00\n";
        assert_eq!(simplified, expected);
        assert!(!simplified.contains("LEAD-OUT"));
        assert!(!simplified.contains("LEAD-IN"));
        assert!(!simplified.to_uppercase().contains("PREGAP"));
        assert!(simplified.contains("REM SESSION 01"));
        assert!(simplified.contains("REM SESSION 02"));
    }

    #[test]
    fn simplify_cue_ends_with_single_newline() {
        let no_trailing = "FILE \"Game.bin\" BINARY\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00";
        let many_trailing =
            "FILE \"Game.bin\" BINARY\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n\n\n";

        for input in [no_trailing, many_trailing] {
            let out = simplify_cue(input, "bin");
            assert!(out.ends_with('\n'), "missing trailing newline: {out:?}");
            assert!(
                !out.ends_with("\n\n"),
                "more than one trailing newline: {out:?}"
            );
        }
    }

    #[test]
    fn finalize_cue_strips_lead_rems_and_ends_with_newline() {
        let cue = "FILE \"Track 01.bin\" BINARY\n\
	                   TRACK 01 AUDIO\n\
	                   INDEX 01 00:00:00\n\
                   REM LEAD-OUT 02:00:00\n\
                   REM LEAD-IN 01:00:00\n\
                   REM PREGAP 00:02:00\n";
        let out = finalize_cue(cue, "Awesome Game", "bin");

        assert!(out.ends_with('\n'));
        assert!(!out.ends_with("\n\n"));
        assert!(!out.contains("LEAD-OUT"));
        assert!(!out.contains("LEAD-IN"));
        assert!(!out.to_uppercase().contains("PREGAP"));
        assert!(out.contains("FILE \"Awesome Game.bin\" BINARY"));
    }

    #[test]
    fn finalize_cue_normalizes_leading_and_trailing_whitespace_on_each_line() {
        let cue = " TITLE \"Album\"  \n PERFORMER \"Artist\"\t\n REM SESSION 01 \n FILE \"Track 01.bin\" BINARY  \n  TRACK 01 AUDIO\t\n    INDEX 01 00:00:00 \t\n";
        let out = finalize_cue(cue, "Awesome Game", "bin");

        assert_eq!(
            out,
            "TITLE \"Album\"\nPERFORMER \"Artist\"\nREM SESSION 01\nFILE \"Awesome Game.bin\" BINARY\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n"
        );
    }

    #[test]
    fn iso_file_names_extract_as_whole_image_track_zero() {
        assert_eq!(
            extract_track_from_filename("Track.iso").as_deref(),
            Some("0")
        );
        assert_eq!(
            extract_track_from_filename("Game.ISO").as_deref(),
            Some("0")
        );
    }

    #[test]
    fn system_name_drops_empty_parts() {
        assert_eq!(build_system_name("Sony", "PlayStation"), "Sony PlayStation");
        assert_eq!(build_system_name("", "Audio CD"), "Audio CD");
        assert_eq!(build_system_name("Sony", ""), "Sony");
        assert_eq!(build_system_name("", ""), "");
        assert_eq!(
            build_system_name("  Sony  ", "  PlayStation  "),
            "Sony PlayStation"
        );
    }

    #[test]
    fn dat_system_name_drops_empty_parts_and_sanitizes() {
        assert_eq!(
            build_dat_system_name("Arcade", "Sega", "Naomi"),
            "Arcade - Sega - Naomi"
        );
        assert_eq!(
            build_dat_system_name("", "Sony", "PlayStation"),
            "Sony - PlayStation"
        );
        assert_eq!(
            build_dat_system_name("Arcade", "", "Lindbergh"),
            "Arcade - Lindbergh"
        );
        assert_eq!(build_dat_system_name("", "", "Audio CD"), "Audio CD");
        assert_eq!(build_dat_system_name("", "", ""), "");
    }

    #[test]
    fn dat_system_name_colon_sanitization() {
        assert_eq!(
            build_dat_system_name("", "", "Foo: Bar"),
            "Foo - Bar",
            "': ' must be replaced with ' - ' before ':' is mapped to '-'"
        );
        assert_eq!(build_dat_system_name("", "", "Foo:Bar"), "Foo-Bar");
    }

    #[test]
    fn dat_system_name_slash_sanitization() {
        assert_eq!(
            build_dat_system_name("", "", "Foo / Bar"),
            "Foo & Bar",
            "' / ' must be replaced with ' & ' before '/' is mapped to '-'"
        );
        assert_eq!(build_dat_system_name("", "", "Foo/Bar"), "Foo-Bar");
    }

    #[test]
    fn dat_system_name_windows_forbidden_characters() {
        assert_eq!(
            build_dat_system_name("", "", r#"Foo\Bar<Baz>Qux|Zap"#),
            "Foo-Bar_Baz_Qux+Zap"
        );
    }

    #[test]
    fn dat_system_name_control_and_trailing_characters() {
        assert_eq!(
            build_dat_system_name("", "", "Foo\tBar\nBaz\u{7f}"),
            "FooBarBaz"
        );
    }

    #[test]
    fn sanitize_filename_preserves_trailing_dots_and_spaces() {
        assert_eq!(sanitize_filename("Game."), "Game.");
        assert_eq!(sanitize_filename("Game.. "), "Game.. ");
    }

    #[test]
    fn dat_system_name_style_characters() {
        assert_eq!(build_dat_system_name("", "", "¡Foo¿ 360°"), "Foo 360");
    }

    #[test]
    fn sanitize_filename_spacing_replacement() {
        assert_eq!(sanitize_filename("Foo : Bar"), "Foo - Bar");
    }

    #[test]
    fn rom_base_name_sanitizes_components_before_assembly() {
        assert_eq!(
            build_rom_base_name(
                "Active Simulation War Daiva Chronicle Re:",
                &strings(&["Japan"]),
                &[],
                None,
                None,
                None,
            ),
            "Active Simulation War Daiva Chronicle Re- (Japan)"
        );
    }

    #[test]
    fn rom_base_name_sanitizes_each_parenthetical_component() {
        assert_eq!(
            build_rom_base_name(
                "Foo: Bar",
                &strings(&["USA / Europe"]),
                &strings(&["en", "fr"]),
                Some("1:"),
                Some("Label: Test"),
                Some("¿Special?"),
            ),
            "Foo - Bar (USA & Europe) (En,Fr) (Disc 1-) (Label - Test) (Special)"
        );
    }

    #[test]
    fn rom_base_name_omits_components_that_sanitize_empty() {
        assert_eq!(
            build_rom_base_name(
                "Game",
                &strings(&["¿"]),
                &strings(&["en", "¿"]),
                Some("¿"),
                Some("?"),
                Some("°"),
            ),
            "Game"
        );
    }

    #[test]
    fn dat_system_name_ascii_substitution_and_transliteration_table() {
        let cases = [
            ('é', "e"),
            ('Ś', "S"),
            ('ä', "a"),
            ('ö', "o"),
            ('ó', "o"),
            ('ü', "u"),
            ('ł', "l"),
            ('·', "-"),
            ('å', "a"),
            ('ę', "e"),
            ('á', "a"),
            ('ß', "ss"),
            ('ñ', "n"),
            ('â', "a"),
            ('è', "e"),
            ('í', "i"),
            ('ś', "s"),
            ('à', "a"),
            ('ż', "z"),
            ('²', "^2"),
            ('É', "E"),
            ('ç', "c"),
            ('ě', "e"),
            ('ń', "n"),
            ('ë', "e"),
            ('Ä', "A"),
            ('ą', "a"),
            ('ê', "e"),
            ('č', "c"),
            ('ź', "z"),
            ('³', "^3"),
            ('æ', "ae"),
            ('ú', "u"),
            ('ø', "o"),
            ('ć', "c"),
            ('ý', "y"),
            ('ã', "a"),
            ('ò', "o"),
            ('ï', "i"),
            ('õ', "o"),
            ('Ö', "O"),
            ('Ü', "U"),
            ('î', "i"),
            ('ô', "o"),
            ('ù', "u"),
            ('Ō', "O"),
            ('α', "Alpha"),
            ('û', "u"),
            ('Ú', "U"),
            ('½', "1-2"),
            ('ū', "u"),
            ('À', "A"),
            ('Ł', "L"),
            ('È', "E"),
            ('Ø', "O"),
            ('ş', "s"),
            ('ÿ', "y"),
            ('Č', "C"),
            ('Ż', "Z"),
            ('Ș', "S"),
            ('Δ', "Delta"),
            ('μ', "Mu"),
            ('Í', "I"),
            ('Î', "I"),
            ('ì', "i"),
            ('ō', "o"),
            ('Ş', "S"),
            ('ș', "s"),
        ];

        for (input, expected) in cases {
            assert_eq!(sanitize_filename(&input.to_string()), expected, "{input}");
        }
    }

    #[test]
    fn dat_system_name_any_ascii_and_fallback_behavior() {
        assert_eq!(sanitize_filename("éßłæȘ"), "esslaeS");
        assert_eq!(sanitize_filename("u\u{308}"), "u");
        assert_eq!(sanitize_filename("Foo\u{e000}Bar"), "Foo-Bar");
    }

    #[test]
    fn short_system_display_falls_back_to_code() {
        assert_eq!(short_system_display("Wii", "WII"), "Wii");
        assert_eq!(short_system_display("", "PSX"), "PSX");
    }
}
