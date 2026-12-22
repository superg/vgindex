use crate::db::models::{extract_track_from_filename, simplify_cue};

pub fn validate_non_negative_int(s: &str) -> Result<i64, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("value is empty".into());
    }
    let v: i64 = s
        .parse()
        .map_err(|_| format!("'{}' is not a valid integer", s))?;
    if v < 0 {
        return Err(format!("'{}' must be non-negative", s));
    }
    Ok(v)
}

pub fn validate_exe_date(s: &str) -> Result<(), String> {
    let bytes = s.trim().as_bytes();
    let digits_at = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    let valid = match bytes.len() {
        7 => digits_at(0..4) && bytes[4] == b'-' && digits_at(5..7),
        10 => {
            digits_at(0..4)
                && bytes[4] == b'-'
                && digits_at(5..7)
                && bytes[7] == b'-'
                && digits_at(8..10)
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err("must be in YYYY-MM-DD or YYYY-MM format".into())
    }
}

pub fn validate_signed_int(s: &str) -> Result<i32, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("value is empty".into());
    }
    s.parse::<i32>()
        .map_err(|_| format!("'{}' is not a valid integer", s))
}

pub fn validate_sector_ranges(text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    for (line_num, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row = line_num + 1;
        if parse_range_line(line).is_none() {
            return Err(format!(
                "line {}: '{}' is not a valid range (expected <integer>-<integer>)",
                row, line
            ));
        }
    }
    Ok(())
}

fn parse_range_line(line: &str) -> Option<(i32, i32)> {
    let bytes = line.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'-' && bytes[i - 1].is_ascii_digit() {
            let start = line[..i].trim().parse::<i32>().ok()?;
            let end = line[i + 1..].trim().parse::<i32>().ok()?;
            return Some((start, end));
        }
    }
    None
}

pub fn parse_sector_range_pairs(text: &str) -> Vec<(i32, i32)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            parse_range_line(line)
        })
        .collect()
}

pub fn format_bca_mastering_record(data: &[u8]) -> String {
    data.iter().map(|b| format!("{:02X}", b)).collect()
}

pub fn media_allows_bca_mastering(media_code: &str) -> bool {
    matches!(media_code, "dvd5gc" | "dvd5wii" | "dvd9wii")
}

pub struct ExtraFileType {
    pub extension: &'static str,
    pub size: Option<i64>,
    pub max_count: Option<usize>,
}

pub fn dvd_extra_file_types() -> &'static [ExtraFileType] {
    const DVD_EXTRAS: &[ExtraFileType] = &[
        ExtraFileType { extension: "dmi", size: Some(2048), max_count: None },
        ExtraFileType { extension: "pfi", size: Some(2048), max_count: Some(1) },
        ExtraFileType { extension: "ss", size: Some(2048), max_count: None },
    ];
    DVD_EXTRAS
}

pub fn dec_iso_extra_file_types() -> &'static [ExtraFileType] {
    const DEC_ISO_EXTRAS: &[ExtraFileType] = &[
        ExtraFileType { extension: "iso", size: None, max_count: Some(1) },
    ];
    DEC_ISO_EXTRAS
}

pub fn cd_extra_file_types() -> &'static [ExtraFileType] {
    const CD_EXTRAS: &[ExtraFileType] = &[
        ExtraFileType { extension: "cdg", size: None, max_count: Some(1) },
    ];
    CD_EXTRAS
}

pub fn normalize_bca_mastering_input(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':' && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn validate_sbi(text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    for (line_num, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row = line_num + 1;
        validate_sbi_line(line).map_err(|e| format!("line {}: {}", row, e))?;
    }
    Ok(())
}

fn validate_sbi_line(line: &str) -> Result<(), String> {
    if !line.starts_with("MSF: ") {
        return Err("must start with 'MSF: '".into());
    }
    let rest = &line[5..];
    if rest.len() < 8 {
        return Err("MSF time too short".into());
    }
    let msf_bytes = rest.as_bytes();
    if msf_bytes[2] != b':' || msf_bytes[5] != b':' {
        return Err("MSF format must be DD:DD:DD".into());
    }
    for &i in &[0, 1, 3, 4, 6, 7] {
        if !msf_bytes[i].is_ascii_digit() {
            return Err("MSF values must be decimal digits".into());
        }
    }
    let rest = &rest[8..];
    if !rest.starts_with(" Q-Data: ") {
        return Err("expected ' Q-Data: ' after MSF".into());
    }
    let qdata = &rest[9..];
    // Expected layout: HHHHHH HH:HH:HH HH HH:HH:HH HHHH = 32 chars
    if qdata.len() != 32 {
        return Err(format!(
            "Q-Data must be exactly 32 characters, got {}",
            qdata.len()
        ));
    }
    let b = qdata.as_bytes();
    for &i in &[0, 1, 2, 3, 4, 5] {
        if !b[i].is_ascii_hexdigit() {
            return Err("invalid hex in Q-Data control/adr/tno/index".into());
        }
    }
    if b[6] != b' ' {
        return Err("expected space after track info".into());
    }
    for &i in &[7, 8, 10, 11, 13, 14] {
        if !b[i].is_ascii_hexdigit() {
            return Err("invalid hex in Q-Data relative MSF".into());
        }
    }
    if b[9] != b':' || b[12] != b':' {
        return Err("expected colons in Q-Data relative MSF".into());
    }
    if b[15] != b' ' {
        return Err("expected space".into());
    }
    if !b[16].is_ascii_hexdigit() || !b[17].is_ascii_hexdigit() {
        return Err("invalid hex in Q-Data zero byte".into());
    }
    if b[18] != b' ' {
        return Err("expected space".into());
    }
    for &i in &[19, 20, 22, 23, 25, 26] {
        if !b[i].is_ascii_hexdigit() {
            return Err("invalid hex in Q-Data absolute MSF".into());
        }
    }
    if b[21] != b':' || b[24] != b':' {
        return Err("expected colons in Q-Data absolute MSF".into());
    }
    if b[27] != b' ' {
        return Err("expected space before CRC".into());
    }
    for &i in &[28, 29, 30, 31] {
        if !b[i].is_ascii_hexdigit() {
            return Err("invalid hex in Q-Data CRC".into());
        }
    }
    Ok(())
}

pub fn validate_cuesheet(text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let mut file_opened = false;
    let mut track_opened = false;
    let mut gap_opened = false;
    let mut index01_seen = false;
    let mut last_index: u32 = 0;
    let mut track_count: u32 = 0;

    for (line_num, line) in text.lines().enumerate() {
        let row = line_num + 1;
        let line = line.trim();

        if line.is_empty() {
            continue;
        }

        if is_cue_file_line(line) {
            if file_opened && !index01_seen {
                return Err(format!("row {}: previous FILE not closed", row));
            }
            file_opened = true;
            track_opened = false;
            gap_opened = false;
            index01_seen = false;
            last_index = 0;
            continue;
        }

        if let Some((num, _mode)) = parse_cue_track_line(line) {
            if track_count + 1 != num {
                return Err(format!(
                    "row {}: track number not sequential (expected {}, got {})",
                    row,
                    track_count + 1,
                    num
                ));
            }
            if !file_opened {
                return Err(format!("row {}: TRACK without FILE", row));
            }
            if track_opened && !index01_seen {
                return Err(format!("row {}: previous TRACK not closed", row));
            }
            track_opened = true;
            track_count += 1;
            gap_opened = false;
            index01_seen = false;
            last_index = 0;
            continue;
        }

        if line.starts_with("CATALOG ") {
            if file_opened {
                return Err(format!("row {}: CATALOG must appear before any FILE", row));
            }
            let value = &line[8..];
            if value.len() != 13 || !value.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!("row {}: CATALOG must be exactly 13 digits", row));
            }
            continue;
        }

        if line.starts_with("FLAGS ") {
            if !file_opened {
                return Err(format!("row {}: FLAGS without FILE", row));
            }
            if !track_opened {
                return Err(format!("row {}: FLAGS without TRACK", row));
            }
            if gap_opened {
                return Err(format!("row {}: FLAGS after INDEX 00", row));
            }
            if index01_seen {
                return Err(format!("row {}: FLAGS after INDEX 01", row));
            }
            let flags_part = &line[6..];
            for flag in flags_part.split_whitespace() {
                if flag != "PRE" && flag != "DCP" {
                    return Err(format!("row {}: invalid flag '{}'", row, flag));
                }
            }
            continue;
        }

        if line.starts_with("ISRC ") {
            if !file_opened {
                return Err(format!("row {}: ISRC without FILE", row));
            }
            if !track_opened {
                return Err(format!("row {}: ISRC without TRACK", row));
            }
            if gap_opened || index01_seen {
                return Err(format!("row {}: ISRC must appear before INDEX", row));
            }
            let value = line[5..].as_bytes();
            if value.len() != 12
                || !value[..5].iter().all(u8::is_ascii_alphanumeric)
                || !value[5..].iter().all(u8::is_ascii_digit)
            {
                return Err(format!(
                    "row {}: ISRC must be 5 alphanumeric characters followed by 7 digits",
                    row
                ));
            }
            continue;
        }

        if let Some((idx_num, mm, ss, ff)) = parse_cue_index_line(line) {
            if !file_opened {
                return Err(format!("row {}: INDEX without FILE", row));
            }
            if !track_opened {
                return Err(format!("row {}: INDEX without TRACK", row));
            }

            if idx_num == 0 {
                if mm != 0 || ss != 0 || ff != 0 {
                    return Err(format!("row {}: INDEX 00 must be 00:00:00", row));
                }
                if gap_opened {
                    return Err(format!("row {}: gap already opened", row));
                }
                if index01_seen {
                    return Err(format!("row {}: INDEX 00 after INDEX 01", row));
                }
                gap_opened = true;
            } else if idx_num == 1 {
                if mm == 0 && ss == 0 && ff == 0 {
                    if gap_opened {
                        return Err(format!("row {}: gap not closed", row));
                    }
                } else {
                    if !gap_opened {
                        return Err(format!(
                            "row {}: INDEX 01 with non-zero pregap requires INDEX 00 first",
                            row
                        ));
                    }
                    if ss >= 60 {
                        return Err(format!("row {}: seconds value {} >= 60", row, ss));
                    }
                    if ff >= 75 {
                        return Err(format!("row {}: frames value {} >= 75", row, ff));
                    }
                    gap_opened = false;
                }
                index01_seen = true;
                last_index = 1;
            } else {
                if !index01_seen {
                    return Err(format!(
                        "row {}: INDEX {:02} without INDEX 01",
                        row, idx_num
                    ));
                }
                if idx_num != last_index + 1 {
                    return Err(format!(
                        "row {}: INDEX not sequential (expected {:02}, got {:02})",
                        row,
                        last_index + 1,
                        idx_num
                    ));
                }
                if ss >= 60 {
                    return Err(format!("row {}: seconds value {} >= 60", row, ss));
                }
                if ff >= 75 {
                    return Err(format!("row {}: frames value {} >= 75", row, ff));
                }
                last_index = idx_num;
            }
            continue;
        }

        if is_cue_rem_line(line)
            || (line.starts_with("PERFORMER \"") && line.ends_with("\""))
            || (line.starts_with("TITLE \"") && line.ends_with("\""))
            || (line.starts_with("SONGWRITER \"") && line.ends_with("\""))
        {
            continue;
        }

        return Err(format!("row {}: syntax error", row));
    }
    Ok(())
}

pub fn validate_cue_variant(main_cue: &str, variant: &str) -> Result<(), String> {
    validate_cuesheet(main_cue)?;
    validate_cuesheet(variant)?;

    let normalized_lines = |cue: &str| {
        cue.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let is_variant_line = |line: &str| {
        matches!(
            line.split_whitespace().next(),
            Some("TITLE" | "PERFORMER" | "SONGWRITER" | "CATALOG" | "ISRC" | "FLAGS")
        )
    };
    let main_lines = normalized_lines(main_cue);
    let variant_lines = normalized_lines(variant);
    let non_variant_lines = |lines: &[String]| {
        lines
            .iter()
            .filter(|line| !is_variant_line(line))
            .cloned()
            .collect::<Vec<_>>()
    };

    if non_variant_lines(&main_lines) != non_variant_lines(&variant_lines) {
        Err("only TITLE, PERFORMER, SONGWRITER, CATALOG, ISRC, and FLAGS lines may differ".into())
    } else if simplify_cue(main_cue, "bin") == simplify_cue(variant, "bin") {
        Err("CUE variant must differ from the main CUE sheet".into())
    } else {
        Ok(())
    }
}

pub fn cuesheet_has_only_audio_tracks(text: &str) -> bool {
    if validate_cuesheet(text).is_err() {
        return false;
    }

    let mut found_track = false;
    for line in text.lines() {
        if let Some((_number, mode)) = parse_cue_track_line(line.trim()) {
            found_track = true;
            if mode != "AUDIO" {
                return false;
            }
        }
    }
    found_track
}

pub fn cuesheet_supports_audio_metadata(text: &str) -> bool {
    if validate_cuesheet(text).is_err() {
        return false;
    }

    for line in text.lines().map(str::trim) {
        if is_cue_session_line(line) {
            return false;
        }

        if let Some((_number, mode)) = parse_cue_track_line(line) {
            if mode != "AUDIO" {
                return false;
            }
        }
    }

    true
}

pub fn supports_audio_metadata(cue: Option<&str>) -> bool {
    cue.map_or(true, |cue| {
        cue.trim().is_empty() || cuesheet_supports_audio_metadata(cue)
    })
}

fn cuesheet_session_has_only_audio_tracks(text: &str, session_number: u32) -> bool {
    if validate_cuesheet(text).is_err() {
        return false;
    }

    let mut tracks_by_session: std::collections::HashMap<u32, Vec<bool>> = std::collections::HashMap::new();
    let mut current_session = 1;
    for line in text.lines() {
        let line = line.trim();
        if is_cue_session_line(line) {
            let Some(session_number) = line
                .strip_prefix("REM SESSION ")
                .and_then(|number| number.parse::<u32>().ok())
            else {
                return false;
            };
            current_session = session_number;
            continue;
        }
        if let Some((_number, mode)) = parse_cue_track_line(line) {
            tracks_by_session
                .entry(current_session)
                .or_default()
                .push(mode == "AUDIO");
        }
    }

    tracks_by_session
        .get(&session_number)
        .is_some_and(|tracks| !tracks.is_empty() && tracks.iter().all(|is_audio| *is_audio))
}

pub fn cuesheet_is_enhanced_cd(text: &str) -> bool {
    if validate_cuesheet(text).is_err() {
        return false;
    }

    let mut sessions: Vec<Vec<bool>> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if is_cue_session_line(line) {
            sessions.push(Vec::new());
            continue;
        }
        if let Some((_number, mode)) = parse_cue_track_line(line) {
            let Some(session) = sessions.last_mut() else {
                return false;
            };
            session.push(mode == "AUDIO");
        }
    }

    sessions.len() >= 2
        && !sessions[0].is_empty()
        && sessions[0].iter().all(|is_audio| *is_audio)
        && sessions[1..]
            .iter()
            .all(|session| session.first().is_some_and(|is_audio| !is_audio))
}

pub fn cuesheet_session_numbers(text: &str) -> Vec<u32> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if !is_cue_session_line(line) {
                return None;
            }
            line.strip_prefix("REM SESSION ")?.parse().ok()
        })
        .collect()
}

fn is_cue_rem_line(line: &str) -> bool {
    if matches!(line, "REM SINGLE-DENSITY AREA" | "REM HIGH-DENSITY AREA") {
        return true;
    }

    if let Some(number) = line.strip_prefix("REM SESSION ") {
        return number.len() == 2 && number.bytes().all(|byte| byte.is_ascii_digit());
    }

    for prefix in ["REM LEAD-IN ", "REM LEAD-OUT ", "REM PREGAP ", "REM POSTGAP "] {
        if let Some(time) = line.strip_prefix(prefix) {
            let parts: Vec<&str> = time.split(':').collect();
            return parts.len() == 3
                && parts.iter().all(|part| {
                    part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit())
                });
        }
    }

    false
}

fn is_cue_session_line(line: &str) -> bool {
    line.starts_with("REM SESSION ") && is_cue_rem_line(line)
}

fn is_cue_file_line(line: &str) -> bool {
    if !line.starts_with("FILE \"") {
        return false;
    }
    let rest = &line[6..];
    if let Some(pos) = rest.find('"') {
        let after_quote = &rest[pos + 1..];
        // "WAVE" is normally valid cue here but is unused in redump
        after_quote == " BINARY"
    } else {
        false
    }
}

fn parse_cue_track_line(line: &str) -> Option<(u32, &str)> {
    if !line.starts_with("TRACK ") {
        return None;
    }
    let rest = &line[6..];
    if rest.len() < 3 {
        return None;
    }
    if !rest.as_bytes()[0].is_ascii_digit()
        || !rest.as_bytes()[1].is_ascii_digit()
        || rest.as_bytes()[2] != b' '
    {
        return None;
    }
    let num: u32 = rest[..2].parse().ok()?;
    let mode = &rest[3..];
    match mode {
        "MODE1/2352" | "MODE2/2352" | "CDI/2352" | "AUDIO" => Some((num, mode)),
        _ => None,
    }
}

fn parse_cue_index_line(line: &str) -> Option<(u32, u32, u32, u32)> {
    if !line.starts_with("INDEX ") {
        return None;
    }
    let rest = &line[6..];
    if rest.len() < 3 {
        return None;
    }
    if !rest.as_bytes()[0].is_ascii_digit()
        || !rest.as_bytes()[1].is_ascii_digit()
        || rest.as_bytes()[2] != b' '
    {
        return None;
    }
    let idx_num: u32 = rest[..2].parse().ok()?;
    let time = &rest[3..];
    let parts: Vec<&str> = time.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    for p in &parts {
        if p.len() != 2 || !p.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    let mm = parts[0].parse::<u32>().ok()?;
    let ss = parts[1].parse::<u32>().ok()?;
    let ff = parts[2].parse::<u32>().ok()?;
    Some((idx_num, mm, ss, ff))
}

pub fn validate_dat(text: &str) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let mut names: Vec<(usize, String)> = Vec::new();

    for (line_num, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row = line_num + 1;
        names.push((row, validate_rom_line(line, row)?));
    }

    if names.len() > 1 {
        for (row, name) in &names {
            if dat_extract_track_number(name).is_none() {
                return Err(format!(
                    "row {}: 'name' must contain a recognizable track number when multiple tracks are present",
                    row
                ));
            }
        }
    }
    Ok(())
}

pub fn dat_rom_count(text: &str) -> usize {
    text.lines()
        .filter(|line| line.trim().starts_with("<rom "))
        .count()
}

pub fn validate_cd_extras(text: &str, cue_text: &str) -> Result<(), String> {
    let cue_sessions = cuesheet_session_numbers(cue_text);
    let mut track_keys = std::collections::HashSet::new();
    let mut file_type_counts = std::collections::HashMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let row = index + 1;
        let name = validate_rom_line(line, row)?;
        let Some(extra_type) = extract_cd_extra_type(&name) else {
            return Err(format!(
                "line {row}: '{name}' must be a lead-in or lead-out track name ending in .bin, or be a .cdg file"
            ));
        };
        let size = dat_extract_attr(line, "size").and_then(|value| value.parse::<i64>().ok());

        if is_cd_track_extra_type(&extra_type) {
            let session = extra_type.split_once('.').map(|(_, session)| session);
            let session_number = if cue_sessions.len() > 1 {
                let Some(session_suffix) = session else {
                    return Err(format!(
                        "line {row}: a session suffix is required because the CUE has multiple sessions"
                    ));
                };
                let session_number = session_suffix
                    .parse::<u32>()
                    .map_err(|_| format!("line {row}: invalid CUE session suffix"))?;
                if !cue_sessions.contains(&session_number) {
                    return Err(format!(
                        "line {row}: session suffix .{session_number} is not present in the CUE"
                    ));
                }
                Some(session_number)
            } else if session.is_some() {
                return Err(format!(
                    "line {row}: a session suffix is only allowed when the CUE has multiple sessions"
                ));
            } else {
                None
            };

            let session_is_audio_only = session_number.map_or_else(
                || cuesheet_has_only_audio_tracks(cue_text),
                |session_number| cuesheet_session_has_only_audio_tracks(cue_text, session_number),
            );
            if !session_is_audio_only {
                return Err(format!(
                    "line {row}: track lead-in/lead-out hashes are only allowed for sessions containing only audio tracks"
                ));
            }

            if !track_keys.insert(extra_type.clone()) {
                return Err(format!("line {row}: duplicate track '{extra_type}'"));
            }
        } else {
            let type_info = cd_extra_file_types()
                .iter()
                .find(|file_type| file_type.extension == extra_type)
                .expect("CD extra type was validated");
            if let Some(expected_size) = type_info.size {
                if size != Some(expected_size) {
                    return Err(format!(
                        "line {row}: .{} size must be {expected_size}",
                        type_info.extension
                    ));
                }
            }
            let count = file_type_counts.entry(extra_type.clone()).or_insert(0);
            *count += 1;
            if let Some(max) = type_info.max_count.filter(|max| *count > *max) {
                return Err(format!(
                    "line {row}: at most {max} .{} file(s) allowed",
                    type_info.extension
                ));
            }
        }

        if size.is_none() {
            return Err(format!("line {row}: size must be a non-negative integer"));
        }
    }
    Ok(())
}

pub(crate) fn extract_cd_extra_type(name: &str) -> Option<String> {
    if let Some(track) = extract_cd_extra_track(name) {
        return Some(track);
    }
    if dat_extract_track_number(name).is_some() {
        return None;
    }
    let (_, file_type) = name.rsplit_once('.')?;
    if file_type.is_empty() || !file_type.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    let file_type = file_type.to_ascii_lowercase();
    cd_extra_file_types()
        .iter()
        .any(|extra_type| extra_type.extension == file_type)
        .then_some(file_type)
}

pub(crate) fn extract_cd_extra_track(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let stem = lower.strip_suffix(".bin")?;
    let position = stem.rfind("track ")?;
    let rest = &stem[position + 6..];
    let track: String = rest
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || *character == '.')
        .collect::<String>()
        .to_ascii_uppercase();
    if !is_cd_track_extra_type(&track) {
        return None;
    }
    let (marker, session) = track
        .split_once('.')
        .map_or((track.as_str(), None), |(marker, session)| {
            (marker, Some(session))
        });
    let marker = match marker {
        "0" | "00" => "0",
        "A" | "AA" => "A",
        _ => return None,
    };
    Some(match session {
        Some(session) => format!(
            "{marker}.{}",
            session
                .parse::<u32>()
                .map_or_else(|_| session.to_string(), |n| n.to_string())
        ),
        None => marker.to_string(),
    })
}

pub(crate) fn is_cd_track_extra_type(track: &str) -> bool {
    let (marker, session) = track
        .split_once('.')
        .map_or((track, None), |(marker, session)| (marker, Some(session)));
    track.len() <= 16
        && matches!(marker, "0" | "00" | "A" | "AA")
        && session.map_or(true, |session| {
            !session.is_empty()
                && session != "0"
                && session.bytes().all(|byte| byte.is_ascii_digit())
        })
}

pub fn validate_rom_line(line: &str, row: usize) -> Result<String, String> {
    if !line.starts_with("<rom ") || !line.ends_with("/>") {
        return Err(format!("row {}: expected <rom ... /> format", row));
    }
    let name = dat_extract_attr(line, "name")
        .ok_or_else(|| format!("row {}: missing 'name' attribute", row))?;
    if name.is_empty() {
        return Err(format!("row {}: 'name' cannot be empty", row));
    }
    let size_str = dat_extract_attr(line, "size")
        .ok_or_else(|| format!("row {}: missing 'size' attribute", row))?;
    size_str
        .parse::<u64>()
        .map_err(|_| format!("row {}: 'size' must be a non-negative integer", row))?;
    let crc = dat_extract_attr(line, "crc")
        .ok_or_else(|| format!("row {}: missing 'crc' attribute", row))?;
    if crc.len() != 8 || !crc.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("row {}: 'crc' must be 8 hex characters", row));
    }
    let md5 = dat_extract_attr(line, "md5")
        .ok_or_else(|| format!("row {}: missing 'md5' attribute", row))?;
    if md5.len() != 32 || !md5.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("row {}: 'md5' must be 32 hex characters", row));
    }
    let sha1 = dat_extract_attr(line, "sha1")
        .ok_or_else(|| format!("row {}: missing 'sha1' attribute", row))?;
    if sha1.len() != 40 || !sha1.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("row {}: 'sha1' must be 40 hex characters", row));
    }
    Ok(name)
}

pub(crate) fn dat_extract_attr(line: &str, attr: &str) -> Option<String> {
    let mut rest = line.strip_prefix("<rom")?;
    loop {
        let (key, after_key) = rest.trim_start().split_once("=\"")?;
        let (value, after_value) = after_key.split_once('"')?;
        if key == attr {
            return Some(value.to_string());
        }
        rest = after_value;
    }
}

fn dat_extract_track_number(filename: &str) -> Option<String> {
    extract_track_from_filename(filename)
}

pub fn validate_ring_code_offsets(json_str: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let entries: Vec<serde_json::Value> = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(_) => return vec!["Ring Codes: invalid data".to_string()],
    };
    for (i, entry) in entries.iter().enumerate() {
        let entry_num = i + 1;
        check_optional_signed_int(
            entry,
            "offset_value",
            &format!("Ring Code #{}: Offset", entry_num),
            &mut errors,
        );
        check_optional_signed_int(
            entry,
            "offset_extra_value",
            &format!("Ring Code #{}: Extra Offset", entry_num),
            &mut errors,
        );
        check_optional_signed_int(
            entry,
            "sample_start",
            &format!("Ring Code #{}: Sample Start", entry_num),
            &mut errors,
        );
    }
    errors
}

pub fn validate_required_ring_code_offsets(json_str: &str) -> Vec<String> {
    let entries: Vec<serde_json::Value> = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(_) => {
            return vec!["Ring Code #1: Offset: cannot be empty".to_string()];
        }
    };
    if entries.is_empty() {
        return vec!["Ring Code #1: Offset: cannot be empty".to_string()];
    }

    entries
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| {
            let offset_is_empty = entry
                .get("offset_value")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .map(str::is_empty)
                .unwrap_or(true);
            offset_is_empty.then(|| format!("Ring Code #{}: Offset: cannot be empty", i + 1))
        })
        .collect()
}

fn check_optional_signed_int(
    obj: &serde_json::Value,
    key: &str,
    label: &str,
    errors: &mut Vec<String>,
) {
    if let Some(s) = obj[key].as_str() {
        let s = s.trim();
        if !s.is_empty() {
            if validate_signed_int(s).is_err() {
                errors.push(format!("{}: must be a valid integer", label));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_non_negative_int() {
        assert!(validate_non_negative_int("0").is_ok());
        assert!(validate_non_negative_int("42").is_ok());
        assert!(validate_non_negative_int("999999").is_ok());
        assert!(validate_non_negative_int("-1").is_err());
        assert!(validate_non_negative_int("abc").is_err());
        assert!(validate_non_negative_int("").is_err());
        assert!(validate_non_negative_int("  5  ").is_ok());
    }

    #[test]
    fn test_signed_int() {
        assert!(validate_signed_int("0").is_ok());
        assert!(validate_signed_int("-100").is_ok());
        assert!(validate_signed_int("100").is_ok());
        assert!(validate_signed_int("abc").is_err());
        assert!(validate_signed_int("").is_err());
    }

    #[test]
    fn test_sector_ranges_valid() {
        assert!(validate_sector_ranges("").is_ok());
        assert!(validate_sector_ranges("0-100").is_ok());
        assert!(validate_sector_ranges("0-100\n200-300").is_ok());
        assert!(validate_sector_ranges("-5-10").is_ok());
        assert!(validate_sector_ranges("-10--5").is_ok());
        assert!(validate_sector_ranges("10--5").is_ok());
    }

    #[test]
    fn test_sector_ranges_invalid() {
        assert!(validate_sector_ranges("abc").is_err());
        assert!(validate_sector_ranges("1-2-3").is_err());
        assert!(validate_sector_ranges("hello").is_err());
    }

    #[test]
    fn test_sbi_valid() {
        assert!(validate_sbi("").is_ok());
        assert!(validate_sbi("MSF: 02:03:04 Q-Data: 410102 03:04:05 00 06:07:08 ABCD").is_ok());
        let multi = "MSF: 02:03:04 Q-Data: 410102 03:04:05 00 06:07:08 ABCD\n\
                      MSF: 10:20:30 Q-Data: FF0A0B 0C:0D:0E 00 0F:10:11 1234";
        assert!(validate_sbi(multi).is_ok());
    }

    #[test]
    fn test_sbi_invalid() {
        assert!(validate_sbi("not sbi data").is_err());
        assert!(validate_sbi("MSF: 0:0:0 Q-Data: 000000 00:00:00 00 00:00:00 0000").is_err());
        assert!(validate_sbi("MSF: 02:03:04 Q-Data: ZZZZZZ 00:00:00 00 00:00:00 0000").is_err());
        assert!(validate_sbi("MSF: 02:03:04 Q-Data: 41010203:04:05 00 06:07:08 ABCD").is_err());
    }

    #[test]
    fn test_cuesheet_valid() {
        assert!(validate_cuesheet("").is_ok());

        let simple = r#"FILE "Track.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(simple).is_ok());

        let multi = r#"FILE "Track 1.bin" BINARY
  TRACK 01 AUDIO
    INDEX 01 00:00:00
FILE "Track 2.bin" BINARY
  TRACK 02 MODE1/2352
    INDEX 00 00:00:00
    INDEX 01 00:02:00"#;
        assert!(validate_cuesheet(multi).is_ok());

        let with_flags = r#"FILE "Track 1.bin" BINARY
  TRACK 01 AUDIO
    FLAGS DCP
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(with_flags).is_ok());
    }

    #[test]
    fn test_cuesheet_catalog() {
        let with_catalog = r#"CATALOG 0000000000000
FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(with_catalog).is_ok());

        let catalog_after_file = r#"FILE "Track 01.bin" BINARY
CATALOG 0000000000000
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(catalog_after_file).is_err());

        let catalog_bad_len = r#"CATALOG 123456789
FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(catalog_bad_len).is_err());

        let catalog_non_digit = r#"CATALOG 000000000000A
FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(catalog_non_digit).is_err());
    }

    #[test]
    fn test_cuesheet_isrc() {
        let with_isrc = r#"FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    ISRC ZWUFD3135734
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(with_isrc).is_ok());

        let isrc_without_track = r#"FILE "Track 01.bin" BINARY
  ISRC ZWUFD3135734
  TRACK 01 AUDIO
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(isrc_without_track).is_err());

        let isrc_after_index = r#"FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    INDEX 00 00:00:00
    ISRC ZWUFD3135734
    INDEX 01 00:02:00"#;
        assert!(validate_cuesheet(isrc_after_index).is_err());

        let isrc_bad_len = r#"FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    ISRC ZWUFD31357
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(isrc_bad_len).is_err());

        let isrc_non_alnum = r#"FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    ISRC ZWUFD31357-4
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(isrc_non_alnum).is_err());

        let isrc_lowercase = r#"FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    ISRC zwufd3135734
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(isrc_lowercase).is_ok());
    }

    #[test]
    fn test_cuesheet_songwriter() {
        let with_songwriter = r#"FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    TITLE "Song Title"
    PERFORMER "Artist"
    SONGWRITER "Writer"
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(with_songwriter).is_ok());
    }

    #[test]
    fn test_cuesheet_index_subindexes() {
        let with_index02 = r#"FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
    INDEX 02 05:27:51"#;
        assert!(validate_cuesheet(with_index02).is_ok());

        let with_many_indexes = r#"FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
    INDEX 02 05:27:51
    INDEX 03 10:30:00
    INDEX 04 15:00:00"#;
        assert!(validate_cuesheet(with_many_indexes).is_ok());

        let indexes_then_next_file = r#"FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
    INDEX 02 05:27:51
FILE "Track 02.bin" BINARY
  TRACK 02 AUDIO
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(indexes_then_next_file).is_ok());

        let index_skip = r#"FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
    INDEX 03 05:27:51"#;
        assert!(validate_cuesheet(index_skip).is_err());

        let index02_without_01 = r#"FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 02 05:27:51"#;
        assert!(validate_cuesheet(index02_without_01).is_err());

        let index02_bad_frames = r#"FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
    INDEX 02 05:27:75"#;
        assert!(validate_cuesheet(index02_bad_frames).is_err());

        let index02_bad_secs = r#"FILE "Track 01.bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
    INDEX 02 05:60:00"#;
        assert!(validate_cuesheet(index02_bad_secs).is_err());
    }

    #[test]
    fn test_cuesheet_full_redump() {
        let full = r#"CATALOG 5099750122020
REM SINGLE-DENSITY AREA
FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    INDEX 01 00:00:00
FILE "Track 02.bin" BINARY
  TRACK 02 AUDIO
    ISRC GAJPN9100001
    FLAGS DCP
    INDEX 00 00:00:00
    INDEX 01 00:02:00
REM HIGH-DENSITY AREA
FILE "Track 03.bin" BINARY
  TRACK 03 MODE2/2352
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(full).is_ok());

        let gdrom_session = r#"REM SESSION 01
FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    INDEX 01 00:00:00
REM LEAD-OUT 01:30:00
REM SESSION 02
REM LEAD-IN 01:00:00
REM PREGAP 00:02:00
FILE "Track 02.bin" BINARY
  TRACK 02 MODE2/2352
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(gdrom_session).is_ok());

        let cd_audio = r#"TITLE "ACR Soundtrack"
PERFORMER "Artist"
FILE "Track 01.bin" BINARY
  TRACK 01 AUDIO
    TITLE "Song 1"
    PERFORMER "Artist"
    SONGWRITER "Writer"
    INDEX 01 00:00:00
FILE "Track 02.bin" BINARY
  TRACK 02 AUDIO
    TITLE "Song 2"
    PERFORMER "Artist"
    SONGWRITER "Writer"
    INDEX 00 00:00:00
    INDEX 01 00:01:74"#;
        assert!(validate_cuesheet(cd_audio).is_ok());
    }

    #[test]
    fn test_cuesheet_keywords_must_be_uppercase() {
        let valid = r#"FILE "track.bin" BINARY
  TRACK 01 AUDIO
    FLAGS DCP
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(valid).is_ok());

        for value in ["binary", "Binary", "audio", "Audio", "mode1/2352", "mode2/2352", "cdi/2352", "Cdi/2352"] {
            let cue = if value.eq_ignore_ascii_case("binary") {
                format!("FILE \"track.bin\" {value}")
            } else {
                format!("FILE \"track.bin\" BINARY\n  TRACK 01 {value}\n    INDEX 01 00:00:00")
            };
            assert!(validate_cuesheet(&cue).is_err(), "value {value} should be rejected");
        }

        for keyword in ["file", "TrAcK", "catalog", "flags", "isrc", "index", "rem", "performer", "title", "songwriter"] {
            let line = match keyword.to_ascii_lowercase().as_str() {
                "file" => format!("{keyword} \"track.bin\" BINARY"),
                "track" => format!("  {keyword} 01 AUDIO"),
                "catalog" => format!("{keyword} 0000000000000"),
                "flags" => format!("    {keyword} DCP"),
                "isrc" => format!("    {keyword} ZWUFD3135734"),
                "index" => format!("    {keyword} 01 00:00:00"),
                "rem" => format!("{keyword} comment"),
                "performer" => format!("{keyword} \"Artist\""),
                "title" => format!("{keyword} \"Title\""),
                "songwriter" => format!("{keyword} \"Writer\""),
                _ => unreachable!(),
            };
            assert!(validate_cuesheet(&line).is_err(), "keyword {keyword} should be rejected");
        }
    }

    #[test]
    fn test_cuesheet_rem_lines() {
        for line in [
            "REM SESSION 01",
            "REM LEAD-IN 00:02:00",
            "REM LEAD-OUT 01:30:00",
            "REM PREGAP 00:02:00",
            "REM POSTGAP 00:02:00",
            "REM SINGLE-DENSITY AREA",
            "REM HIGH-DENSITY AREA",
        ] {
            assert!(is_cue_rem_line(line), "expected valid REM line: {line}");
            assert!(validate_cuesheet(line).is_ok(), "expected valid cue: {line}");
        }

        for line in [
            "REM SESSION 1",
            "REM SESSION 001",
            "REM SESSION AA",
            "REM LEAD-IN 0:02:00",
            "REM LEAD-OUT 00:2:00",
            "REM PREGAP 00:02:000",
            "REM POSTGAP 00:02",
            "REM LEAD-IN 00:60:00x",
            "REM HIGH-DENSITY AREA extra",
        ] {
            assert!(!is_cue_rem_line(line), "expected invalid REM line: {line}");
            assert!(validate_cuesheet(line).is_err(), "expected invalid cue: {line}");
        }
    }

    #[test]
    fn test_cuesheet_invalid() {
        assert!(validate_cuesheet("TRACK 01 AUDIO\n    INDEX 01 00:00:00").is_err());

        let bad_seq = r#"FILE "T1.bin" BINARY
  TRACK 02 AUDIO
    INDEX 01 00:00:00"#;
        assert!(validate_cuesheet(bad_seq).is_err());

        let bad_frames = r#"FILE "T.bin" BINARY
  TRACK 01 AUDIO
    INDEX 00 00:00:00
    INDEX 01 00:00:75"#;
        assert!(validate_cuesheet(bad_frames).is_err());

        let bad_secs = r#"FILE "T.bin" BINARY
  TRACK 01 AUDIO
    INDEX 00 00:00:00
    INDEX 01 00:60:00"#;
        assert!(validate_cuesheet(bad_secs).is_err());
    }

    #[test]
    fn test_cuesheet_has_only_audio_tracks() {
        let audio = "FILE \"Track 01.bin\" BINARY\n\
  TRACK 01 AUDIO\n\
    INDEX 01 00:00:00\n\
FILE \"Track 02.bin\" BINARY\n\
  TRACK 02 AUDIO\n\
    INDEX 01 00:00:00";
        assert!(cuesheet_has_only_audio_tracks(audio));

        let mixed = "FILE \"Track 01.bin\" BINARY\n\
  TRACK 01 MODE1/2352\n\
    INDEX 01 00:00:00\n\
FILE \"Track 02.bin\" BINARY\n\
  TRACK 02 AUDIO\n\
    INDEX 01 00:00:00";
        assert!(!cuesheet_has_only_audio_tracks(mixed));
        assert!(!cuesheet_has_only_audio_tracks(""));
        assert!(!cuesheet_has_only_audio_tracks("TRACK 01 AUDIO"));
    }

    #[test]
    fn test_cuesheet_supports_audio_metadata() {
        let mixed_session = "FILE \"disc.bin\" BINARY\n\
  TRACK 01 MODE1/2352\n\
    INDEX 01 00:00:00\n\
  TRACK 02 AUDIO\n\
    INDEX 01 00:00:00";
        assert!(!cuesheet_supports_audio_metadata(mixed_session));

        let audio_then_data = "REM SESSION 01\n\
FILE \"audio.bin\" BINARY\n\
  TRACK 01 AUDIO\n\
    INDEX 01 00:00:00\n\
REM SESSION 02\n\
FILE \"data.bin\" BINARY\n\
  TRACK 02 MODE1/2352\n\
    INDEX 01 00:00:00";
        assert!(!cuesheet_supports_audio_metadata(audio_then_data));

        let data_only = "FILE \"data.bin\" BINARY\n\
  TRACK 01 MODE1/2352\n\
    INDEX 01 00:00:00";
        assert!(!cuesheet_supports_audio_metadata(data_only));
        assert!(supports_audio_metadata(None));
        assert!(supports_audio_metadata(Some("  ")));
        assert!(!supports_audio_metadata(Some(data_only)));
    }

    #[test]
    fn test_cuesheet_is_enhanced_cd() {
        let enhanced = "REM SESSION 01\n\
FILE \"Track 01.bin\" BINARY\n\
  TRACK 01 AUDIO\n\
    INDEX 01 00:00:00\n\
FILE \"Track 02.bin\" BINARY\n\
  TRACK 02 AUDIO\n\
    INDEX 01 00:00:00\n\
REM SESSION 02\n\
FILE \"Track 03.bin\" BINARY\n\
  TRACK 03 MODE2/2352\n\
    INDEX 01 00:00:00";
        assert!(cuesheet_is_enhanced_cd(enhanced));
        assert!(cuesheet_is_enhanced_cd(&enhanced.replacen(
            "MODE2/2352",
            "MODE1/2352",
            1
        )));

        let later_session_with_audio = format!(
            "{enhanced}\nFILE \"Track 04.bin\" BINARY\n  TRACK 04 AUDIO\n    INDEX 01 00:00:00"
        );
        assert!(cuesheet_is_enhanced_cd(&later_session_with_audio));

        let three_sessions = format!(
            "{enhanced}\nREM SESSION 03\nFILE \"Track 04.bin\" BINARY\n  TRACK 04 MODE1/2352\n    INDEX 01 00:00:00"
        );
        assert!(cuesheet_is_enhanced_cd(&three_sessions));

        assert!(!cuesheet_is_enhanced_cd(&enhanced.replacen(
            "TRACK 02 AUDIO",
            "TRACK 02 MODE2/2352",
            1
        )));
        assert!(!cuesheet_is_enhanced_cd(&enhanced.replacen(
            "TRACK 03 MODE2/2352",
            "TRACK 03 AUDIO",
            1
        )));
        assert!(!cuesheet_is_enhanced_cd(&enhanced.replacen(
            "REM SESSION 02\n",
            "",
            1
        )));
        assert!(!cuesheet_is_enhanced_cd(&enhanced.replacen(
            "FILE \"Track 03.bin\"",
            "REM SESSION 03\nFILE \"Track 03.bin\"",
            1
        )));
    }

    #[test]
    fn test_dat_valid() {
        assert!(validate_dat("").is_ok());
        let single = r#"<rom name="Track.bin" size="1185760800" crc="deadbeef" md5="dddddddddddddddddddddddddddddddd" sha1="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" />"#;
        assert!(validate_dat(single).is_ok());

        let multi = r#"<rom name="Track 01.bin" size="100" crc="00000000" md5="00000000000000000000000000000000" sha1="0000000000000000000000000000000000000000" />
<rom name="Track 02.bin" size="200" crc="11111111" md5="11111111111111111111111111111111" sha1="1111111111111111111111111111111111111111" />"#;
        assert!(validate_dat(multi).is_ok());
    }

    #[test]
    fn test_dat_invalid() {
        let bad_crc = r#"<rom name="T.bin" size="100" crc="ZZZZ" md5="00000000000000000000000000000000" sha1="0000000000000000000000000000000000000000" />"#;
        assert!(validate_dat(bad_crc).is_err());

        let missing_name = r#"<rom size="100" crc="00000000" md5="00000000000000000000000000000000" sha1="0000000000000000000000000000000000000000" />"#;
        assert!(validate_dat(missing_name).is_err());

        let multi_no_track = r#"<rom name="foo.bin" size="100" crc="00000000" md5="00000000000000000000000000000000" sha1="0000000000000000000000000000000000000000" />
<rom name="bar.bin" size="200" crc="11111111" md5="11111111111111111111111111111111" sha1="1111111111111111111111111111111111111111" />"#;
        assert!(validate_dat(multi_no_track).is_err());
    }

    #[test]
    fn test_ring_code_offsets() {
        let good =
            r#"[{"offset_value":"+123","offset_extra_value":"1","sample_start":"-5","layers":[]}]"#;
        assert!(validate_ring_code_offsets(good).is_empty());

        let bad =
            r#"[{"offset_value":"abc","offset_extra_value":"","sample_start":"","layers":[]}]"#;
        assert!(!validate_ring_code_offsets(bad).is_empty());
    }

    #[test]
    fn test_required_ring_code_offsets() {
        let entries = r#"[
            {"offset_value":"0","layers":[]},
            {"offset_value":"  ","layers":[]},
            {"layers":[]},
            {"offset_value":"-5","layers":[]}
        ]"#;

        assert_eq!(
            validate_required_ring_code_offsets(entries),
            vec![
                "Ring Code #2: Offset: cannot be empty",
                "Ring Code #3: Offset: cannot be empty"
            ]
        );
        assert_eq!(
            validate_required_ring_code_offsets("[]"),
            vec!["Ring Code #1: Offset: cannot be empty"]
        );
    }

    #[test]
    fn test_parse_sector_range_pairs() {
        assert_eq!(
            parse_sector_range_pairs("0-100\n200-300"),
            vec![(0, 100), (200, 300)]
        );
        assert_eq!(parse_sector_range_pairs("-5-10"), vec![(-5, 10)]);
        assert_eq!(parse_sector_range_pairs(""), Vec::<(i32, i32)>::new());
    }

    #[test]
    fn test_sector_ranges_1_2_3_is_invalid() {
        let result = validate_sector_ranges("1-2-3");
        assert!(
            result.is_err(),
            "1-2-3 should fail: only one separator allowed"
        );
    }
}
