//! APEv2 detection, strict boundary verification, ReplayGain extraction,
//! remainder tracking, and raw inspection per T2 & T7.

use crate::encoding::sha256_hex;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};

pub const APE_PREAMBLE: &[u8; 8] = b"APETAGEX";

pub const REPLAYGAIN_KEYS: [&str; 4] = [
    "REPLAYGAIN_TRACK_GAIN",
    "REPLAYGAIN_TRACK_PEAK",
    "REPLAYGAIN_ALBUM_GAIN",
    "REPLAYGAIN_ALBUM_PEAK",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApeReplayGainItem {
    /// Canonical uppercase TXXX description (e.g. "REPLAYGAIN_TRACK_GAIN").
    pub canonical_key: String,
    /// Original key casing as stored in APEv2.
    pub original_key: String,
    /// Exact numeric/text value as stored in APEv2 (not recalculated).
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApeItemSummary {
    pub key: String,
    pub is_binary: bool,
    pub is_external_locator: bool,
    pub value_preview: String,
    pub value_len: usize,
    pub is_replaygain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApeV2Block {
    pub offset: u64,
    pub len: u64,
    pub has_header: bool,
    pub has_footer: bool,
    pub is_leading: bool,
    pub version: u32,
    pub item_count: u32,
    pub replaygain_items: Vec<ApeReplayGainItem>,
    pub other_items: Vec<ApeItemSummary>,
    /// True if item payload could not be cleanly parsed despite valid outer APEv2 header/footer bounds.
    /// Per T7: unparseable APEv2 with valid bounds is shown whole and NEVER marked as "all useful data transferred".
    pub items_parse_error: Option<String>,
    /// True if APEv2 has ONLY ReplayGain items + structural header/footer and zero parse errors.
    pub only_replaygain_and_structural: bool,
    pub is_reliably_empty: bool,
    pub raw_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApeDetectResult {
    NotPresent,
    Valid(ApeV2Block),
    /// Found `APETAGEX` signature at boundary, but size/version/header/footer consistency failed!
    AmbiguousBoundary(String),
}

fn canonical_replaygain_key(k: &str) -> Option<&'static str> {
    REPLAYGAIN_KEYS
        .iter()
        .copied()
        .find(|&rk| rk.eq_ignore_ascii_case(k))
}

const HAS_HEADER: u32 = 1 << 31;
const NO_FOOTER: u32 = 1 << 30;
const IS_HEADER: u32 = 1 << 29;
const READ_ONLY: u32 = 1;

struct ApeMarker {
    version: u32,
    size: u64,
    count: u32,
    flags: u32,
    reserved_zero: bool,
}

impl ApeMarker {
    fn read_at<R: Read + Seek>(reader: &mut R, offset: u64) -> std::io::Result<Option<Self>> {
        reader.seek(SeekFrom::Start(offset))?;
        let mut bytes = [0u8; 32];
        reader.read_exact(&mut bytes)?;
        if &bytes[..8] != APE_PREAMBLE {
            return Ok(None);
        }
        let field = |start| u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap());
        Ok(Some(Self {
            version: field(8),
            size: u64::from(field(12)),
            count: field(16),
            flags: field(20),
            reserved_zero: bytes[24..].iter().all(|&b| b == 0),
        }))
    }

    fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    fn has_supported_layout(&self) -> bool {
        self.reserved_zero && self.flags & !(HAS_HEADER | NO_FOOTER | IS_HEADER | READ_ONLY) == 0
    }
}

/// Size and layout determine the range. A count or read-only mismatch makes the
/// contents uninterpretable, but leaves an independently confirmed range.
fn check_marker_pair(header: &ApeMarker, footer: &ApeMarker) -> Result<Option<String>, String> {
    if !header.has_supported_layout()
        || !footer.has_supported_layout()
        || header.version != 2000
        || footer.version != header.version
        || !header.has(IS_HEADER)
        || footer.has(IS_HEADER)
        || !header.has(HAS_HEADER)
        || !footer.has(HAS_HEADER)
        || header.has(NO_FOOTER)
        || footer.has(NO_FOOTER)
    {
        return Err("Версия, роль, флаги присутствия или зарезервированные поля заголовка и footer APEv2 не согласуются".into());
    }
    if header.size != footer.size {
        return Err(format!(
            "Размеры APEv2 расходятся: {} Б в заголовке и {} Б в footer",
            header.size, footer.size
        ));
    }
    if header.count != footer.count {
        return Ok(Some(format!(
            "Число элементов APEv2 расходится: {} в заголовке и {} в footer",
            header.count, footer.count
        )));
    }
    if header.has(READ_ONLY) != footer.has(READ_ONLY) {
        return Ok(Some("Флаг read-only заголовка и footer APEv2 не совпадает".into()));
    }
    Ok(None)
}

/// Detect and strictly validate a trailing APEv2 block ending exactly at `end_offset`.
pub fn detect_trailing_apev2<R: Read + Seek>(
    reader: &mut R,
    min_offset: u64,
    end_offset: u64,
) -> Result<ApeDetectResult, std::io::Error> {
    if end_offset.saturating_sub(min_offset) < 32 {
        return Ok(ApeDetectResult::NotPresent);
    }
    let Some(footer) = ApeMarker::read_at(reader, end_offset - 32)? else {
        return Ok(ApeDetectResult::NotPresent);
    };
    if !matches!(footer.version, 1000 | 2000) || !footer.has_supported_layout() {
        return Ok(ApeDetectResult::AmbiguousBoundary(format!(
            "Неподдерживаемая версия ({}) либо зарезервированные поля хвостового APETAGEX",
            footer.version
        )));
    }
    if footer.has(IS_HEADER) || footer.has(NO_FOOTER) {
        return Ok(ApeDetectResult::AmbiguousBoundary(
            "Роль или флаг отсутствия footer противоречат положению хвостового APETAGEX".into(),
        ));
    }
    let has_header = footer.has(HAS_HEADER);
    if footer.version == 1000 && has_header {
        return Ok(ApeDetectResult::AmbiguousBoundary(
            "Хвостовой APETAGEX версии 1000 объявляет заголовок, которого нет в этом формате".into(),
        ));
    }
    let header_len = if has_header { 32 } else { 0 };
    let total_len = footer.size + header_len;
    if footer.size < 32 || total_len > end_offset - min_offset {
        return Ok(ApeDetectResult::AmbiguousBoundary(format!(
            "Некорректная граница хвостового APEv2 (длина {total_len} Б)"
        )));
    }
    let start_offset = end_offset - total_len;

    let pair_error = if has_header {
        let Some(header) = ApeMarker::read_at(reader, start_offset)? else {
            return Ok(ApeDetectResult::AmbiguousBoundary(
                "По расчётному смещению не найден ожидаемый заголовок APEv2".into(),
            ));
        };
        match check_marker_pair(&header, &footer) {
            Ok(error) => error,
            Err(reason) => return Ok(ApeDetectResult::AmbiguousBoundary(reason)),
        }
    } else {
        if start_offset - min_offset >= 32
            && ApeMarker::read_at(reader, start_offset - 32)?.is_some_and(|m| m.has(IS_HEADER))
        {
            return Ok(ApeDetectResult::AmbiguousBoundary(
                "Footer APEv2 отрицает наличие заголовка, но APETAGEX-заголовок найден перед его телом".into(),
            ));
        }
        None
    };

    let block = parse_ape_items(
        reader,
        start_offset,
        total_len,
        start_offset + header_len,
        (footer.size - 32) as usize,
        has_header,
        true,
        false,
        footer.version,
        footer.count,
        pair_error,
    )?;
    Ok(ApeDetectResult::Valid(block))
}

/// Detect a leading APEv2 block starting with a header, with or without a footer.
pub fn detect_leading_apev2<R: Read + Seek>(
    reader: &mut R,
    start_offset: u64,
    file_len: u64,
) -> Result<ApeDetectResult, std::io::Error> {
    if file_len.saturating_sub(start_offset) < 32 {
        return Ok(ApeDetectResult::NotPresent);
    }
    let Some(header) = ApeMarker::read_at(reader, start_offset)? else {
        return Ok(ApeDetectResult::NotPresent);
    };
    if header.version != 2000 || !header.has_supported_layout()
        || !header.has(IS_HEADER) || !header.has(HAS_HEADER)
    {
        return Ok(ApeDetectResult::AmbiguousBoundary(
            "Некорректная версия, роль, флаги или зарезервированные поля начального APETAGEX".into(),
        ));
    }
    let has_footer = !header.has(NO_FOOTER);
    let footer_len = if has_footer { 32 } else { 0 };
    let total_len = 32 + header.size;
    if header.size < footer_len || total_len > file_len - start_offset {
        return Ok(ApeDetectResult::AmbiguousBoundary(format!(
            "Некорректная граница начального APEv2 (длина {total_len} Б)"
        )));
    }
    let end_offset = start_offset + total_len;
    let pair_error = if has_footer {
        let Some(footer) = ApeMarker::read_at(reader, end_offset - 32)? else {
            return Ok(ApeDetectResult::AmbiguousBoundary(
                "По расчётному смещению не найден ожидаемый footer начального APEv2".into(),
            ));
        };
        match check_marker_pair(&header, &footer) {
            Ok(error) => error,
            Err(reason) => return Ok(ApeDetectResult::AmbiguousBoundary(reason)),
        }
    } else {
        None
    };

    let block = parse_ape_items(
        reader,
        start_offset,
        total_len,
        start_offset + 32,
        (header.size - footer_len) as usize,
        true,
        has_footer,
        true,
        header.version,
        header.count,
        pair_error,
    )?;
    // A fully parsed item may legitimately end with these bytes as its value.
    if !has_footer && block.items_parse_error.is_some() && header.size >= 32
        && ApeMarker::read_at(reader, end_offset - 32)?.is_some_and(|m| {
            !m.has(IS_HEADER) && m.version == header.version && m.size == header.size
        })
    {
        return Ok(ApeDetectResult::AmbiguousBoundary(
            "Заголовок APEv2 отрицает наличие footer, но соответствующий маркер найден в конце блока".into(),
        ));
    }
    Ok(ApeDetectResult::Valid(block))
}

#[allow(clippy::too_many_arguments)]
fn parse_ape_items<R: Read + Seek>(
    reader: &mut R,
    start_offset: u64,
    total_len: u64,
    items_start: u64,
    items_len: usize,
    has_header: bool,
    has_footer: bool,
    is_leading: bool,
    version: u32,
    item_count: u32,
    mut items_parse_error: Option<String>,
) -> Result<ApeV2Block, std::io::Error> {
    // Compute SHA-256 of the whole block via streaming (don't hold multi-MB binary APE blocks in RAM!)
    let mut hasher = crate::encoding::Sha256Hasher::new();
    super::hash_range(reader, start_offset, total_len, &mut hasher)?;
    let raw_sha256 = hasher.finalize_hex();

    // Parse item headers sequentially and read only bounded value previews.
    let mut replaygain_items = Vec::new();
    let mut other_items = Vec::new();

    let mut pos = 0usize;
    let mut parsed_count = 0u32;
    reader.seek(SeekFrom::Start(items_start))?;

    // Guard against absurd item_count claiming millions of items in a small buffer
    if items_parse_error.is_none() && item_count as usize > items_len / 11 {
        items_parse_error = Some(format!(
            "Число элементов APEv2 ({item_count}) не соответствует размеру тела ({items_len} байт)"
        ));
    } else if items_parse_error.is_none() {
        while parsed_count < item_count {
            if pos + 8 > items_len {
                items_parse_error = Some("Неожиданный конец тела APEv2 при чтении заголовка элемента".into());
                break;
            }
            let mut hdr = [0u8; 8];
            reader.read_exact(&mut hdr)?;
            pos += 8;
            let val_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
            let item_flags = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);

            // Read key bytes up to 0x00 (valid APEv2 keys are 2..=255 bytes in 0x20..=0x7E)
            let mut key_bytes = Vec::new();
            let mut found_nul = false;
            while pos < items_len && key_bytes.len() <= 256 {
                let mut b = [0u8; 1];
                reader.read_exact(&mut b)?;
                pos += 1;
                if b[0] == 0 {
                    found_nul = true;
                    break;
                }
                key_bytes.push(b[0]);
            }
            if !found_nul || key_bytes.len() < 2 || key_bytes.len() > 255 {
                items_parse_error = Some("Некорректный ключ элемента APEv2".into());
                break;
            }
            if !key_bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
                items_parse_error = Some("Ключ элемента APEv2 содержит недопустимые символы".into());
                break;
            }
            let key_str = String::from_utf8(key_bytes).unwrap();

            if pos.checked_add(val_len).map(|e| e > items_len).unwrap_or(true) {
                items_parse_error = Some(format!(
                    "Длина значения элемента APEv2 «{key_str}» ({val_len}) выходит за границы блока"
                ));
                break;
            }

            let val_type = (item_flags >> 1) & 0x03; // 0 = UTF-8 text, 1 = binary, 2 = external locator, 3 = reserved
            if val_type == 3 || item_flags & !0x07 != 0 {
                items_parse_error = Some(format!(
                    "Неподдерживаемые флаги значения у элемента APEv2 «{key_str}»"
                ));
                break;
            }
            let is_binary = val_type == 1;
            let is_external_locator = val_type == 2;

            // Read value (or preview if huge binary item so RAM stays bounded!)
            const PREVIEW_CAP: usize = 4096;
            let read_len = if is_binary { val_len.min(64) } else { val_len.min(PREVIEW_CAP) };
            let mut val_buf = vec![0u8; read_len];
            if read_len > 0 {
                reader.read_exact(&mut val_buf)?;
            }
            if val_len > read_len {
                reader.seek(SeekFrom::Current((val_len - read_len) as i64))?;
            }
            pos += val_len;

            if let Some(canon) = canonical_replaygain_key(&key_str) {
                if !is_binary && !is_external_locator && val_len <= PREVIEW_CAP {
                    if let Ok(text) = std::str::from_utf8(&val_buf) {
                        // APEv2 UTF-8 text item must not have NUL for single ReplayGain value
                        let cleaned = text.trim();
                        if !cleaned.is_empty() && !cleaned.contains('\0') {
                            replaygain_items.push(ApeReplayGainItem {
                                canonical_key: canon.to_string(),
                                original_key: key_str.clone(),
                                value: cleaned.to_string(),
                            });
                            parsed_count += 1;
                            continue;
                        }
                    }
                }
                // Malformed or binary ReplayGain item -> treat as remainder, NOT safe transfer!
                other_items.push(ApeItemSummary {
                    key: key_str,
                    is_binary,
                    is_external_locator,
                    value_preview: if is_binary {
                        format!("<бинарные данные, {val_len} Б>")
                    } else {
                        String::from_utf8_lossy(&val_buf).replace('\0', " | ")
                    },
                    value_len: val_len,
                    is_replaygain: false,
                });
            } else {
                let preview = if is_binary {
                    format!("<бинарные данные, {val_len} Б>")
                } else {
                    match std::str::from_utf8(&val_buf) {
                        Ok(s) => {
                            let joined = s.replace('\0', "; ");
                            if val_len > PREVIEW_CAP {
                                format!("{joined}… ({val_len} Б)")
                            } else {
                                joined
                            }
                        }
                        Err(_) => format!("<некорректный UTF-8, {val_len} Б>"),
                    }
                };
                other_items.push(ApeItemSummary {
                    key: key_str,
                    is_binary,
                    is_external_locator,
                    value_preview: preview,
                    value_len: val_len,
                    is_replaygain: false,
                });
            }

            parsed_count += 1;
        }

        // Check if trailing unparsed bytes remain inside items_len
        if items_parse_error.is_none() && pos != items_len {
            items_parse_error = Some(format!(
                "В теле APEv2 остались неразобранные байты ({} из {items_len})",
                items_len - pos
            ));
        }
    }

    if items_parse_error.is_some() {
        replaygain_items.clear();
        other_items.clear();
    }

    let is_reliably_empty =
        items_parse_error.is_none() && item_count == 0 && items_len == 0;
    let only_replaygain_and_structural = items_parse_error.is_none()
        && other_items.is_empty()
        && !replaygain_items.is_empty();

    Ok(ApeV2Block {
        offset: start_offset,
        len: total_len,
        has_header,
        has_footer,
        is_leading,
        version,
        item_count,
        replaygain_items,
        other_items,
        items_parse_error,
        only_replaygain_and_structural,
        is_reliably_empty,
        raw_sha256,
    })
}

/// Helper to build a valid APEv2 tag block for tests.
pub fn build_apev2_tag(items: &[(&str, &[u8], bool)], with_header: bool) -> Vec<u8> {
    let mut body = Vec::new();
    for (k, v, binary) in items {
        body.extend_from_slice(&(v.len() as u32).to_le_bytes());
        let flags: u32 = if *binary { 1 << 1 } else { 0 };
        body.extend_from_slice(&flags.to_le_bytes());
        body.extend_from_slice(k.as_bytes());
        body.push(0);
        body.extend_from_slice(v);
    }
    let tag_size = (body.len() + 32) as u32;
    let item_count = items.len() as u32;
    let base_flags: u32 = if with_header { 1 << 31 } else { 0 };

    let mut out = Vec::new();
    if with_header {
        out.extend_from_slice(APE_PREAMBLE);
        out.extend_from_slice(&2000u32.to_le_bytes());
        out.extend_from_slice(&tag_size.to_le_bytes());
        out.extend_from_slice(&item_count.to_le_bytes());
        out.extend_from_slice(&(base_flags | (1 << 29)).to_le_bytes());
        out.extend_from_slice(&[0u8; 8]);
    }
    out.extend_from_slice(&body);
    // Footer
    out.extend_from_slice(APE_PREAMBLE);
    out.extend_from_slice(&2000u32.to_le_bytes());
    out.extend_from_slice(&tag_size.to_le_bytes());
    out.extend_from_slice(&item_count.to_le_bytes());
    out.extend_from_slice(&base_flags.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out
}

#[allow(dead_code)]
fn _keep() -> String {
    sha256_hex(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_replaygain_only_apev2() {
        let mut data = vec![0xAA; 100];
        let ape = build_apev2_tag(
            &[
                ("replaygain_track_gain", b"-6.50 dB", false),
                ("REPLAYGAIN_TRACK_PEAK", b"0.981234", false),
                ("ReplayGain_Album_Gain", b"-5.10 dB", false),
                ("REPLAYGAIN_ALBUM_PEAK", b"0.999000", false),
            ],
            true,
        );
        data.extend_from_slice(&ape);
        let len = data.len() as u64;
        let mut cur = Cursor::new(&data);
        match detect_trailing_apev2(&mut cur, 0, len).unwrap() {
            ApeDetectResult::Valid(b) => {
                assert_eq!(b.offset, 100);
                assert_eq!(b.len, ape.len() as u64);
                assert!(b.only_replaygain_and_structural);
                assert_eq!(b.replaygain_items.len(), 4);
                assert_eq!(b.replaygain_items[0].canonical_key, "REPLAYGAIN_TRACK_GAIN");
                assert_eq!(b.replaygain_items[0].value, "-6.50 dB");
            }
            other => panic!("expected valid APEv2, got {other:?}"),
        }
    }

    #[test]
    fn detects_apev2_remainder() {
        let ape = build_apev2_tag(
            &[
                ("REPLAYGAIN_TRACK_GAIN", b"-3.00 dB", false),
                ("Title", b"Some Title", false),
            ],
            false,
        );
        let mut cur = Cursor::new(&ape);
        match detect_trailing_apev2(&mut cur, 0, ape.len() as u64).unwrap() {
            ApeDetectResult::Valid(b) => {
                assert!(!b.only_replaygain_and_structural);
                assert_eq!(b.replaygain_items.len(), 1);
                assert_eq!(b.other_items.len(), 1);
                assert_eq!(b.other_items[0].key, "Title");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
