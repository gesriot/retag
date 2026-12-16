//! Core domain model for Retag: validated numbers/dates, source origins,
//! basic fields, extra metadata items, manual edit log, user decisions,
//! and the 3-axis file state machine (T10).

use crate::encoding::{EncodingAnalysis, LegacyEncoding, nfc_eq, to_nfc};
use crate::fs_macos::{FileIdentity, FileSnapshot, FsRestriction};
use crate::mpeg::AudioInfo;
use crate::tags::ScannedFile;
use crate::tags::id3v2::{BlobData, FrameStatusFlags, Id3v2Version};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

// ============================================================================
// Track / Disc Numbers (T5)
// ============================================================================

/// Parsed and validated track or disc number (`N` or `N/M`, positive integers, `M >= N`).
/// Preserves valid leading zeros verbatim (e.g. `"003/012"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackDiscNumber {
    pub raw: String,
    pub number: Option<u32>,
    pub total: Option<u32>,
    pub num_width: usize,
    pub total_width: Option<usize>,
    pub error: Option<String>,
}

impl TrackDiscNumber {
    /// Parse a user-entered track or disc number string.
    /// Empty string => `None` (valid clear/absent).
    pub fn parse_manual(input: &str, field_name_ru: &str) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(Self::parse_non_empty(trimmed, field_name_ru))
    }

    /// Parse a source tag TRCK/TPOS value.
    /// Per T4: "Пустые/нулевые исходные номера означают отсутствие значения.
    /// Ошибочные ненулевые номера не отбрасываются молча."
    pub fn parse_source(input: &str, field_name_ru: &str) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        // Check pure-zero source values like "0", "00", "0/0", "00/00" -> absent per T4
        if let Some((a, b)) = trimmed.split_once('/') {
            let a_t = a.trim();
            let b_t = b.trim();
            if is_all_ascii_digits(a_t)
                && is_all_ascii_digits(b_t)
                && a_t.parse::<u32>().ok() == Some(0)
                && b_t.parse::<u32>().ok() == Some(0)
            {
                return None;
            }
        } else if is_all_ascii_digits(trimmed) && trimmed.parse::<u32>().ok() == Some(0) {
            return None;
        }
        Some(Self::parse_non_empty(trimmed, field_name_ru))
    }

    fn parse_non_empty(trimmed: &str, field_name_ru: &str) -> Self {
        let (number_text, total_text) = match trimmed.split_once('/') {
            Some((number, total)) => (number.trim(), Some(total.trim())),
            None => (trimmed, None),
        };
        let parse_part = |value: &str| {
            is_all_ascii_digits(value).then(|| value.parse::<u32>().ok()).flatten()
        };
        let number = parse_part(number_text);
        let total = total_text.and_then(parse_part);
        let problem = match (number, total_text, total) {
            (_, Some(text), _) if text.contains('/') => Some("допустим формат «N» или «N/M» (например, 3 или 3/12)".into()),
            (None, _, _) if is_all_ascii_digits(number_text) => Some("слишком большое число".into()),
            (None, _, _) => Some("номер должен быть положительным целым числом".into()),
            (Some(0), _, _) => Some("номер должен быть больше нуля".into()),
            (_, Some(text), None) if is_all_ascii_digits(text) => Some("слишком большое общее количество".into()),
            (_, Some(_), None) => Some("общее количество должно быть положительным целым числом".into()),
            (_, _, Some(0)) => Some("общее количество должно быть больше нуля".into()),
            (Some(n), _, Some(m)) if n > m => Some(format!("номер ({n}) не может быть больше общего количества ({m})")),
            _ => None,
        };
        let raw = total_text.map_or_else(|| number_text.to_string(), |total| format!("{number_text}/{total}"));
        Self {
            raw,
            number,
            total,
            num_width: if is_all_ascii_digits(number_text) { number_text.len() } else { 0 },
            total_width: total_text.map(str::len),
            error: problem.map(|reason| format!("{field_name_ru}: {reason}")),
        }
    }

    pub fn is_valid(&self) -> bool {
        self.error.is_none() && self.number.is_some()
    }

    /// Check if two valid TrackDiscNumbers are numerically compatible per T3:
    /// - `03` and `3` => identical numeric value
    /// - `3` and `3/12` => compatible, `3/12` is more specific
    /// - `3/12` and `3/13` => incompatible!
    /// Returns `Some(prefer_b)` if compatible (`prefer_b == true` means `b` is strictly more specific),
    /// or `None` if conflicting.
    pub fn compare_compatible(a: &Self, b: &Self) -> Option<bool> {
        if !a.is_valid() || !b.is_valid() {
            return None;
        }
        if a.number != b.number {
            return None;
        }
        match (a.total, b.total) {
            (Some(ma), Some(mb)) if ma == mb => Some(false),
            (Some(_), Some(_)) => None, // 3/12 vs 3/13 => conflict!
            (None, Some(_)) => Some(true), // b refines a (3 -> 3/12)
            (Some(_), None) => Some(false), // a already has total
            (None, None) => Some(false),
        }
    }

    /// Format a number with minimum width (left zero-padded, never truncated per T5).
    pub fn format_autonumber(
        new_n: u32,
        existing: Option<&TrackDiscNumber>,
        set_total: Option<u32>,
        keep_leading_zeros: bool,
        min_digits: usize,
    ) -> Self {
        let min_w = min_digits.clamp(1, 6);
        let old_n_w = if keep_leading_zeros {
            existing.map(|e| e.num_width).unwrap_or(0)
        } else {
            0
        };
        let n_plain = new_n.to_string();
        let target_n_w = n_plain.len().max(min_w).max(old_n_w);
        let n_formatted = format!("{new_n:0width$}", width = target_n_w);

        let raw = if let Some(new_m) = set_total {
            // Per spec: "Для нового знаменателя используется обычная запись без добавочных нулей."
            format!("{n_formatted}/{new_m}")
        } else if let Some(old_m) = existing.and_then(|e| e.total) {
            // Keep existing denominator (and its old width if keep_leading_zeros is ON;
            // min_digits does NOT apply to denominator!)
            let old_m_w = if keep_leading_zeros {
                existing.and_then(|e| e.total_width).unwrap_or(0)
            } else {
                0
            };
            let m_plain = old_m.to_string();
            let target_m_w = m_plain.len().max(old_m_w);
            format!("{n_formatted}/{old_m:0width$}", width = target_m_w)
        } else if let Some((_, denominator)) = existing.and_then(|number| number.raw.split_once('/')) {
            format!("{n_formatted}/{denominator}")
        } else {
            n_formatted
        };

        Self::parse_non_empty(&raw, "Номер трека")
    }
}

fn is_all_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

// ============================================================================
// Dates (T5)
// ============================================================================

/// Structured ISO-8601 recording date (`TDRC`, or combined `TYER` + `TDAT` + `TIME`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateValue {
    pub raw: String,
    pub year: u16,
    pub month: Option<u8>,
    pub day: Option<u8>,
    pub hour: Option<u8>,
    pub minute: Option<u8>,
    pub second: Option<u8>,
    /// Preserves original separator ('T' or ' ') if time is present.
    pub time_sep: char,
}

impl DateValue {
    pub fn is_leap_year(year: u16) -> bool {
        (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
    }

    pub fn days_in_month(year: u16, month: u8) -> u8 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if Self::is_leap_year(year) {
                    29
                } else {
                    28
                }
            }
            _ => 0,
        }
    }

    pub fn validate_parts(
        year: u16,
        month: Option<u8>,
        day: Option<u8>,
        hour: Option<u8>,
        minute: Option<u8>,
        second: Option<u8>,
    ) -> Result<(), String> {
        if year == 0 || year > 9999 {
            return Err(format!("Некорректный год: {year:04}"));
        }
        if let Some(m) = month {
            if !(1..=12).contains(&m) {
                return Err(format!("Некорректный месяц: {m:02}"));
            }
            if let Some(d) = day {
                let max_d = Self::days_in_month(year, m);
                if d < 1 || d > max_d {
                    return Err(format!(
                        "Невозможная календарная дата: {year:04}-{m:02}-{d:02}"
                    ));
                }
            } else if hour.is_some() {
                return Err("Время указано без дня".into());
            }
        } else if day.is_some() || hour.is_some() {
            return Err("День или время указаны без месяца".into());
        }
        if let Some(h) = hour {
            if h > 23 {
                return Err(format!("Некорректный час: {h:02}"));
            }
            if let Some(min) = minute {
                if min > 59 {
                    return Err(format!("Некорректная минута: {min:02}"));
                }
                if let Some(sec) = second {
                    if sec > 59 {
                        return Err(format!("Некорректная секунда: {sec:02}"));
                    }
                }
            } else if second.is_some() {
                return Err("Секунды указаны без минут".into());
            }
        } else if minute.is_some() || second.is_some() {
            return Err("Минуты или секунды указаны без часов".into());
        }
        Ok(())
    }

    pub fn format_iso(
        year: u16,
        month: Option<u8>,
        day: Option<u8>,
        hour: Option<u8>,
        minute: Option<u8>,
        second: Option<u8>,
        time_sep: char,
    ) -> String {
        let mut s = format!("{year:04}");
        if let Some(m) = month {
            s.push_str(&format!("-{m:02}"));
            if let Some(d) = day {
                s.push_str(&format!("-{d:02}"));
                if let Some(h) = hour {
                    s.push(time_sep);
                    s.push_str(&format!("{h:02}"));
                    if let Some(min) = minute {
                        s.push_str(&format!(":{min:02}"));
                        if let Some(sec) = second {
                            s.push_str(&format!(":{sec:02}"));
                        }
                    }
                }
            }
        }
        s
    }

    /// Parse ISO-8601 ID3v2.4 timestamp (e.g. `2020`, `2020-02`, `2020-02-29`, `2020-02-29T13:45`, `2020-02-29T13:45:10`).
    pub fn parse_iso(input: &str) -> Result<Self, String> {
        let s = input.trim();
        // Guard non-ASCII BEFORE any byte slicing to prevent UTF-8 boundary panics (e.g. "202я")!
        if !s.is_ascii() || s.len() < 4 || !is_all_ascii_digits(&s[0..4]) {
            return Err(format!("Некорректная дата: «{s}»"));
        }
        let year: u16 = s[0..4]
            .parse()
            .map_err(|_| format!("Некорректный год: «{s}»"))?;
        if s.len() == 4 {
            Self::validate_parts(year, None, None, None, None, None)?;
            return Ok(Self {
                raw: s.to_string(),
                year,
                month: None,
                day: None,
                hour: None,
                minute: None,
                second: None,
                time_sep: 'T',
            });
        }
        let rest = &s[4..];
        let b = rest.as_bytes();
        // Expect -MM
        if b.len() < 3 || b[0] != b'-' || !is_all_ascii_digits(&rest[1..3]) {
            return Err(format!("Некорректный формат даты: «{s}»"));
        }
        let month: u8 = rest[1..3].parse().map_err(|_| format!("Некорректный месяц в «{s}»"))?;
        if rest.len() == 3 {
            Self::validate_parts(year, Some(month), None, None, None, None)?;
            return Ok(Self {
                raw: s.to_string(),
                year,
                month: Some(month),
                day: None,
                hour: None,
                minute: None,
                second: None,
                time_sep: 'T',
            });
        }
        // Expect -DD
        if b.len() < 6 || b[3] != b'-' || !is_all_ascii_digits(&rest[4..6]) {
            return Err(format!("Некорректный формат даты: «{s}»"));
        }
        let day: u8 = rest[4..6].parse().map_err(|_| format!("Некорректный день в «{s}»"))?;
        if rest.len() == 6 {
            Self::validate_parts(year, Some(month), Some(day), None, None, None)?;
            return Ok(Self {
                raw: s.to_string(),
                year,
                month: Some(month),
                day: Some(day),
                hour: None,
                minute: None,
                second: None,
                time_sep: 'T',
            });
        }
        // Expect T or space + HH[:MM[:SS]]
        let sep = b[6] as char;
        if sep != 'T' && sep != ' ' {
            return Err(format!("Некорректный разделитель времени в «{s}»"));
        }
        let time_part = &rest[7..];
        if !matches!(time_part.len(), 2 | 5 | 8) || !is_all_ascii_digits(&time_part[0..2]) {
            return Err(format!("Некорректное время в «{s}»"));
        }
        let hour: u8 = time_part[0..2]
            .parse()
            .map_err(|_| format!("Некорректный час в «{s}»"))?;
        let mut minute = None;
        let mut second = None;
        if time_part.len() >= 5 {
            let tb = time_part.as_bytes();
            if tb[2] != b':' || !is_all_ascii_digits(&time_part[3..5]) {
                return Err(format!("Некорректные минуты в «{s}»"));
            }
            minute = Some(
                time_part[3..5]
                    .parse()
                    .map_err(|_| format!("Некорректные минуты в «{s}»"))?,
            );
            if time_part.len() == 8 {
                if tb[5] != b':' || !is_all_ascii_digits(&time_part[6..8]) {
                    return Err(format!("Некорректные секунды в «{s}»"));
                }
                second = Some(
                    time_part[6..8]
                        .parse()
                        .map_err(|_| format!("Некорректные секунды в «{s}»"))?,
                );
            }
        }

        Self::validate_parts(year, Some(month), Some(day), Some(hour), minute, second)?;
        Ok(Self {
            raw: s.to_string(),
            year,
            month: Some(month),
            day: Some(day),
            hour: Some(hour),
            minute,
            second,
            time_sep: sep,
        })
    }

    /// Combine ID3v2.2/v2.3 TYER (`YYYY`) + optional TDAT (`DDMM`) + optional TIME (`HHMM`) per T5.
    pub fn from_legacy_parts(
        tyer: Option<&str>,
        tdat: Option<&str>,
        time: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let tyer = tyer.map(str::trim).filter(|s| !s.is_empty());
        let tdat = tdat.map(str::trim).filter(|s| !s.is_empty());
        let time = time.map(str::trim).filter(|s| !s.is_empty());

        if tyer.is_none() && tdat.is_none() && time.is_none() {
            return Ok(None);
        }
        let Some(y_str) = tyer else {
            return Err("Указана дата (TDAT) или время (TIME) без года (TYER)".into());
        };
        if !y_str.is_ascii() || y_str.len() != 4 || !is_all_ascii_digits(y_str) {
            return Err(format!("Некорректный год TYER: «{y_str}»"));
        }
        let year: u16 = y_str.parse().map_err(|_| format!("Некорректный год TYER: «{y_str}»"))?;

        let (month, day) = if let Some(d_str) = tdat {
            if !d_str.is_ascii() || d_str.len() != 4 || !is_all_ascii_digits(d_str) {
                return Err(format!("Некорректная дата TDAT (ожидается DDMM): «{d_str}»"));
            }
            let d: u8 = d_str[0..2].parse().map_err(|_| format!("Некорректная дата TDAT: «{d_str}»"))?;
            let m: u8 = d_str[2..4].parse().map_err(|_| format!("Некорректная дата TDAT: «{d_str}»"))?;
            (Some(m), Some(d))
        } else {
            if time.is_some() {
                return Err("Указано время (TIME) без дня и месяца (TDAT)".into());
            }
            (None, None)
        };

        let (hour, minute) = if let Some(t_str) = time {
            if !t_str.is_ascii() || t_str.len() != 4 || !is_all_ascii_digits(t_str) {
                return Err(format!("Некорректное время TIME (ожидается HHMM): «{t_str}»"));
            }
            let h: u8 = t_str[0..2].parse().map_err(|_| format!("Некорректное время TIME: «{t_str}»"))?;
            let min: u8 = t_str[2..4].parse().map_err(|_| format!("Некорректное время TIME: «{t_str}»"))?;
            (Some(h), Some(min))
        } else {
            (None, None)
        };

        Self::validate_parts(year, month, day, hour, minute, None)?;
        let raw = Self::format_iso(year, month, day, hour, minute, None, 'T');
        Ok(Some(Self {
            raw,
            year,
            month,
            day,
            hour,
            minute,
            second: None,
            time_sep: 'T',
        }))
    }

    pub fn year_string(&self) -> String {
        format!("{:04}", self.year)
    }

    pub fn has_more_than_year(&self) -> bool {
        self.month.is_some()
    }

    pub fn specificity(&self) -> u8 {
        if self.second.is_some() {
            6
        } else if self.minute.is_some() {
            5
        } else if self.hour.is_some() {
            4
        } else if self.day.is_some() {
            3
        } else if self.month.is_some() {
            2
        } else {
            1
        }
    }

    /// Check if two valid dates agree on all shared components (T3).
    /// Returns `Some(prefer_b)` if compatible (`prefer_b == true` iff `b` is strictly more specific),
    /// or `None` if any shared component disagrees.
    pub fn compare_compatible(a: &Self, b: &Self) -> Option<bool> {
        if a.year != b.year {
            return None;
        }
        if let (Some(ma), Some(mb)) = (a.month, b.month) {
            if ma != mb {
                return None;
            }
        }
        if let (Some(da), Some(db)) = (a.day, b.day) {
            if da != db {
                return None;
            }
        }
        if let (Some(ha), Some(hb)) = (a.hour, b.hour) {
            if ha != hb {
                return None;
            }
        }
        if let (Some(mina), Some(minb)) = (a.minute, b.minute) {
            if mina != minb {
                return None;
            }
        }
        if let (Some(sa), Some(sb)) = (a.second, b.second) {
            if sa != sb {
                return None;
            }
        }
        Some(b.specificity() > a.specificity())
    }

    pub(crate) fn parse_year_input(input: &str) -> Result<u16, String> {
        let input = input.trim();
        if input.len() != 4 || !is_all_ascii_digits(input) {
            return Err("Год должен состоять из 4 цифр (например, 2024)".into());
        }
        let year: u16 = input.parse().map_err(|_| "Год должен состоять из 4 цифр (например, 2024)".to_string())?;
        if year == 0 {
            return Err("Год должен быть больше 0000".into());
        }
        Ok(year)
    }

    /// Replace only the year component, keeping valid month/day/time per T5.
    /// If the draft keeps only the year, drop month/day/time explicitly.
    pub fn with_replaced_year(&self, new_year_str: &str, keep_year_only: bool) -> Result<Self, String> {
        let y = Self::parse_year_input(new_year_str)?;
        if keep_year_only || !self.has_more_than_year() {
            return Ok(Self {
                raw: format!("{y:04}"),
                year: y,
                month: None,
                day: None,
                hour: None,
                minute: None,
                second: None,
                time_sep: 'T',
            });
        }
        Self::validate_parts(y, self.month, self.day, self.hour, self.minute, self.second)?;
        let raw = Self::format_iso(
            y,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
            self.time_sep,
        );
        Ok(Self {
            raw,
            year: y,
            month: self.month,
            day: self.day,
            hour: self.hour,
            minute: self.minute,
            second: self.second,
            time_sep: self.time_sep,
        })
    }
}

// ============================================================================
// Source Priority & Provenance
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    Id3v2_4,
    Id3v2_3,
    Id3v2_2,
    Id3v1_1,
    Id3v1,
    ApeV2,
    Lyrics3v2,
    Lyrics3v1,
}

impl SourceKind {
    pub fn from_v2(v: Id3v2Version) -> Self {
        match v {
            Id3v2Version::V2_4 => SourceKind::Id3v2_4,
            Id3v2Version::V2_3 => SourceKind::Id3v2_3,
            Id3v2Version::V2_2 => SourceKind::Id3v2_2,
        }
    }

    pub fn priority_rank(self) -> u8 {
        match self {
            SourceKind::Id3v2_4 => 0,
            SourceKind::Id3v2_3 => 1,
            SourceKind::Id3v2_2 => 2,
            SourceKind::Id3v1_1 => 3,
            SourceKind::Id3v1 => 4,
            SourceKind::ApeV2 => 5,
            SourceKind::Lyrics3v2 => 6,
            SourceKind::Lyrics3v1 => 7,
        }
    }

    pub fn is_id3v2(self) -> bool {
        matches!(self, SourceKind::Id3v2_4 | SourceKind::Id3v2_3 | SourceKind::Id3v2_2)
    }

    pub fn is_id3v1(self) -> bool {
        matches!(self, SourceKind::Id3v1_1 | SourceKind::Id3v1)
    }

    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Id3v2_4 => "ID3v2.4",
            SourceKind::Id3v2_3 => "ID3v2.3",
            SourceKind::Id3v2_2 => "ID3v2.2",
            SourceKind::Id3v1_1 => "ID3v1.1",
            SourceKind::Id3v1 => "ID3v1",
            SourceKind::ApeV2 => "APEv2",
            SourceKind::Lyrics3v2 => "Lyrics3v2",
            SourceKind::Lyrics3v1 => "Lyrics3v1",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceOrigin {
    pub kind: SourceKind,
    pub block_offset: u64,
    pub frame_index: usize,
    pub frame_id: String,
}

impl SourceOrigin {
    pub fn priority_key(&self) -> (u8, u64, usize) {
        (self.kind.priority_rank(), self.block_offset, self.frame_index)
    }

    pub fn label(&self) -> String {
        if self.frame_id.is_empty() {
            self.kind.label().to_string()
        } else {
            format!("{} {}", self.kind.label(), self.frame_id)
        }
    }
}

// ============================================================================
// Manual Edits & User Decisions
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FieldEdit<T> {
    Unchanged,
    Set(T),
    Clear,
}

impl<T> Default for FieldEdit<T> {
    fn default() -> Self {
        FieldEdit::Unchanged
    }
}

impl<T> FieldEdit<T> {
    pub fn is_changed(&self) -> bool {
        !matches!(self, FieldEdit::Unchanged)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewPictureData {
    pub mime_type: String,
    pub bytes: Arc<Vec<u8>>,
    pub sha256: String,
    pub filename_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtraEditValue {
    Genres(Vec<String>),
    Composers(Vec<String>),
    CommentText(String),
    LyricsText(String),
}

/// A fixed numerator whose existing denominator still needs a source decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonumberTrackEdit {
    pub number: u32,
    pub keep_leading_zeros: bool,
    pub min_digits: usize,
}

impl AutonumberTrackEdit {
    pub(crate) fn format(self, existing: Option<&TrackDiscNumber>, total: Option<u32>) -> TrackDiscNumber {
        TrackDiscNumber::format_autonumber(
            self.number, existing, total, self.keep_leading_zeros, self.min_digits,
        )
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AutonumberSource {
    pub track: Option<TrackDiscNumber>,
    pub total_problem: Option<String>,
}

/// Explicit user edits on a file (preserved across selection changes, encoding changes,
/// and replayed in "Перечитать и применить мои правки").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualEdits {
    pub title: FieldEdit<String>,
    /// Multi-value artist list (`TPE1`).
    pub artists: FieldEdit<Vec<String>>,
    #[serde(default)]
    pub list_edits: HashMap<String, crate::list_edit::ListEdit>,
    pub album: FieldEdit<String>,
    /// Year string entered in the main Year input (replaces ONLY year component on full dates).
    pub year: FieldEdit<String>,
    /// Explicit "Оставить только год" resolution when new year makes month/day impossible.
    pub year_keep_only: bool,
    /// Track number string (`"3"`, `"03/12"`, etc.) from manual edit OR autonumbering.
    pub track: FieldEdit<String>,
    /// Numerator calculated on applying a numbering plan, awaiting a denominator.
    #[serde(default)]
    pub auto_track: Option<AutonumberTrackEdit>,
    /// Disc number string (`"1"`, `"1/2"`, etc.).
    pub disc: FieldEdit<String>,
    /// Front cover (`APIC` type 3) edit.
    pub front_cover: FieldEdit<NewPictureData>,
    /// Edits to editable extra metadata entries keyed by `logical_key`.
    pub extra_edits: HashMap<String, FieldEdit<ExtraEditValue>>,
}

impl ManualEdits {
    pub(crate) fn year_is_cleared(&self) -> bool {
        matches!(self.year, FieldEdit::Clear)
            || matches!(&self.year, FieldEdit::Set(text) if text.trim().is_empty())
    }

    pub fn has_any(&self) -> bool {
        self.year.is_changed() || self.year_keep_only || self.has_non_date_edits()
    }

    pub(crate) fn has_non_date_edits(&self) -> bool {
        self.title.is_changed()
            || self.artists.is_changed()
            || !self.list_edits.is_empty()
            || self.album.is_changed()
            || self.track.is_changed()
            || self.auto_track.is_some()
            || self.disc.is_changed()
            || self.front_cover.is_changed()
            || self.extra_edits.values().any(|e| e.is_changed())
    }
}

/// Explicit user migration/conflict/encoding decisions bound to source content fingerprints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDecisions {
    /// `encoding_item_id -> (raw_bytes_sha256, confirmed_encoding)`
    pub encodings: HashMap<String, (String, LegacyEncoding)>,
    /// `conflict_id -> (candidates_fingerprint, chosen_index)`
    pub conflicts: HashMap<String, (String, usize)>,
    /// A specific whole-date source was chosen in review.
    #[serde(default)]
    pub date_source_explicit: bool,
    /// `logical_key -> (content_fingerprint, include)` for transferable extra items
    pub extra_transfer: HashMap<String, (String, bool)>,
    /// `item_id -> content_fingerprint` for explicitly excluding unsupported/dependent frames,
    /// invalid source values, APEv2 remainders, or Lyrics3 blocks.
    pub explicit_exclusions: HashMap<String, String>,
    /// `picture_conflict_key -> (fingerprint, Vec<chosen_picture_ids>)`
    pub picture_selections: HashMap<String, (String, Vec<String>)>,
    /// Explicit "Разделить по /" confirmed for a legacy source value (`"TPE1"` or `"TCOM"` -> source_sha256)
    pub slash_splits: HashMap<String, String>,
}

impl UserDecisions {
    pub fn has_any(&self) -> bool {
        !self.encodings.is_empty()
            || !self.conflicts.is_empty()
            || !self.extra_transfer.is_empty()
            || !self.explicit_exclusions.is_empty()
            || !self.picture_selections.is_empty()
            || !self.slash_splits.is_empty()
    }
}

// ============================================================================
// Resolved Analysis Results (Output of `analyzer.rs`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingEncodingItem {
    pub id: String,
    pub field_label: String,
    pub source_label: String,
    pub raw_sha256: String,
    pub analysis: EncodingAnalysis,
    pub confirmed: Option<LegacyEncoding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictCandidateView {
    pub index: usize,
    pub source_label: String,
    pub value_preview: String,
    pub is_id3v1: bool,
    pub is_proposed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<CoverChoiceView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverChoiceView {
    pub sha256: String,
    pub can_preview: bool,
    #[serde(skip)]
    pub(crate) position: Option<(u64, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictKind {
    DateParts,
    Id3v2Sources,
    ReplayGain,
    FrontCover,
    PictureConstraint,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictItem {
    pub id: String,
    pub kind: ConflictKind,
    pub field_label: String,
    pub frame_id: String,
    pub fingerprint: String,
    pub proposed_index: usize,
    pub chosen_index: Option<usize>,
    pub candidates: Vec<ConflictCandidateView>,
    pub blocking: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtraCategory {
    GenresAndPeople,
    CommentsAndLyrics,
    Pictures,
    ReplayGain,
    UrlsAndTechnical,
    OpaqueAndCustom,
    UnsupportedOrAlternative,
    AutoExcluded,
}

impl ExtraCategory {
    pub fn label_ru(self) -> &'static str {
        match self {
            ExtraCategory::GenresAndPeople => "Жанры и участники",
            ExtraCategory::CommentsAndLyrics => "Комментарии и тексты",
            ExtraCategory::Pictures => "Прочие изображения",
            ExtraCategory::ReplayGain => "ReplayGain",
            ExtraCategory::UrlsAndTechnical => "Ссылки и технические текстовые поля",
            ExtraCategory::OpaqueAndCustom => "Совместимые дополнительные кадры",
            ExtraCategory::UnsupportedOrAlternative => "Неподдерживаемые данные и альтернативные блоки",
            ExtraCategory::AutoExcluded => "Автоматически исключённые служебные записи",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountingStatus {
    Transferred,
    MergedEquivalent,
    NotSelectedByPriority,
    ReplacedByManual,
    ExplicitlyExcluded,
    AutoExcluded,
    RequiresDecision,
}

impl AccountingStatus {
    pub fn label_ru(self) -> &'static str {
        match self {
            AccountingStatus::Transferred => "Перенесён",
            AccountingStatus::MergedEquivalent => "Объединён с эквивалентной записью",
            AccountingStatus::NotSelectedByPriority => "Не выбран по приоритету",
            AccountingStatus::ReplacedByManual => "Заменён ручной правкой",
            AccountingStatus::ExplicitlyExcluded => "Явно исключён",
            AccountingStatus::AutoExcluded => "Автоматически исключён",
            AccountingStatus::RequiresDecision => "Требует решения",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtraEditableKind {
    Genres,
    Composers,
    OrdinaryComment,
    OrdinaryLyrics,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtraEmission {
    #[default]
    None,
    Text {
        id: String,
        values: Vec<String>,
        status_flags: FrameStatusFlags,
    },
    UserText {
        description: String,
        values: Vec<String>,
        status_flags: FrameStatusFlags,
    },
    Url {
        id: String,
        url: String,
        status_flags: FrameStatusFlags,
    },
    UserUrl {
        description: String,
        url: String,
        status_flags: FrameStatusFlags,
    },
    LangText {
        id: String,
        language: String,
        description: String,
        text: String,
        status_flags: FrameStatusFlags,
    },
    SyncLyrics {
        language: String,
        timestamp_format: u8,
        content_type: u8,
        description: String,
        fragments: Vec<(String, u32)>,
        status_flags: FrameStatusFlags,
    },
    Picture {
        mime_type: String,
        picture_type: u8,
        description: String,
        data: BlobData,
        status_flags: FrameStatusFlags,
    },
    InvolvedPeople {
        id: String,
        pairs: Vec<(String, String)>,
        status_flags: FrameStatusFlags,
    },
    Opaque {
        id: String,
        status_flags: FrameStatusFlags,
        payload: BlobData,
        exact_v24_header: Option<[u8; 10]>,
    },
    /// Untouched valid-P4 read-only frame preserved with its exact original logical payload & status flags (T4).
    VerbatimReadOnly {
        id: String,
        status_flags: FrameStatusFlags,
        payload: BlobData,
        exact_v24_header: Option<[u8; 10]>,
    },
}

impl ConflictItem {
    pub fn can_accept_proposed_priority(&self) -> bool {
        self.blocking && self.chosen_index.is_none() && self.kind != ConflictKind::DateParts
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraItem {
    pub id: String,
    pub logical_key: String,
    pub content_fingerprint: String,
    pub category: ExtraCategory,
    pub display_name: String,
    pub technical_id: String,
    pub source_label: String,
    pub original_value: String,
    pub result_value: String,
    pub language: Option<String>,
    pub description: Option<String>,
    pub editable_kind: Option<ExtraEditableKind>,
    pub editable_values: Option<Vec<String>>,
    pub unknown_genre_codes: Vec<String>,
    pub transferable: bool,
    pub included: bool,
    pub requires_explicit_exclusion: bool,
    pub explicitly_excluded: bool,
    pub read_only: bool,
    pub accounting: AccountingStatus,
    pub issue_reason: Option<String>,
    pub slash_split_preview: Option<Vec<String>>,
    pub slash_split_source_sha: Option<String>,
    pub picture_type: Option<u8>,
    pub picture_mime: Option<String>,
    #[serde(skip)]
    pub picture_blob: Option<BlobData>,
    #[serde(skip)]
    pub source_order: Option<(u64, usize)>,
    #[serde(skip)]
    pub emission: ExtraEmission,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontCoverView {
    pub present: bool,
    pub mime_type: String,
    pub description: String,
    pub byte_len: usize,
    pub sha256: String,
    pub source_label: String,
    pub is_user_replaced: bool,
    #[serde(skip)]
    pub blob: Option<BlobData>,
    #[serde(skip)]
    pub status_flags: FrameStatusFlags,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldError {
    pub field: String,
    pub message: String,
    /// True if user can resolve impossible date via "Оставить только год".
    pub can_keep_year_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DecisionCategory {
    Encoding,
    SourceConflict,
    InvalidSourceValue,
    UnsupportedOrDependent,
    PictureConflict,
    AlternativeBlock,
    ReloadMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionItem {
    pub id: String,
    pub category: DecisionCategory,
    pub label: String,
    pub reason: String,
}

/// Complete resolved view of a single file given its `ScannedFile`, `ManualEdits`, and `UserDecisions`.
#[derive(Debug, Clone)]
pub(crate) struct BasicFrameSource {
    pub id: &'static str,
    pub position: Option<(u64, usize)>,
    pub flags: FrameStatusFlags,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzedFile {
    // Effective basic fields shown in main UI & list
    pub title: Option<String>,
    pub title_from_id3v1: bool,
    pub artists: Vec<String>,
    pub artists_from_id3v1: bool,
    pub artists_slash_hint: bool,
    pub artists_slash_preview: Option<Vec<String>>,
    pub artists_slash_source_sha: Option<String>,
    pub album: Option<String>,
    pub album_from_id3v1: bool,
    /// Year string shown in the Year field (`YYYY`, or raw invalid string if editing)
    pub year_display: Option<String>,
    /// Full ISO-8601 date shown next to Year field when date is more specific than YYYY
    pub full_date_display: Option<String>,
    pub restricted_source_date: Option<String>,
    pub effective_date: Option<DateValue>,
    pub year_from_id3v1: bool,
    pub track_display: Option<String>,
    pub effective_track: Option<TrackDiscNumber>,
    pub track_from_id3v1: bool,
    pub disc_display: Option<String>,
    pub effective_disc: Option<TrackDiscNumber>,
    pub front_cover: Option<FrontCoverView>,

    // Resolved source values and positions used by the pre-replace accounting check.
    #[serde(skip)]
    pub(crate) list_views: HashMap<String, crate::list_edit::ListView>,
    #[serde(skip)]
    pub(crate) title_values: Vec<String>,
    #[serde(skip)]
    pub(crate) album_values: Vec<String>,
    #[serde(skip)]
    pub(crate) basic_sources: Vec<BasicFrameSource>,
    #[serde(skip)]
    pub(crate) autonumber_source: AutonumberSource,
    #[serde(skip)]
    pub(crate) disc_group_problem: bool,

    // Additional metadata & migration details
    pub extras: Vec<ExtraItem>,
    pub pending_encodings: Vec<PendingEncodingItem>,
    pub conflicts: Vec<ConflictItem>,
    /// Non-blocking notes (e.g. ID3v1 not selected by priority, merged identical copies, compatible refinements)
    pub auto_notes: Vec<String>,

    // Readiness & Profile flags (T1, T10)
    pub input_errors: Vec<FieldError>,
    pub decisions: Vec<DecisionItem>,
    pub unsupported_reasons: Vec<String>,
    pub has_legacy_or_alt_non_empty_blocks: bool,
    pub has_source_meaningful_metadata: bool,
    pub output_is_p0: bool,
    /// True if output turns meaningful source metadata into P0 (triggers group full-clear confirmation!)
    pub is_full_clear_of_meaningful_data: bool,
    /// True if file is already P0/P4 matching desired output (no rewrite needed!)
    pub is_already_compliant_unchanged: bool,
    pub needs_conversion: bool,
    pub has_user_edits: bool,
    pub has_replaygain_from_ape: bool,
    pub has_ape_remainder: bool,
    pub has_lyrics3: bool,
    pub has_ambiguous_boundary: bool,
}

impl AnalyzedFile {
    pub fn list_row_ids(&self, key: &str) -> &[String] {
        self.list_views.get(key).map(|view| view.ids.as_slice()).unwrap_or_default()
    }

    pub fn unmatched_list_row_ids(&self, key: &str) -> &[String] {
        self.list_views.get(key).map(|view| view.unmatched.as_slice()).unwrap_or_default()
    }

    pub fn list_source_line_break_ids(&self, key: &str) -> Vec<String> {
        let Some(view) = self.list_views.get(key) else { return Vec::new() };
        view.source.iter().zip(view.source_ids())
            .filter(|(row, _)| row.value.contains(['\r', '\n']))
            .map(|(_, id)| id).collect()
    }

    pub fn list_source_value(&self, key: &str) -> Option<&str> {
        Some(self.list_views.get(key)?.source.first()?.value.as_str())
    }

    pub(crate) fn slash_split_preview(&self, frame_id: &str) -> Option<(&[String], &str)> {
        match frame_id {
            "TPE1" => Some((self.artists_slash_preview.as_deref()?, self.artists_slash_source_sha.as_deref()?)),
            "TCOM" => {
                let item = self.extras.iter().find(|item| item.logical_key == frame_id)?;
                Some((item.slash_split_preview.as_deref()?, item.slash_split_source_sha.as_deref()?))
            }
            _ => None,
        }
    }
}

// ============================================================================
// T10 Three-Axis File State & Workspace Record
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LastOperation {
    None,
    Saving,
    Saved,
    Unchanged,
    Skipped(String),
    WriteError(String),
}

impl Default for LastOperation {
    fn default() -> Self {
        LastOperation::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReadinessKind {
    Loading,
    Ready,
    NeedsDecision,
    InputError,
    ExternallyModified,
    Unavailable,
    Unsupported,
}

/// Primary badge computed according to T10 exact display priority:
/// 1. Active loading/saving
/// 2. Current readiness problem
/// 3. WriteError from last operation
/// 4. User edits / needs conversion
/// 5. Last operation result (Saved / Unchanged / Skipped)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusBadge {
    pub level: String, // "info" | "ok" | "modified" | "warn" | "err" | "muted"
    pub text: String,
    pub detail: String,
}

/// One entry in the workspace file list (max 1,000 entries).
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub id: u64,
    pub path: PathBuf,
    pub file_name: String,
    pub identity: Option<FileIdentity>,
    pub file_size: u64,
    pub indexed_mtime_sec: i64,
    pub indexed_mtime_nsec: i64,
    /// Monotonically incremented whenever the file's underlying disk content is indexed, reloaded, or saved.
    /// Used to reject stale background snapshot/reload/save results!
    pub content_generation: u64,
    /// Monotonically incremented on every manual edit or user decision change.
    /// Used by the unified save pipeline to prevent overwriting or dropping a newer draft!
    pub draft_version: u64,
    /// Logical keys of extra items originally present in the indexed file (pre-merge raw keys).
    pub original_extra_keys: HashSet<String>,
    /// Monotonic sequence number of the latest user edit/decision on this entry.
    pub last_edit_seq: u64,
    /// Monotonic sequence number of the latest content load/reload/save commit on this entry.
    pub last_content_seq: u64,
    /// For each manually edited extra logical key, whether that key originally existed on disk when edited.
    /// Persists across repeated reloads until explicitly resolved by the user!
    pub edited_extra_existed_in_source: HashMap<String, bool>,
    pub loading_index: bool,
    pub loading_snapshot: bool,
    pub fs_restriction: Option<FsRestriction>,
    pub externally_modified: bool,
    pub scanned: Option<ScannedFile>,
    pub snapshot: Option<FileSnapshot>,
    pub edits: ManualEdits,
    pub decisions: UserDecisions,
    pub reload_mismatches: Vec<DecisionItem>,
    pub analysis: Option<AnalyzedFile>,
    pub last_op: LastOperation,
}

impl FileEntry {
    pub fn scalar_source_has_line_breaks(&self, key: &str) -> bool {
        self.scanned.as_ref().and_then(|scan| crate::analyzer::original_scalar_input(scan, key))
            .is_some_and(|text| text.contains(['\r', '\n']))
    }

    pub fn review_token(&self, fingerprint: &str) -> String {
        format!("{}:{}:{fingerprint}", self.id, self.content_generation)
    }

    pub fn extra_review_token(&self, item: &ExtraItem) -> String {
        self.review_token(&format!("{}:{:?}", item.content_fingerprint, item.source_order))
    }

    pub fn conflict_review_token(&self, conflict: &ConflictItem) -> String {
        let key = format!("{}:{:?}", conflict.fingerprint, conflict.chosen_index);
        if conflict.kind == ConflictKind::FrontCover {
            self.review_token(&format!("{key}:{}", self.draft_version))
        } else {
            self.review_token(&key)
        }
    }

    pub(crate) fn slash_split_preview(&self, frame_id: &str) -> Option<(&[String], &str)> {
        self.analysis.as_ref()?.slash_split_preview(frame_id)
    }

    pub fn can_restore_list_values(&self, key: &str) -> bool {
        let view = self.analysis.as_ref().and_then(|a| a.list_views.get(key));
        let edit = self.edits.list_edits.get(key);
        view.zip(edit).is_some_and(|(view, edit)| view.unmatched.iter().any(|id| edit.unmatched_value(id).is_some()))
    }

    pub fn slash_split_review_token(&self, frame_id: &str) -> Option<String> {
        let (_, source) = self.slash_split_preview(frame_id)?;
        Some(if self.edits.list_edits.contains_key(frame_id) {
            self.review_token(&format!("{frame_id}:{source}:{}", self.draft_version))
        } else {
            self.review_token(source)
        })
    }

    pub fn reload_split_review_token(&self, frame_id: &str) -> Option<String> {
        self.reload_issue_review_token(&format!("reload_split:{frame_id}"))
    }

    pub fn reload_issue_review_token(&self, id: &str) -> Option<String> {
        (self.reload_mismatches.iter().any(|issue| issue.id == id)
            || self.analysis.as_ref().is_some_and(|a| a.decisions.iter().any(|d| d.id == id && (id.starts_with("list_rows:") || id.starts_with("reload_split:")))))
            .then(|| self.review_token(&format!("{id}:{}", self.draft_version)))
    }

    pub fn readiness(&self) -> ReadinessKind {
        if self.loading_index {
            return ReadinessKind::Loading;
        }
        if let Some(ref r) = self.fs_restriction {
            return if r.is_unsupported() {
                ReadinessKind::Unsupported
            } else {
                ReadinessKind::Unavailable
            };
        }
        if self.externally_modified {
            return ReadinessKind::ExternallyModified;
        }
        if let Some(ref a) = self.analysis {
            if !a.unsupported_reasons.is_empty() || a.has_ambiguous_boundary {
                return ReadinessKind::Unsupported;
            }
            if !a.input_errors.is_empty() {
                return ReadinessKind::InputError;
            }
            if !a.decisions.is_empty() || !self.reload_mismatches.is_empty() {
                return ReadinessKind::NeedsDecision;
            }
        }
        ReadinessKind::Ready
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.edits.has_any() || self.decisions.has_any()
    }

    pub fn needs_write(&self) -> bool {
        if let Some(ref a) = self.analysis {
            !a.is_already_compliant_unchanged
        } else {
            false
        }
    }

    pub fn needs_summary(&self) -> bool {
        if self.loading_index || self.fs_restriction.is_some() || self.externally_modified {
            return false;
        }
        if !self.reload_mismatches.is_empty() {
            return true;
        }
        if let Some(ref a) = self.analysis {
            if a.has_ambiguous_boundary || !a.unsupported_reasons.is_empty() {
                // Unsupported structure alone? Wait: check spec "Когда показывается сводка":
                // "Если хотя бы одному файлу нужен перенос непустых старых/альтернативных блоков
                // или осталось исходное решение (кодировка, конфликт источников, некорректное
                // исходное значение, выбор переносимых данных), открывается одна сводка на всю группу."
                // "Ошибки ручного ввода, недоступность пути и неподдерживаемый тип файла сами по себе сводку не открывают"
                return a.has_legacy_or_alt_non_empty_blocks || !a.decisions.is_empty();
            }
            a.has_legacy_or_alt_non_empty_blocks || !a.decisions.is_empty()
        } else {
            false
        }
    }

    pub fn status_badge(&self) -> StatusBadge {
        // 1. Active loading / saving
        if matches!(self.last_op, LastOperation::Saving) {
            return StatusBadge {
                level: "info".into(),
                text: "Записывается…".into(),
                detail: "Идёт безопасная запись и проверка файла".into(),
            };
        }
        if self.loading_index {
            return StatusBadge {
                level: "info".into(),
                text: "Загрузка…".into(),
                detail: "Чтение метаданных файла".into(),
            };
        }

        // 2. Current readiness problem
        match self.readiness() {
            ReadinessKind::Unsupported => {
                let detail = if let Some(ref r) = self.fs_restriction {
                    r.message_ru()
                } else if let Some(ref a) = self.analysis {
                    let mut reasons = a.unsupported_reasons.clone();
                    if let Some(ref s) = self.scanned {
                        reasons.extend(s.ambiguous_boundaries.clone());
                    }
                    reasons.join("; ")
                } else {
                    "Не поддерживается".into()
                };
                return StatusBadge {
                    level: "err".into(),
                    text: "Не поддерживается".into(),
                    detail,
                };
            }
            ReadinessKind::Unavailable => {
                let detail = self
                    .fs_restriction
                    .as_ref()
                    .map(|r| r.message_ru())
                    .unwrap_or_else(|| "Файл недоступен".into());
                return StatusBadge {
                    level: "err".into(),
                    text: "Недоступен".into(),
                    detail,
                };
            }
            ReadinessKind::ExternallyModified => {
                return StatusBadge {
                    level: "warn".into(),
                    text: "Изменён извне".into(),
                    detail: "Файл изменился на диске после открытия. Выберите способ перечитывания."
                        .into(),
                };
            }
            ReadinessKind::InputError => {
                let detail = self
                    .analysis
                    .as_ref()
                    .map(|a| {
                        a.input_errors
                            .iter()
                            .map(|e| e.message.as_str())
                            .collect::<Vec<_>>()
                            .join("; ")
                    })
                    .unwrap_or_default();
                return StatusBadge {
                    level: "err".into(),
                    text: "Ошибка ввода".into(),
                    detail,
                };
            }
            ReadinessKind::NeedsDecision => {
                let mut reasons: Vec<String> = self
                    .analysis
                    .as_ref()
                    .map(|a| a.decisions.iter().map(|d| d.reason.clone()).collect())
                    .unwrap_or_default();
                reasons.extend(self.reload_mismatches.iter().map(|d| d.reason.clone()));
                return StatusBadge {
                    level: "warn".into(),
                    text: "Требует решения".into(),
                    detail: reasons.join("; "),
                };
            }
            ReadinessKind::Loading | ReadinessKind::Ready => {}
        }

        // 3. WriteError from last operation (does not turn into InputError per T10!)
        if let LastOperation::WriteError(ref msg) = self.last_op {
            return StatusBadge {
                level: "err".into(),
                text: "Ошибка записи".into(),
                detail: msg.clone(),
            };
        }

        // 4. User edits / needs conversion
        if let Some(ref a) = self.analysis {
            if a.has_user_edits && a.needs_conversion {
                return StatusBadge {
                    level: "modified".into(),
                    text: "Изменён · Перенос".into(),
                    detail: "Есть несохранённые правки и требуется преобразование в ID3v2.4 + UTF-8"
                        .into(),
                };
            }
            if a.has_user_edits {
                return StatusBadge {
                    level: "modified".into(),
                    text: "Изменён".into(),
                    detail: "Есть несохранённые правки".into(),
                };
            }
            if a.needs_conversion {
                return StatusBadge {
                    level: "info".into(),
                    text: "Перенос в v2.4".into(),
                    detail: "Требуется преобразование или очистка пустых блоков до ID3v2.4 + UTF-8"
                        .into(),
                };
            }
        }

        // 5. Last operation result
        match &self.last_op {
            LastOperation::Saved => StatusBadge {
                level: "ok".into(),
                text: "Сохранён".into(),
                detail: "Успешно сохранён в ID3v2.4 + UTF-8".into(),
            },
            LastOperation::Unchanged => StatusBadge {
                level: "muted".into(),
                text: "Без изменений".into(),
                detail: "Файл уже соответствует целевому профилю".into(),
            },
            LastOperation::Skipped(why) => StatusBadge {
                level: "muted".into(),
                text: "Пропущен".into(),
                detail: why.clone(),
            },
            _ => {
                if self.loading_snapshot {
                    StatusBadge {
                        level: "muted".into(),
                        text: "Снимок…".into(),
                        detail: "Построение контрольного снимка SHA-256 в фоне".into(),
                    }
                } else {
                    StatusBadge {
                        level: "muted".into(),
                        text: "Готов".into(),
                        detail: "Готов к работе".into(),
                    }
                }
            }
        }
    }

    pub fn audio_info(&self) -> Option<&AudioInfo> {
        self.scanned.as_ref().and_then(|s| s.audio_info.as_ref())
    }
}

/// Helper to compare two string lists by NFC equivalence.
pub fn string_lists_nfc_eq(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| nfc_eq(x, y))
}

/// Normalize a list of user-entered strings to NFC, keeping non-empty items in order.
pub fn normalize_user_string_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| to_nfc(s))
        .collect()
}

/// Preview splitting a legacy string on `/` (trims surrounding whitespace, preserves order).
/// Returns `(parts, has_empty_part)` per T4.
pub fn preview_slash_split(s: &str) -> (Vec<String>, bool) {
    let parts: Vec<String> = s.split('/').map(|p| p.trim().to_string()).collect();
    let has_empty = parts.iter().any(|p| p.is_empty());
    (parts, has_empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_disc_parsing_and_autonumber() {
        let t = TrackDiscNumber::parse_manual("003/012", "Номер трека").unwrap();
        assert!(t.is_valid());
        assert_eq!(t.raw, "003/012");
        assert_eq!(t.number, Some(3));
        assert_eq!(t.total, Some(12));
        assert_eq!(t.num_width, 3);
        assert_eq!(t.total_width, Some(3));

        let bad = TrackDiscNumber::parse_manual("13/12", "Номер трека").unwrap();
        assert!(!bad.is_valid());

        // Keep leading zeros = false, min = 1 -> 003/012 becomes 3/12
        let a1 = TrackDiscNumber::format_autonumber(3, Some(&t), None, false, 1);
        assert_eq!(a1.raw, "3/12");

        // Keep leading zeros = false, min = 2 -> 003/012 becomes 03/12 (min does NOT pad denominator!)
        let a2 = TrackDiscNumber::format_autonumber(3, Some(&t), None, false, 2);
        assert_eq!(a2.raw, "03/12");

        // Keep leading zeros = true, min = 1 -> preserves old widths 003/012!
        let a3 = TrackDiscNumber::format_autonumber(3, Some(&t), None, true, 1);
        assert_eq!(a3.raw, "003/012");

        // No existing track, min = 2 -> 01, 02, ..., 100 (never truncated!)
        assert_eq!(
            TrackDiscNumber::format_autonumber(1, None, None, true, 2).raw,
            "01"
        );
        assert_eq!(
            TrackDiscNumber::format_autonumber(100, None, None, true, 2).raw,
            "100"
        );

        // Autonumbering giving 13/12 -> invalid!
        let over = TrackDiscNumber::format_autonumber(13, Some(&t), None, false, 1);
        assert_eq!(over.raw, "13/12");
        assert!(!over.is_valid());
    }

    #[test]
    fn date_leap_year_and_replacement() {
        let d = DateValue::from_legacy_parts(Some("2020"), Some("2902"), Some("1345"))
            .unwrap()
            .unwrap();
        assert_eq!(d.raw, "2020-02-29T13:45");

        // 2024 is leap -> valid!
        assert_eq!(d.with_replaced_year("2024", false).unwrap().raw, "2024-02-29T13:45");
        // 2021 is not leap -> error unless keep_year_only!
        assert!(d.with_replaced_year("2021", false).is_err());
        assert_eq!(d.with_replaced_year("2021", true).unwrap().raw, "2021");

        // Compatibility
        let y2020 = DateValue::parse_iso("2020").unwrap();
        assert_eq!(DateValue::compare_compatible(&y2020, &d), Some(true));
        let y2021 = DateValue::parse_iso("2021").unwrap();
        assert_eq!(DateValue::compare_compatible(&y2021, &d), None);
    }
}
