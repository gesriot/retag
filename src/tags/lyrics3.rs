//! Lyrics3v1 and Lyrics3v2 detection and strict boundary validation.

use crate::encoding::Sha256Hasher;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};

pub const LYRICS_BEGIN: &[u8; 11] = b"LYRICSBEGIN";
pub const LYRICS_V1_END: &[u8; 9] = b"LYRICSEND";
pub const LYRICS_V2_END: &[u8; 9] = b"LYRICS200";
/// Per Lyrics3v1 specification, maximum lyrics text length is 5100 bytes + 11 + 9 = 5120 bytes.
const LYRICS_V1_MAX_TOTAL: u64 = 5120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Lyrics3Version {
    V1,
    V2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lyrics3Block {
    pub version: Lyrics3Version,
    pub offset: u64,
    pub len: u64,
    pub raw_sha256: String,
    pub preview_text: String,
    pub is_truncated_preview: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lyrics3DetectResult {
    NotPresent,
    Valid(Lyrics3Block),
    AmbiguousBoundary(String),
}

/// Detect Lyrics3v2 or Lyrics3v1 ending strictly at `end_offset` (typically right before ID3v1 or EOF).
pub fn detect_trailing_lyrics3<R: Read + Seek>(
    reader: &mut R,
    min_offset: u64,
    end_offset: u64,
) -> Result<Lyrics3DetectResult, std::io::Error> {
    if end_offset < min_offset + 20 {
        return Ok(Lyrics3DetectResult::NotPresent);
    }

    reader.seek(SeekFrom::Start(end_offset - 9))?;
    let mut tail = [0u8; 9];
    reader.read_exact(&mut tail)?;

    if &tail == LYRICS_V2_END {
        // Lyrics3v2: 6 ASCII decimal digits before "LYRICS200" specify length from "LYRICSBEGIN" up to before the 6 digits.
        if end_offset < min_offset + 15 + 11 {
            return Ok(Lyrics3DetectResult::AmbiguousBoundary(
                "Обнаружен маркер LYRICS200 с недостаточной длиной файла".into(),
            ));
        }
        reader.seek(SeekFrom::Start(end_offset - 15))?;
        let mut size_digits = [0u8; 6];
        reader.read_exact(&mut size_digits)?;
        if !size_digits.iter().all(u8::is_ascii_digit) {
            return Ok(Lyrics3DetectResult::AmbiguousBoundary(
                "Некорректный размер блока LYRICS200 (не ASCII-цифры)".into(),
            ));
        }
        let body_len = size_digits.iter().fold(0u64, |size, digit| size * 10 + u64::from(digit - b'0'));
        if body_len < 11 {
            return Ok(Lyrics3DetectResult::AmbiguousBoundary(
                "Размер блока LYRICS200 меньше длины заголовка LYRICSBEGIN".into(),
            ));
        }
        let total_len = body_len + 15;
        if end_offset < min_offset + total_len {
            return Ok(Lyrics3DetectResult::AmbiguousBoundary(
                "Граница блока Lyrics3v2 выходит за допустимые пределы".into(),
            ));
        }
        let start_offset = end_offset - total_len;
        reader.seek(SeekFrom::Start(start_offset))?;
        let mut begin = [0u8; 11];
        reader.read_exact(&mut begin)?;
        if &begin != LYRICS_BEGIN {
            return Ok(Lyrics3DetectResult::AmbiguousBoundary(
                "По расчётному смещению Lyrics3v2 не найден заголовок LYRICSBEGIN".into(),
            ));
        }

        let block = build_block(reader, Lyrics3Version::V2, start_offset, total_len)?;
        return Ok(Lyrics3DetectResult::Valid(block));
    }

    if &tail == LYRICS_V1_END {
        // Lyrics3v1: search backwards within the maximum Lyrics3v1 window (5120 bytes) for LYRICSBEGIN
        let window = (end_offset - min_offset).min(LYRICS_V1_MAX_TOTAL) as usize;
        let scan_start = end_offset - window as u64;
        reader.seek(SeekFrom::Start(scan_start))?;
        let mut buf = vec![0u8; window];
        reader.read_exact(&mut buf)?;

        let matches: Vec<usize> = buf
            .windows(11)
            .enumerate()
            .filter_map(|(i, w)| if w == LYRICS_BEGIN { Some(i) } else { None })
            .collect();
        if matches.is_empty() {
            return Ok(Lyrics3DetectResult::AmbiguousBoundary(
                "Обнаружен маркер LYRICSEND без заголовка LYRICSBEGIN в допустимом диапазоне".into(),
            ));
        }
        if matches.len() > 1 {
            return Ok(Lyrics3DetectResult::AmbiguousBoundary(
                "Неоднозначная граница Lyrics3v1: найдено несколько маркеров LYRICSBEGIN".into(),
            ));
        }
        let start_offset = scan_start + matches[0] as u64;
        let total_len = end_offset - start_offset;
        let block = build_block(reader, Lyrics3Version::V1, start_offset, total_len)?;
        return Ok(Lyrics3DetectResult::Valid(block));
    }

    Ok(Lyrics3DetectResult::NotPresent)
}

fn build_block<R: Read + Seek>(
    reader: &mut R,
    version: Lyrics3Version,
    offset: u64,
    len: u64,
) -> Result<Lyrics3Block, std::io::Error> {
    reader.seek(SeekFrom::Start(offset))?;
    let mut hasher = Sha256Hasher::new();
    const PREVIEW_CAP: usize = 2048;
    let mut preview_bytes = Vec::with_capacity((len as usize).min(PREVIEW_CAP));
    let mut rem = len;
    let mut buf = [0u8; 8192];
    while rem > 0 {
        let want = (rem as usize).min(buf.len());
        reader.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        if preview_bytes.len() < PREVIEW_CAP {
            let take = (PREVIEW_CAP - preview_bytes.len()).min(want);
            preview_bytes.extend_from_slice(&buf[..take]);
        }
        rem -= want as u64;
    }
    let preview_text = String::from_utf8_lossy(&preview_bytes).into_owned();
    Ok(Lyrics3Block {
        version,
        offset,
        len,
        raw_sha256: hasher.finalize_hex(),
        preview_text,
        is_truncated_preview: len as usize > PREVIEW_CAP,
    })
}

/// Helper to construct a valid Lyrics3v2 block for tests.
pub fn build_lyrics3v2(body_after_begin: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(LYRICS_BEGIN);
    out.extend_from_slice(body_after_begin);
    let body_len = out.len();
    out.extend_from_slice(format!("{body_len:06}").as_bytes());
    out.extend_from_slice(LYRICS_V2_END);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn detects_valid_lyrics3v2() {
        let mut data = vec![0x55; 50];
        let l3 = build_lyrics3v2(b"IND00003110LYR00018[00:01]Hello world");
        data.extend_from_slice(&l3);
        let len = data.len() as u64;
        let mut cur = Cursor::new(&data);
        match detect_trailing_lyrics3(&mut cur, 0, len).unwrap() {
            Lyrics3DetectResult::Valid(b) => {
                assert_eq!(b.version, Lyrics3Version::V2);
                assert_eq!(b.offset, 50);
                assert_eq!(b.len, l3.len() as u64);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn detects_corrupted_lyrics3v2_as_ambiguous() {
        let data = b"RANDOM_AUDIO_DATA_000099LYRICS200".to_vec();
        let mut cur = Cursor::new(&data);
        assert!(matches!(
            detect_trailing_lyrics3(&mut cur, 0, data.len() as u64).unwrap(),
            Lyrics3DetectResult::AmbiguousBoundary(_)
        ));
    }
}
