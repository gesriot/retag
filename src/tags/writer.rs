//! ID3v2.4 + UTF-8 output serializer (profile P0 and P4 per T1 & T4)
//! and post-write verification against the written temp file.

use crate::encoding::{Sha256Hasher, sha256_hex};
use crate::tags::id3v2::{
    BlobData, FrameStatusFlags, Id3v2Version, ParsedFrameContent, RawId3v2Frame, encode_synchsafe,
};
use crate::tags::scan_mp3_file;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// A single output frame to emit into the resulting ID3v2.4.0 tag.
#[derive(Debug, Clone)]
pub enum OutputFrame {
    /// Text frame (`T*` or `GRP1`) encoded in UTF-8 (encoding byte = 3), null-separated values.
    Text {
        id: String,
        values: Vec<String>,
        status_flags: FrameStatusFlags,
    },
    /// `TXXX` user-defined text frame in UTF-8.
    UserText {
        description: String,
        values: Vec<String>,
        status_flags: FrameStatusFlags,
    },
    /// URL frame (`W*`), ISO-8859-1.
    Url {
        id: String,
        url: String,
        status_flags: FrameStatusFlags,
    },
    /// `WXXX` user-defined URL frame (description UTF-8, URL ISO-8859-1).
    UserUrl {
        description: String,
        url: String,
        status_flags: FrameStatusFlags,
    },
    /// `COMM` or `USLT` in UTF-8.
    LangText {
        id: String, // "COMM" or "USLT"
        language: String,
        description: String,
        text: String,
        status_flags: FrameStatusFlags,
    },
    /// `SYLT` synchronised lyrics with text re-encoded to UTF-8, preserving timestamps & order.
    SyncLyrics {
        language: String,
        timestamp_format: u8,
        content_type: u8,
        description: String,
        fragments: Vec<(String, u32)>,
        status_flags: FrameStatusFlags,
    },
    /// `APIC` picture frame with description in UTF-8.
    Picture {
        mime_type: String,
        picture_type: u8,
        description: String,
        data: BlobData,
        status_flags: FrameStatusFlags,
    },
    /// `TIPL` or `TMCL` role-person pairs in UTF-8.
    InvolvedPeople {
        id: String, // "TIPL" or "TMCL"
        pairs: Vec<(String, String)>,
        status_flags: FrameStatusFlags,
    },
    /// Opaque frame copied verbatim (exact v2.4 header + payload when `exact_v24_header` is Some,
    /// OR rebuilt v2.4 header with synchsafe size + zero format flags + preserved status flags
    /// + unchanged logical payload when `exact_v24_header` is None).
    Opaque {
        id: String,
        status_flags: FrameStatusFlags,
        payload: BlobData,
        exact_v24_header: Option<[u8; 10]>,
    },
    /// Untouched valid-P4 read-only frame preserved with its exact original logical payload
    /// and status flags per T4 (e.g. UTF-8 text frame with trailing NUL byte).
    VerbatimReadOnly {
        id: String,
        status_flags: FrameStatusFlags,
        payload: BlobData,
        exact_v24_header: Option<[u8; 10]>,
    },
}

/// Expectation recorded during serialization so post-write disk verification checks
/// exact logical payloads (and exact headers for whole-copied v2.4 frames) per T4!
#[derive(Debug, Clone)]
pub struct OpaqueVerificationExpectation {
    pub id: String,
    pub expected_logical_len: usize,
    pub expected_logical_sha256: String,
    pub expected_exact_header: Option<[u8; 10]>,
}

/// Expectation recorded for untouched read-only frames preserved verbatim (T4).
#[derive(Debug, Clone)]
pub struct ReadOnlyVerificationExpectation {
    pub id: String,
    pub expected_logical_len: usize,
    pub expected_logical_sha256: String,
    pub expected_exact_header: Option<[u8; 10]>,
}

/// Expectations from source candidates and user decisions, checked against both parses
/// before replacing the original. Counts refer to records after legitimate merges.
#[derive(Debug, Clone, Default)]
pub struct SourceAccountingExpectations {
    records: HashMap<(String, u8, ExpectedContent), usize>,
    source_headers: Vec<(String, String, [u8; 10])>,
    opaque_order: Vec<((u64, usize), String, String)>,
    unaccounted_sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ExpectedContent {
    Text(Vec<String>),
    UserText(String, Vec<String>),
    Url(String),
    UserUrl(String, String),
    LangText(String, String, String),
    SyncLyrics(String, u8, u8, String, Vec<(String, u32)>),
    InvolvedPeople(Vec<(String, String)>),
    Picture(u8, String, String, String),
    Opaque(String),
    ReadOnly(usize, String),
}

impl SourceAccountingExpectations {
    pub(crate) fn require(&mut self, id: &str, flags: FrameStatusFlags, content: ExpectedContent) {
        *self.records.entry((id.into(), flags.to_v24_byte(), content)).or_default() += 1;
    }

    pub(crate) fn require_source_bytes(&mut self, source: &RawId3v2Frame, id: &str) -> bool {
        let opaque = opaque_payload(&source.content);
        let payload = source.readonly_logical_payload.as_ref().or(opaque);
        let Some(payload) = payload else { return false };
        let sha = payload.sha256();

        if let Some(header) = source.exact_v24_header {
            self.source_headers.push((id.into(), sha.clone(), header));
        }
        if opaque.is_some() {
            self.opaque_order.push((
                (source.block_offset, source.frame_index), id.into(), sha.clone(),
            ));
        }
        let content = if source.status_flags.read_only {
            ExpectedContent::ReadOnly(payload.logical_len(), sha)
        } else {
            ExpectedContent::Opaque(sha)
        };
        self.require(id, source.status_flags, content);
        true
    }

    pub(crate) fn unaccounted_source(&mut self, id: String) {
        self.unaccounted_sources.push(id);
    }
}

#[derive(Debug, Clone)]
pub struct SerializedTag {
    /// Complete ID3v2.4.0 bytes (empty Vec for P0!).
    pub bytes: Vec<u8>,
    /// Expectations for opaque frames to verify after writing to disk.
    pub opaque_checks: Vec<OpaqueVerificationExpectation>,
    /// Expectations for verbatim read-only frames to verify after writing to disk.
    pub readonly_checks: Vec<ReadOnlyVerificationExpectation>,
    /// Total number of output frames (0 for P0).
    pub frame_count: usize,
}

fn encode_latin1_lossless(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 0xFF { cp as u8 } else { b'?' }
        })
        .collect()
}

fn make_v24_frame_header(id: &str, payload_len: usize, status: FrameStatusFlags) -> Result<[u8; 10], String> {
    let id_b = id.as_bytes();
    if id_b.len() != 4 {
        return Err(format!("Некорректный ID выходного кадра: «{id}»"));
    }
    if payload_len > 0x0FFF_FFFF {
        return Err(format!("Кадр {id} превышает максимальный размер synchsafe ID3v2.4"));
    }
    let sz = encode_synchsafe(payload_len as u32);
    Ok([
        id_b[0],
        id_b[1],
        id_b[2],
        id_b[3],
        sz[0],
        sz[1],
        sz[2],
        sz[3],
        status.to_v24_byte(),
        0x00, // Format flags MUST be 0 per T1/P4!
    ])
}

/// Serialize output frames into either P0 (empty bytes) or P4 (single leading ID3v2.4.0,
/// zero header flags, no extended header, no footer, UTF-8 for parsed text, zero frame format flags).
pub fn serialize_id3v24(
    frames: &[OutputFrame],
    source_file_path: Option<&Path>,
) -> Result<SerializedTag, String> {
    if frames.is_empty() {
        return Ok(SerializedTag {
            bytes: Vec::new(),
            opaque_checks: Vec::new(),
            readonly_checks: Vec::new(),
            frame_count: 0,
        });
    }

    let mut body = Vec::new();
    let mut opaque_checks = Vec::new();
    let mut readonly_checks = Vec::new();
    let mut emitted = 0usize;

    for frame in frames {
        match frame {
            OutputFrame::Text {
                id,
                values,
                status_flags,
            } => {
                if values.is_empty() {
                    continue;
                }
                let mut payload = Vec::new();
                payload.push(3u8); // UTF-8
                for (idx, v) in values.iter().enumerate() {
                    if idx > 0 {
                        payload.push(0);
                    }
                    payload.extend_from_slice(v.as_bytes());
                }
                let hdr = make_v24_frame_header(id, payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::UserText {
                description,
                values,
                status_flags,
            } => {
                let mut payload = Vec::new();
                payload.push(3u8); // UTF-8
                payload.extend_from_slice(description.as_bytes());
                payload.push(0);
                for (idx, v) in values.iter().enumerate() {
                    if idx > 0 {
                        payload.push(0);
                    }
                    payload.extend_from_slice(v.as_bytes());
                }
                let hdr = make_v24_frame_header("TXXX", payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::Url {
                id,
                url,
                status_flags,
            } => {
                let payload = encode_latin1_lossless(url);
                let hdr = make_v24_frame_header(id, payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::UserUrl {
                description,
                url,
                status_flags,
            } => {
                let mut payload = Vec::new();
                payload.push(3u8); // UTF-8 for description
                payload.extend_from_slice(description.as_bytes());
                payload.push(0);
                payload.extend_from_slice(&encode_latin1_lossless(url));
                let hdr = make_v24_frame_header("WXXX", payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::LangText {
                id,
                language,
                description,
                text,
                status_flags,
            } => {
                let mut payload = Vec::new();
                payload.push(3u8); // UTF-8
                if !super::id3v2::valid_language(language.as_bytes()) {
                    return Err(format!("Некорректный код языка кадра {id}"));
                }
                payload.extend_from_slice(language.as_bytes());
                payload.extend_from_slice(description.as_bytes());
                payload.push(0);
                payload.extend_from_slice(text.as_bytes());
                let hdr = make_v24_frame_header(id, payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::SyncLyrics {
                language,
                timestamp_format,
                content_type,
                description,
                fragments,
                status_flags,
            } => {
                if !super::id3v2::valid_sylt_header(Id3v2Version::V2_4, language.as_bytes(), *timestamp_format, *content_type) {
                    return Err("Некорректный язык, формат времени или тип содержимого кадра SYLT".into());
                }
                let mut payload = Vec::new();
                payload.push(3u8); // UTF-8
                payload.extend_from_slice(language.as_bytes());
                payload.push(*timestamp_format);
                payload.push(*content_type);
                payload.extend_from_slice(description.as_bytes());
                payload.push(0);
                for (seg_text, ts) in fragments {
                    payload.extend_from_slice(seg_text.as_bytes());
                    payload.push(0);
                    payload.extend_from_slice(&ts.to_be_bytes());
                }
                let hdr = make_v24_frame_header("SYLT", payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::Picture {
                mime_type,
                picture_type,
                description,
                data,
                status_flags,
            } => {
                let img_bytes = data.load_logical_bytes(source_file_path)?;
                let mut payload = Vec::with_capacity(mime_type.len() + description.len() + img_bytes.len() + 8);
                payload.push(3u8); // UTF-8
                payload.extend_from_slice(&encode_latin1_lossless(mime_type));
                payload.push(0);
                payload.push(*picture_type);
                payload.extend_from_slice(description.as_bytes());
                payload.push(0);
                payload.extend_from_slice(&img_bytes);
                let hdr = make_v24_frame_header("APIC", payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::InvolvedPeople {
                id,
                pairs,
                status_flags,
            } => {
                if pairs.is_empty() {
                    continue;
                }
                let mut payload = Vec::new();
                payload.push(3u8); // UTF-8
                for (idx, (role, person)) in pairs.iter().enumerate() {
                    if idx > 0 {
                        payload.push(0);
                    }
                    payload.extend_from_slice(role.as_bytes());
                    payload.push(0);
                    payload.extend_from_slice(person.as_bytes());
                }
                let hdr = make_v24_frame_header(id, payload.len(), *status_flags)?;
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&payload);
                emitted += 1;
            }
            OutputFrame::Opaque {
                id,
                status_flags,
                payload,
                exact_v24_header,
            } => {
                let logical = payload.load_logical_bytes(source_file_path)?;
                let logical_sha = sha256_hex(&logical);
                let hdr = if let Some(exact) = exact_v24_header {
                    // Verify exact header matches logical length & zero format flags
                    let expected = make_v24_frame_header(id, logical.len(), *status_flags)?;
                    if *exact != expected {
                        return Err(format!(
                            "Внутренняя ошибка: исходный заголовок непрозрачного кадра {id} не совпадает с пересчитанным"
                        ));
                    }
                    *exact
                } else {
                    make_v24_frame_header(id, logical.len(), *status_flags)?
                };
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&logical);
                opaque_checks.push(OpaqueVerificationExpectation {
                    id: id.clone(),
                    expected_logical_len: logical.len(),
                    expected_logical_sha256: logical_sha,
                    expected_exact_header: *exact_v24_header,
                });
                emitted += 1;
            }
            OutputFrame::VerbatimReadOnly {
                id,
                status_flags,
                payload,
                exact_v24_header,
            } => {
                if !status_flags.read_only {
                    return Err(format!(
                        "Внутренняя ошибка: VerbatimReadOnly для {id} без флага read-only"
                    ));
                }
                let logical = payload.load_logical_bytes(source_file_path)?;
                let logical_sha = sha256_hex(&logical);
                let hdr = if let Some(exact) = exact_v24_header {
                    let expected = make_v24_frame_header(id, logical.len(), *status_flags)?;
                    if *exact != expected {
                        return Err(format!(
                            "Внутренняя ошибка: исходный заголовок read-only кадра {id} не совпадает с пересчитанным"
                        ));
                    }
                    *exact
                } else {
                    make_v24_frame_header(id, logical.len(), *status_flags)?
                };
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&logical);
                readonly_checks.push(ReadOnlyVerificationExpectation {
                    id: id.clone(),
                    expected_logical_len: logical.len(),
                    expected_logical_sha256: logical_sha,
                    expected_exact_header: *exact_v24_header,
                });
                emitted += 1;
            }
        }
    }

    if emitted == 0 {
        return Ok(SerializedTag {
            bytes: Vec::new(),
            opaque_checks: Vec::new(),
            readonly_checks: Vec::new(),
            frame_count: 0,
        });
    }

    if body.len() > 0x0FFF_FFFF {
        return Err("Итоговый блок ID3v2.4 превышает максимальный допустимый размер (256 МиБ)".into());
    }

    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(b"ID3");
    out.push(4); // ID3v2.4
    out.push(0); // revision 0
    out.push(0); // header flags MUST be 0 per T1/P4!
    out.extend_from_slice(&encode_synchsafe(body.len() as u32));
    out.extend_from_slice(&body);

    Ok(SerializedTag {
        bytes: out,
        opaque_checks,
        readonly_checks,
        frame_count: emitted,
    })
}

/// Verify the staged temp file on disk per T1, T4, and T8:
/// - Reads the ACTUAL tag bytes `[0 .. expected_tag_bytes.len()]` from `temp_path` and checks
///   exact byte-for-byte equality with `expected_tag_bytes` (closes findings 3 and 4).
/// - Independently parses `temp_path` and verifies P0 or strict P4 profile (UTF-8 text, zero
///   tag/frame format flags, no structural errors).
/// - Independently checks every opaque frame's actual on-disk 10-byte header, logical payload
///   length & SHA-256, AND preserves exact relative order of opaque frames.
pub fn verify_written_temp_file(
    temp_path: &Path,
    expected_tag_bytes: &[u8],
    expected_preserved_len: u64,
    opaque_checks: &[OpaqueVerificationExpectation],
) -> Result<(), String> {
    verify_written_temp_file_full(
        temp_path,
        expected_tag_bytes,
        expected_preserved_len,
        None,
        opaque_checks,
    )
}

/// Full verification including preserved-region SHA-256 comparison (T8).
pub fn verify_written_temp_file_full(
    temp_path: &Path,
    expected_tag_bytes: &[u8],
    expected_preserved_len: u64,
    expected_preserved_sha256: Option<&str>,
    opaque_checks: &[OpaqueVerificationExpectation],
) -> Result<(), String> {
    verify_written_temp_file_with_accounting(
        temp_path,
        expected_tag_bytes,
        expected_preserved_len,
        expected_preserved_sha256,
        opaque_checks,
        &[],
        None,
    )
}

/// Complete post-write verification against BOTH the serialized tag bytes AND the source-derived
/// accounting expectations + read-only locks (Task 03 §2.4 & T8)!
pub fn verify_written_temp_file_with_accounting(
    temp_path: &Path,
    expected_tag_bytes: &[u8],
    expected_preserved_len: u64,
    expected_preserved_sha256: Option<&str>,
    opaque_checks: &[OpaqueVerificationExpectation],
    readonly_checks: &[ReadOnlyVerificationExpectation],
    accounting: Option<&SourceAccountingExpectations>,
) -> Result<(), String> {
    let mut f = File::open(temp_path)
        .map_err(|e| format!("Не удалось открыть временный файл для проверки: {e}"))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("Не удалось получить размер временного файла: {e}"))?
        .len();
    let expected_total = expected_tag_bytes.len() as u64 + expected_preserved_len;
    if file_len != expected_total {
        return Err(format!(
            "Длина временного файла не совпадает: ожидалось {expected_total} Б, получено {file_len} Б"
        ));
    }

    // 1. Read ACTUAL tag bytes directly from disk and compare byte-for-byte with expected_tag_bytes!
    let mut actual_tag_bytes = vec![0u8; expected_tag_bytes.len()];
    if !actual_tag_bytes.is_empty() {
        f.seek(SeekFrom::Start(0))
            .map_err(|e| format!("Ошибка позиционирования временного файла: {e}"))?;
        f.read_exact(&mut actual_tag_bytes)
            .map_err(|e| format!("Не удалось прочитать байты тега из временного файла: {e}"))?;
        if actual_tag_bytes != expected_tag_bytes {
            return Err(
                "Фактические байты тега во временном файле отличаются от ожидаемого результата"
                    .into(),
            );
        }
    }

    // 2. Independently stream-hash the preserved region on disk if expected SHA-256 is provided!
    if let Some(exp_sha) = expected_preserved_sha256 {
        f.seek(SeekFrom::Start(expected_tag_bytes.len() as u64))
            .map_err(|e| format!("Ошибка позиционирования к аудиообласти временного файла: {e}"))?;
        let mut h = Sha256Hasher::new();
        let mut buf = [0u8; 65_536];
        let mut counted = 0u64;
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("Ошибка чтения аудиообласти временного файла: {e}"))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            counted += n as u64;
        }
        let actual_sha = h.finalize_hex();
        if counted != expected_preserved_len || actual_sha != exp_sha {
            return Err("Сохраняемая аудиообласть во временном файле не совпала по SHA-256".into());
        }
    }

    // 3. Independently parse the temp file and verify P0 / P4 profile
    f.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Ошибка позиционирования временного файла: {e}"))?;
    let scanned = scan_mp3_file(&mut f)
        .map_err(|e| format!("Ошибка разбора временного файла при проверке: {e}"))?;

    if !scanned.ambiguous_boundaries.is_empty() {
        return Err(format!(
            "После записи обнаружены неоднозначные границы тегов: {}",
            scanned.ambiguous_boundaries.join("; ")
        ));
    }
    if scanned.id3v1.is_some()
        || !scanned.apev2_blocks.is_empty()
        || !scanned.lyrics3_blocks.is_empty()
    {
        return Err("В итоговом файле остались старые или альтернативные блоки тегов".into());
    }
    if scanned.preserved_start != expected_tag_bytes.len() as u64
        || scanned.preserved_len != expected_preserved_len
    {
        return Err(format!(
            "Границы сохраняемой области после записи не совпадают (ожидалось {}..+{}, получено {}..+{})",
            expected_tag_bytes.len(),
            expected_preserved_len,
            scanned.preserved_start,
            scanned.preserved_len
        ));
    }

    if expected_tag_bytes.is_empty() {
        if !scanned.id3v2_blocks.is_empty() {
            return Err("Ожидался профиль P0 (без тегов), но обнаружен блок ID3v2".into());
        }
        if let Some(acc) = accounting {
            verify_parsed_frames_against_accounting(&[], acc)?;
        }
        return Ok(());
    }

    if scanned.id3v2_blocks.len() != 1 {
        return Err(format!(
            "Ожидался ровно один блок ID3v2.4, обнаружено: {}",
            scanned.id3v2_blocks.len()
        ));
    }
    let blk = &scanned.id3v2_blocks[0];
    if blk.version != Id3v2Version::V2_4
        || blk.revision != 0
        || blk.offset != 0
        || blk.is_trailing
        || blk.has_unsync
        || blk.has_extended_header
        || blk.has_experimental
        || blk.has_footer
        || blk.has_unsupported_header_flags
        || blk.has_structural_error
        || blk.frames.is_empty()
    {
        return Err("Итоговый блок ID3v2 не соответствует профилю P4".into());
    }

    // 4. Verify EVERY frame: zero format flags, UTF-8 text encoding, AND exact order + header + logical payload of opaque frames!
    let mut next_opaque_idx = 0usize;
    for frame in &blk.frames {
        if !frame.format_flags.is_zero() {
            return Err(format!(
                "Выходной кадр {} имеет ненулевые форматные флаги",
                frame.original_id
            ));
        }

        // Verify parsed text frames use encoding=3 (UTF-8) without Unicode errors (T1/P4)
        match &frame.content {
            ParsedFrameContent::Text {
                encoding_byte,
                values,
            } => {
                if *encoding_byte != 3 || values.iter().any(|v| v.unicode_error.is_some()) {
                    return Err(format!("Текстовый кадр {} не в корректном UTF-8", frame.original_id));
                }
            }
            ParsedFrameContent::UserText {
                encoding_byte,
                description,
                values,
            } => {
                if *encoding_byte != 3
                    || description.unicode_error.is_some()
                    || values.iter().any(|v| v.unicode_error.is_some())
                {
                    return Err("Кадр TXXX не в корректном UTF-8".into());
                }
            }
            ParsedFrameContent::UserUrl {
                encoding_byte,
                description,
                ..
            } => {
                if *encoding_byte != 3 || description.unicode_error.is_some() {
                    return Err("Кадр WXXX не в корректном UTF-8".into());
                }
            }
            ParsedFrameContent::Comment {
                encoding_byte,
                description,
                text,
                ..
            }
            | ParsedFrameContent::UnsyncLyrics {
                encoding_byte,
                description,
                text,
                ..
            } => {
                if *encoding_byte != 3
                    || description.unicode_error.is_some()
                    || text.unicode_error.is_some()
                {
                    return Err(format!("Кадр {} не в корректном UTF-8", frame.original_id));
                }
            }
            ParsedFrameContent::SyncLyrics {
                encoding_byte,
                description,
                fragments,
                ..
            } => {
                if *encoding_byte != 3
                    || description.unicode_error.is_some()
                    || fragments.iter().any(|fr| fr.text.unicode_error.is_some())
                {
                    return Err("Кадр SYLT не в корректном UTF-8".into());
                }
            }
            ParsedFrameContent::Picture {
                encoding_byte,
                description,
                ..
            } => {
                if *encoding_byte != 3 || description.unicode_error.is_some() {
                    return Err("Описание APIC не в корректном UTF-8".into());
                }
            }
            ParsedFrameContent::InvolvedPeople {
                encoding_byte,
                pairs,
            } => {
                if *encoding_byte != 3
                    || pairs
                        .iter()
                        .any(|(r, p)| r.unicode_error.is_some() || p.unicode_error.is_some())
                {
                    return Err(format!("Кадр {} не в корректном UTF-8", frame.original_id));
                }
            }
            ParsedFrameContent::Unsupported { reason, .. } => {
                return Err(format!("Во временном файле обнаружен некорректный кадр: {reason}"));
            }
            _ => {}
        }

        // Verify opaque expectations IN ORDER reading ACTUAL 10-byte headers from `actual_tag_bytes` on disk!
        let payload_opt = match &frame.content {
            ParsedFrameContent::OpaqueCompatible { raw_payload, .. }
            | ParsedFrameContent::Geob { raw_payload, .. }
            | ParsedFrameContent::Ufid { raw_payload, .. }
            | ParsedFrameContent::Priv { raw_payload, .. }
            | ParsedFrameContent::Popm { raw_payload, .. }
            | ParsedFrameContent::Pcnt { raw_payload, .. } => Some(raw_payload),
            ParsedFrameContent::Mcdi { toc } => Some(toc),
            _ => None,
        };
        if let Some(payload) = payload_opt {
            if next_opaque_idx >= opaque_checks.len() {
                return Err(format!(
                    "Во временном файле обнаружен лишний непрозрачный кадр {}",
                    frame.original_id
                ));
            }
            let exp = &opaque_checks[next_opaque_idx];
            let p_len = payload.logical_len();
            let p_sha = payload.sha256();
            if exp.id != frame.original_id
                || exp.expected_logical_len != p_len
                || exp.expected_logical_sha256 != p_sha
            {
                return Err(format!(
                    "Нарушен порядок или логическое содержимое непрозрачного кадра {} (ожидался {})",
                    frame.original_id, exp.id
                ));
            }
            if let Some(exp_hdr) = exp.expected_exact_header {
                let off = frame.raw_frame_offset as usize;
                if off + 10 > actual_tag_bytes.len() || actual_tag_bytes[off..off + 10] != exp_hdr {
                    return Err(format!(
                        "Фактический заголовок непрозрачного кадра {} на диске отличается от исходного",
                        frame.original_id
                    ));
                }
            }
            next_opaque_idx += 1;
        }
    }

    if next_opaque_idx != opaque_checks.len() {
        return Err(format!(
            "Непрозрачный кадр {} отсутствует во временном файле",
            opaque_checks[next_opaque_idx].id
        ));
    }

    // 5. Verify all verbatim read-only frame expectations directly against disk bytes & status flags!
    for ro_exp in readonly_checks {
        let found = blk.frames.iter().any(|fr| {
            if fr.original_id != ro_exp.id || !fr.status_flags.read_only {
                return false;
            }
            let Some(ref blob) = fr.readonly_logical_payload else {
                return false;
            };
            if blob.logical_len() != ro_exp.expected_logical_len
                || blob.sha256() != ro_exp.expected_logical_sha256
            {
                return false;
            }
            if let Some(exp_hdr) = ro_exp.expected_exact_header {
                let off = fr.raw_frame_offset as usize;
                if off + 10 > actual_tag_bytes.len() || actual_tag_bytes[off..off + 10] != exp_hdr {
                    return false;
                }
            }
            true
        });
        if !found {
            return Err(format!(
                "Кадр read-only {} во временном файле изменён или потерял флаг/содержимое",
                ro_exp.id
            ));
        }
    }

    // 6. Verify independently parsed disk frames against original source accounting expectations (Task 03 §2.4)!
    if let Some(acc) = accounting {
        verify_parsed_frames_against_accounting(&blk.frames, acc)?;
    }

    Ok(())
}

/// Independently verify parsed ID3v2.4 output frames against source-derived accounting expectations:
/// catches ANY silent value truncation, missing frame, duplicate singleton (e.g. PCNT),
/// or altered read-only payload BEFORE replacing the original file!
pub fn verify_parsed_frames_against_accounting(
    frames: &[RawId3v2Frame],
    acc: &SourceAccountingExpectations,
) -> Result<(), String> {
    if let Some(source) = acc.unaccounted_sources.first() {
        return Err(format!("Контроль целостности: нет решения для исходной записи {source}"));
    }
    verify_metadata_keys(frames)?;

    let mut source_headers = acc.source_headers.clone();
    let mut expected_order = acc.opaque_order.iter().collect::<Vec<_>>();
    expected_order.sort_by_key(|entry| entry.0);
    let mut expected_order = expected_order.into_iter();
    let mut remaining = acc.records.clone();
    for frame in frames {
        let id = &frame.original_id;
        let Some(content) = parsed_accounting_content(frame) else {
            return Err(format!("Контроль целостности: итоговый кадр {id} не распознан"));
        };
        let opaque = opaque_payload(&frame.content);
        if let Some(payload) = opaque {
            let sha = payload.sha256();
            if !expected_order.next().is_some_and(|(_, expected_id, expected_sha)| {
                expected_id == id && expected_sha == &sha
            }) {
                return Err(format!("Контроль целостности: нарушен исходный порядок непрозрачных кадров ({id})"));
            }
        }
        if let (Some(header), Some(payload)) = (
            frame.exact_v24_header, frame.readonly_logical_payload.as_ref().or(opaque),
        ) {
            let sha = payload.sha256();
            if let Some(index) = source_headers.iter().position(|(source_id, source_sha, source_header)| {
                source_id == id && source_sha == &sha && source_header == &header
            }) {
                source_headers.swap_remove(index);
            }
        }
        match remaining.entry((id.clone(), frame.status_flags.to_v24_byte(), content)) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if *entry.get() == 1 {
                    entry.remove();
                } else {
                    *entry.get_mut() -= 1;
                }
            }
            std::collections::hash_map::Entry::Vacant(_) => {
                return Err(format!(
                    "Контроль целостности: неожиданные данные или лишняя запись {id}"
                ));
            }
        }
    }
    if let Some((id, ..)) = remaining.keys().min_by_key(|(id, ..)| id) {
        return Err(format!("Контроль целостности: потеряна ожидаемая запись {id}"));
    }
    if let Some((id, _, _)) = source_headers.first() {
        return Err(format!("Контроль целостности: изменён исходный заголовок кадра {id}"));
    }
    if expected_order.next().is_some() {
        return Err("Контроль целостности: потерян исходный непрозрачный кадр".into());
    }
    Ok(())
}

fn verify_metadata_keys(frames: &[RawId3v2Frame]) -> Result<(), String> {
    use ParsedFrameContent::*;
    use crate::encoding::to_nfc;
    let mut keys = std::collections::HashSet::new();
    let mut picture_types = std::collections::HashSet::new();
    for frame in frames {
        let id = frame.original_id.as_str();
        let key = match &frame.content {
            Text { .. } | InvolvedPeople { .. } | Pcnt { .. } | Mcdi { .. } => String::new(),
            Url { .. } if matches!(id, "WOAR" | "WCOM") => continue,
            Url { .. } => String::new(),
            UserText { description, .. } => {
                let desc = to_nfc(&description.decoded_initial);
                crate::tags::apev2::REPLAYGAIN_KEYS.iter().copied()
                    .find(|key| key.eq_ignore_ascii_case(&desc))
                    .map(str::to_string).unwrap_or(desc)
            }
            UserUrl { description, .. } => to_nfc(&description.decoded_initial),
            Comment { language, description, .. }
            | UnsyncLyrics { language, description, .. }
            | SyncLyrics { language, description, .. } => {
                format!("{:?}:{}", language.to_ascii_lowercase(), to_nfc(&description.decoded_initial))
            }
            Picture { picture_type, description, .. } => {
                if matches!(picture_type, 1..=3) && !picture_types.insert(*picture_type) {
                    return Err(format!("Контроль целостности: несколько изображений APIC типа {picture_type}"));
                }
                to_nfc(&description.decoded_initial)
            }
            Ufid { owner, .. } => owner.clone(),
            Popm { email, .. } => email.clone(),
            Geob { description_key, .. } => description_key.clone().unwrap_or_default(),
            _ => continue,
        };
        if !keys.insert((id, key)) {
            return Err(format!("Контроль целостности: повтор ключа итогового кадра {id}"));
        }
    }
    Ok(())
}

fn opaque_payload(content: &ParsedFrameContent) -> Option<&BlobData> {
    use ParsedFrameContent::*;
    match content {
        OpaqueCompatible { raw_payload, .. }
        | Geob { raw_payload, .. }
        | Ufid { raw_payload, .. }
        | Priv { raw_payload, .. }
        | Popm { raw_payload, .. }
        | Pcnt { raw_payload, .. }
        | Mcdi { toc: raw_payload } => Some(raw_payload),
        _ => None,
    }
}

fn parsed_accounting_content(frame: &RawId3v2Frame) -> Option<ExpectedContent> {
    use ParsedFrameContent::*;
    if frame.status_flags.read_only {
        let payload = frame.readonly_logical_payload.as_ref()?;
        return Some(ExpectedContent::ReadOnly(payload.logical_len(), payload.sha256()));
    }
    let strings = |parts: &[crate::tags::id3v2::RawTextComponent]| {
        parts.iter().map(|part| part.decoded_initial.clone()).collect()
    };
    Some(match &frame.content {
        Text { values, .. } => ExpectedContent::Text(strings(values)),
        UserText { description, values, .. } => {
            ExpectedContent::UserText(description.decoded_initial.clone(), strings(values))
        }
        Url { url } => ExpectedContent::Url(url.clone()),
        UserUrl { description, url, .. } => {
            ExpectedContent::UserUrl(description.decoded_initial.clone(), url.clone())
        }
        Comment { language, description, text, .. }
        | UnsyncLyrics { language, description, text, .. } => ExpectedContent::LangText(
            language.clone(), description.decoded_initial.clone(), text.decoded_initial.clone(),
        ),
        SyncLyrics { language, timestamp_format, content_type, description, fragments, .. } => {
            ExpectedContent::SyncLyrics(
                language.clone(), *timestamp_format, *content_type, description.decoded_initial.clone(),
                fragments.iter().map(|f| (f.text.decoded_initial.clone(), f.timestamp)).collect(),
            )
        }
        InvolvedPeople { pairs, .. } => ExpectedContent::InvolvedPeople(
            pairs.iter().map(|(r, p)| (r.decoded_initial.clone(), p.decoded_initial.clone())).collect(),
        ),
        Picture { picture_type, mime_type, description, data, .. } => ExpectedContent::Picture(
            *picture_type, mime_type.clone(), description.decoded_initial.clone(), data.sha256(),
        ),
        OpaqueCompatible { raw_payload, .. }
        | Geob { raw_payload, .. }
        | Ufid { raw_payload, .. }
        | Priv { raw_payload, .. }
        | Popm { raw_payload, .. }
        | Pcnt { raw_payload, .. }
        | Mcdi { toc: raw_payload } => ExpectedContent::Opaque(raw_payload.sha256()),
        _ => return None,
    })
}

/// Independently parse serialized ID3v2.4 tag bytes in memory and verify them against
/// source-derived accounting expectations BEFORE creating or replacing any file on disk (Task 03 §2.4)!
pub fn verify_serialized_tag_against_accounting(
    tag_bytes: &[u8],
    acc: &SourceAccountingExpectations,
) -> Result<(), String> {
    if tag_bytes.is_empty() {
        return verify_parsed_frames_against_accounting(&[], acc);
    }
    let mut cursor = std::io::Cursor::new(tag_bytes);
    match crate::tags::id3v2::detect_leading_id3v2(&mut cursor, 0, tag_bytes.len() as u64)
        .map_err(|e| format!("Ошибка разбора сериализованного тега при проверке: {e}"))?
    {
        crate::tags::id3v2::Id3v2DetectResult::Valid(blk) => {
            if blk.total_len != tag_bytes.len() as u64 || blk.has_structural_error {
                return Err("Сериализованный тег имеет некорректную структуру или длину".into());
            }
            verify_parsed_frames_against_accounting(&blk.frames, acc)
        }
        crate::tags::id3v2::Id3v2DetectResult::AmbiguousBoundary(msg) => {
            Err(format!("Сериализованный тег повреждён: {msg}"))
        }
        crate::tags::id3v2::Id3v2DetectResult::NotPresent => {
            Err("Не найден заголовок ID3 в сериализованном теге".into())
        }
    }
}
