//! Container tag scanner (T2 & T8): detects all leading and trailing tag blocks
//! with strict boundary verification and computes the exact preserved byte range.

pub mod apev2;
pub mod id3v1;
pub mod id3v2;
pub mod lyrics3;
pub mod writer;

use crate::encoding::Sha256Hasher;
use crate::mpeg::{AudioInfo, probe_mp3_audio};
use apev2::{ApeDetectResult, ApeV2Block, detect_leading_apev2, detect_trailing_apev2};
use id3v1::{Id3v1Tag, parse_id3v1};
use id3v2::{Id3v2Block, Id3v2DetectResult, detect_leading_id3v2, detect_trailing_id3v2};
use lyrics3::{Lyrics3Block, Lyrics3DetectResult, detect_trailing_lyrics3};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};

/// Complete parsed container structure of an MP3 file on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedFile {
    pub file_size: u64,
    pub id3v2_blocks: Vec<Id3v2Block>,
    pub id3v1: Option<Id3v1Tag>,
    pub apev2_blocks: Vec<ApeV2Block>,
    pub lyrics3_blocks: Vec<Lyrics3Block>,
    /// Any ambiguous/corrupted tag boundaries detected at leading/trailing edges.
    /// Per T2 & T8: non-empty => file cannot be safely saved (blocks are NEVER cut by guessing).
    pub ambiguous_boundaries: Vec<String>,
    /// Exact preserved byte range `[preserved_start .. preserved_start + preserved_len]`.
    pub preserved_start: u64,
    pub preserved_len: u64,
    /// Exact SHA-256 of ALL external tag regions (`[0..preserved_start]` + `[preserved_end..file_size]`)
    /// plus exact layout coordinates (`file_size`, `preserved_start`, `preserved_len`).
    /// Used to prove that background snapshot hashing sees the EXACT same tag version as Phase-1 indexing (T8).
    pub tag_regions_sha256: String,
    /// SHA-256 of leading 8 KiB + trailing 8 KiB of the preserved region, anchored at Phase-1 scan time.
    pub preserved_edges_sha256: String,
    /// Detected MP3 (MPEG Layer III) audio properties inside the preserved region.
    pub audio_info: Option<AudioInfo>,
}

impl ScannedFile {
    pub fn has_any_blocks(&self) -> bool {
        !self.id3v2_blocks.is_empty()
            || self.id3v1.is_some()
            || !self.apev2_blocks.is_empty()
            || !self.lyrics3_blocks.is_empty()
    }

    pub fn has_only_reliably_empty_blocks(&self) -> bool {
        if !self.has_any_blocks() || !self.ambiguous_boundaries.is_empty() {
            return false;
        }
        let all_v2_empty = self.id3v2_blocks.iter().all(|b| b.is_reliably_empty);
        let v1_empty = self
            .id3v1
            .as_ref()
            .map(|t| t.is_reliably_empty)
            .unwrap_or(true);
        let ape_empty = self.apev2_blocks.iter().all(|b| b.is_reliably_empty);
        let lyrics_empty = self.lyrics3_blocks.is_empty();
        all_v2_empty && v1_empty && ape_empty && lyrics_empty
    }
}

/// Scan an open MP3 file for all leading/trailing tag blocks and probe MP3 audio presence.
/// Does NOT load the audio or large embedded images into memory.
pub fn scan_mp3_file<R: Read + Seek>(reader: &mut R) -> Result<ScannedFile, std::io::Error> {
    let file_size = reader.seek(SeekFrom::End(0))?;

    let mut id3v2_blocks = Vec::new();
    let mut id3v1 = None;
    let mut apev2_blocks = Vec::new();
    let mut lyrics3_blocks = Vec::new();
    let mut ambiguous_boundaries = Vec::new();

    // 1. Leading blocks starting consecutively from offset 0
    let mut leading_end = 0u64;
    loop {
        match detect_leading_id3v2(reader, leading_end, file_size)? {
            Id3v2DetectResult::Valid(block) => {
                leading_end += block.total_len;
                id3v2_blocks.push(block);
                continue;
            }
            Id3v2DetectResult::AmbiguousBoundary(msg) => {
                ambiguous_boundaries.push(msg);
                break;
            }
            Id3v2DetectResult::NotPresent => {}
        }
        match detect_leading_apev2(reader, leading_end, file_size)? {
            ApeDetectResult::Valid(block) => {
                leading_end += block.len;
                apev2_blocks.push(block);
                continue;
            }
            ApeDetectResult::AmbiguousBoundary(msg) => {
                ambiguous_boundaries.push(msg);
                break;
            }
            ApeDetectResult::NotPresent => break,
        }
    }

    // A TAG signature is weaker than a corroborated block spanning the same bytes.
    // Only compare the two legal outer boundaries: EOF and just before an EOF ID3v1.
    let mut trailing_start = file_size;
    let mut probed = None;
    if file_size - leading_end >= 128 {
        let v1_offset = file_size - 128;
        reader.seek(SeekFrom::Start(v1_offset))?;
        let mut tail = [0u8; 128];
        reader.read_exact(&mut tail)?;
        if let Some(v1) = parse_id3v1(&tail, v1_offset) {
            match probe_trailing_tag(reader, leading_end, file_size, Some(&tail))? {
                TrailingTagProbe::Absent => {
                    id3v1 = Some(v1);
                    trailing_start = v1_offset;
                }
                TrailingTagProbe::Found(tag) => {
                    // A second verified block ending at TAG independently supports the ID3v1
                    // layout. An entire trailer inside the candidate ID3v1 cannot settle it either.
                    let before_v1 = probe_trailing_tag(reader, leading_end, v1_offset, None)?;
                    if let TrailingTagProbe::Found(other) = before_v1 {
                        probed = Some(TrailingTagProbe::Ambiguous(format!(
                            "Пересекающиеся разметки хвоста – {} [{}..{file_size}) и {} [{}..{v1_offset}) с ID3v1 [{v1_offset}..{file_size})",
                            tag.label(), tag.offset(), other.label(), other.offset()
                        )));
                    } else if tag.offset() >= v1_offset {
                        probed = Some(TrailingTagProbe::Ambiguous(format!(
                            "{} [{}..{file_size}) целиком внутри возможного ID3v1 [{v1_offset}..{file_size})",
                            tag.label(), tag.offset()
                        )));
                    } else {
                        probed = Some(TrailingTagProbe::Found(tag));
                    }
                }
                TrailingTagProbe::Ambiguous(reason) => {
                    probed = Some(TrailingTagProbe::Ambiguous(format!(
                        "Метка TAG у смещения {v1_offset} пересекается с возможным хвостовым блоком. {reason}"
                    )));
                }
            }
        }
    }
    loop {
        let probe = match probed.take() {
            Some(probe) => probe,
            None => probe_trailing_tag(reader, leading_end, trailing_start, None)?,
        };
        let tag = match probe {
            TrailingTagProbe::Absent => break,
            TrailingTagProbe::Ambiguous(reason) => {
                ambiguous_boundaries.push(reason);
                break;
            }
            TrailingTagProbe::Found(tag) => tag,
        };
        trailing_start = tag.offset();
        match tag {
            TrailingTag::Id3(block) => id3v2_blocks.push(block),
            TrailingTag::Ape(block) => apev2_blocks.push(block),
            TrailingTag::Lyrics(block) => lyrics3_blocks.push(block),
        }
    }

    // Sort ID3v2 blocks by byte offset so priority tie-breaking (smaller offset first) is natural
    id3v2_blocks.sort_by_key(|b| b.offset);
    apev2_blocks.sort_by_key(|b| b.offset);
    lyrics3_blocks.sort_by_key(|b| b.offset);

    let preserved_len = trailing_start.saturating_sub(leading_end);
    let audio_info = probe_mp3_audio(reader, leading_end, trailing_start)?;

    let tag_regions_sha256 =
        compute_tag_regions_sha256(reader, file_size, leading_end, trailing_start)?;
    let preserved_edges_sha256 =
        compute_preserved_edges_sha256(reader, leading_end, preserved_len)?;

    Ok(ScannedFile {
        file_size,
        id3v2_blocks,
        id3v1,
        apev2_blocks,
        lyrics3_blocks,
        ambiguous_boundaries,
        preserved_start: leading_end,
        preserved_len,
        tag_regions_sha256,
        preserved_edges_sha256,
        audio_info,
    })
}

enum TrailingTag {
    Id3(Id3v2Block),
    Ape(ApeV2Block),
    Lyrics(Lyrics3Block),
}

impl TrailingTag {
    fn offset(&self) -> u64 {
        match self {
            Self::Id3(block) => block.offset,
            Self::Ape(block) => block.offset,
            Self::Lyrics(block) => block.offset,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Id3(_) => "ID3v2.4",
            Self::Ape(_) => "APEv2",
            Self::Lyrics(_) => "Lyrics3",
        }
    }
}

enum TrailingTagProbe {
    Absent,
    Found(TrailingTag),
    Ambiguous(String),
}

fn probe_trailing_tag<R: Read + Seek>(
    reader: &mut R,
    min_offset: u64,
    end_offset: u64,
    v1_tail: Option<&[u8; 128]>,
) -> std::io::Result<TrailingTagProbe> {
    // A marker followed by ordinary text in the fixed ID3v1 fields does not
    // corroborate an invalid binary descriptor. A fully valid trailer still counts.
    let is_v1_text = |range: std::ops::Range<usize>| {
        v1_tail.is_some_and(|tail| tail[range].iter().all(|&byte| (b' '..=b'~').contains(&byte)))
    };
    let mut reasons = Vec::new();
    match detect_trailing_id3v2(reader, min_offset, end_offset)? {
        Id3v2DetectResult::Valid(block) => return Ok(TrailingTagProbe::Found(TrailingTag::Id3(block))),
        Id3v2DetectResult::AmbiguousBoundary(reason) if !is_v1_text(121..125) => reasons.push(reason),
        _ => {}
    }
    match detect_trailing_apev2(reader, min_offset, end_offset)? {
        ApeDetectResult::Valid(block) => return Ok(TrailingTagProbe::Found(TrailingTag::Ape(block))),
        ApeDetectResult::AmbiguousBoundary(reason) if !is_v1_text(104..112) => reasons.push(reason),
        _ => {}
    }
    match detect_trailing_lyrics3(reader, min_offset, end_offset)? {
        Lyrics3DetectResult::Valid(block) => return Ok(TrailingTagProbe::Found(TrailingTag::Lyrics(block))),
        Lyrics3DetectResult::AmbiguousBoundary(reason) => reasons.push(reason),
        Lyrics3DetectResult::NotPresent => {}
    }
    if reasons.is_empty() {
        Ok(TrailingTagProbe::Absent)
    } else {
        Ok(TrailingTagProbe::Ambiguous(reasons.join(" · ")))
    }
}

/// Stream-hash `[0..preserved_start]` and `[trailing_start..file_size]` together with layout bounds.
pub fn compute_tag_regions_sha256<R: Read + Seek>(
    reader: &mut R,
    file_size: u64,
    preserved_start: u64,
    trailing_start: u64,
) -> Result<String, std::io::Error> {
    let mut h = Sha256Hasher::new();
    h.update(&file_size.to_le_bytes());
    h.update(&preserved_start.to_le_bytes());
    h.update(&trailing_start.to_le_bytes());
    hash_range(reader, 0, preserved_start, &mut h)?;
    hash_range(
        reader,
        trailing_start,
        file_size.saturating_sub(trailing_start),
        &mut h,
    )?;
    Ok(h.finalize_hex())
}

/// Hash the first 8 KiB and last 8 KiB of the preserved region so even tag-free layout shifts
/// or audio-prefix edits are immediately detected between indexing and snapshotting.
pub fn compute_preserved_edges_sha256<R: Read + Seek>(
    reader: &mut R,
    preserved_start: u64,
    preserved_len: u64,
) -> Result<String, std::io::Error> {
    const EDGE: u64 = 8192;
    let mut h = Sha256Hasher::new();
    h.update(&preserved_start.to_le_bytes());
    h.update(&preserved_len.to_le_bytes());
    if preserved_len <= EDGE * 2 {
        hash_range(reader, preserved_start, preserved_len, &mut h)?;
    } else {
        hash_range(reader, preserved_start, EDGE, &mut h)?;
        hash_range(
            reader,
            preserved_start + preserved_len - EDGE,
            EDGE,
            &mut h,
        )?;
    }
    Ok(h.finalize_hex())
}

fn hash_range<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    mut len: u64,
    hasher: &mut Sha256Hasher,
) -> Result<(), std::io::Error> {
    if len == 0 {
        return Ok(());
    }
    reader.seek(SeekFrom::Start(start))?;
    let mut buf = [0u8; 16_384];
    while len > 0 {
        let want = (len as usize).min(buf.len());
        reader.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        len -= want as u64;
    }
    Ok(())
}
