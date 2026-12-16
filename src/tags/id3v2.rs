//! Complete ID3v2.2 / ID3v2.3 / ID3v2.4 parser per T1, T2, T3, T4, T5, T6.
//!
//! Key guarantees:
//! - Strict synchsafe validation and header/footer matching (no guessing boundaries).
//! - ID3v2.2/v2.3 tag-level unsync stripped once before frame parsing.
//! - ID3v2.4 frame slicing on raw sizes first, then single-pass per-frame unsync removal
//!   (no double-un-unsyncing of `FF 00 00`!) and strict synchsafe DLI verification.
//! - Zero-bloat streaming for large binary frames (`APIC`, `PIC`, `GEOB`, `PRIV`, opaque)
//!   via `BlobData::FileSlice` so 1,000 files × 1 MB artwork uses minimal RAM.
//! - Full structural validation for `T*`/`W*`/`GRP1`, `COMM`, `USLT`, `SYLT`, `APIC`/`PIC`,
//!   `MCDI`/`MCI`, `UFID`, `PRIV`, `PCNT`, `POPM`, `IPLS`/`TIPL`/`TMCL`, `GEOB`, `ETCO`,
//!   `MLLT`, `SYTC`, `RVRB`, `POSS`, `TSIZ`/`TSI`, `RVAD`/`EQUA`, `SEEK`/`ASPI`/`SIGN`.

use crate::encoding::{
    LegacyEncoding, Sha256Hasher, decode_latin1, decode_legacy, decode_utf8_strict,
    decode_utf16_with_bom_strict, decode_utf16be_strict, has_non_ascii, sha256_hex,
};
use crate::fs_macos::read_file_slice_safe;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Id3v2Version {
    V2_2,
    V2_3,
    V2_4,
}

impl Id3v2Version {
    pub fn major(self) -> u8 {
        match self {
            Id3v2Version::V2_2 => 2,
            Id3v2Version::V2_3 => 3,
            Id3v2Version::V2_4 => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Id3v2Version::V2_2 => "ID3v2.2",
            Id3v2Version::V2_3 => "ID3v2.3",
            Id3v2Version::V2_4 => "ID3v2.4",
        }
    }
}

/// Binary payload stored either inline (shared via `Arc` so cloning costs O(1) memory)
/// or as a lazy file slice reference (large on-disk artwork / binary frames).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlobData {
    Inline(Arc<Vec<u8>>),
    FileSlice {
        file_offset: u64,
        raw_len: usize,
        logical_len: usize,
        strip_unsync: bool,
        sha256: String,
    },
}

impl BlobData {
    pub fn inline(bytes: Vec<u8>) -> Self {
        BlobData::Inline(Arc::new(bytes))
    }

    pub fn from_arc(bytes: Arc<Vec<u8>>) -> Self {
        BlobData::Inline(bytes)
    }

    pub fn logical_len(&self) -> usize {
        match self {
            BlobData::Inline(v) => v.len(),
            BlobData::FileSlice { logical_len, .. } => *logical_len,
        }
    }

    pub fn sha256(&self) -> String {
        match self {
            BlobData::Inline(v) => sha256_hex(v),
            BlobData::FileSlice { sha256, .. } => sha256.clone(),
        }
    }

    /// Materialize logical bytes (from RAM or safely from disk under DatalessGuard).
    pub fn load_logical_bytes(&self, file_path: Option<&Path>) -> Result<Vec<u8>, String> {
        match self {
            BlobData::Inline(v) => Ok((**v).clone()),
            BlobData::FileSlice {
                file_offset,
                raw_len,
                logical_len,
                strip_unsync,
                sha256,
            } => {
                let path = file_path
                    .ok_or_else(|| "Путь к файлу не задан для чтения бинарных данных".to_string())?;
                let raw = read_file_slice_safe(path, *file_offset, *raw_len)
                    .map_err(|r| r.message_ru())?;
                let logical = if *strip_unsync {
                    undo_unsync(&raw)
                } else {
                    raw
                };
                if logical.len() != *logical_len || sha256_hex(&logical) != *sha256 {
                    return Err("Бинарные данные на диске изменились или повреждены".into());
                }
                Ok(logical)
            }
        }
    }
}

/// Decoded text string retaining raw bytes and encoding metadata for T3 confirmation & P4 checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawTextComponent {
    pub encoding_byte: u8,
    pub raw_bytes: Vec<u8>,
    pub decoded_initial: String,
    pub needs_encoding_confirm: bool,
    pub unicode_error: Option<String>,
    pub raw_sha256: String,
}

impl RawTextComponent {
    pub fn decode(encoding_byte: u8, raw_bytes: &[u8]) -> Self {
        let raw_sha256 = sha256_hex(raw_bytes);
        match encoding_byte {
            0 => {
                let decoded_initial = decode_latin1(raw_bytes);
                let needs_encoding_confirm = has_non_ascii(raw_bytes);
                Self {
                    encoding_byte,
                    raw_bytes: raw_bytes.to_vec(),
                    decoded_initial,
                    needs_encoding_confirm,
                    unicode_error: None,
                    raw_sha256,
                }
            }
            1 => match decode_utf16_with_bom_strict(raw_bytes) {
                Ok(s) => Self {
                    encoding_byte,
                    raw_bytes: raw_bytes.to_vec(),
                    decoded_initial: s,
                    needs_encoding_confirm: false,
                    unicode_error: None,
                    raw_sha256,
                },
                Err(e) => Self {
                    encoding_byte,
                    raw_bytes: raw_bytes.to_vec(),
                    decoded_initial: String::new(),
                    needs_encoding_confirm: false,
                    unicode_error: Some(e),
                    raw_sha256,
                },
            },
            2 => match decode_utf16be_strict(raw_bytes) {
                Ok(s) => Self {
                    encoding_byte,
                    raw_bytes: raw_bytes.to_vec(),
                    decoded_initial: s,
                    needs_encoding_confirm: false,
                    unicode_error: None,
                    raw_sha256,
                },
                Err(e) => Self {
                    encoding_byte,
                    raw_bytes: raw_bytes.to_vec(),
                    decoded_initial: String::new(),
                    needs_encoding_confirm: false,
                    unicode_error: Some(e),
                    raw_sha256,
                },
            },
            3 => match decode_utf8_strict(raw_bytes) {
                Ok(s) => Self {
                    encoding_byte,
                    raw_bytes: raw_bytes.to_vec(),
                    decoded_initial: s,
                    needs_encoding_confirm: false,
                    unicode_error: None,
                    raw_sha256,
                },
                Err(e) => Self {
                    encoding_byte,
                    raw_bytes: raw_bytes.to_vec(),
                    decoded_initial: String::new(),
                    needs_encoding_confirm: false,
                    unicode_error: Some(e),
                    raw_sha256,
                },
            },
            other => Self {
                encoding_byte: other,
                raw_bytes: raw_bytes.to_vec(),
                decoded_initial: String::new(),
                needs_encoding_confirm: false,
                unicode_error: Some(format!("Неизвестный байт кодировки ID3v2: {other}")),
                raw_sha256,
            },
        }
    }

    pub fn resolve_with(&self, override_enc: Option<LegacyEncoding>) -> String {
        if self.encoding_byte == 0 {
            if let Some(enc) = override_enc {
                if let Some(s) = decode_legacy(&self.raw_bytes, enc) {
                    return s;
                }
            }
        }
        self.decoded_initial.clone()
    }

    pub fn is_p4_utf8(&self) -> bool {
        self.encoding_byte == 3 && self.unicode_error.is_none()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameStatusFlags {
    pub tag_alter_preservation: bool,
    pub file_alter_preservation: bool,
    pub read_only: bool,
}

impl FrameStatusFlags {
    /// Encode status flags into ID3v2.4 byte 0 (bits 6, 5, 4).
    pub fn to_v24_byte(self) -> u8 {
        let mut b = 0u8;
        if self.tag_alter_preservation {
            b |= 0x40;
        }
        if self.file_alter_preservation {
            b |= 0x20;
        }
        if self.read_only {
            b |= 0x10;
        }
        b
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameFormatFlags {
    pub unsync: bool,
    pub dli: bool,
    pub compression: bool,
    pub encryption: bool,
    pub grouping: bool,
    pub unknown_bits: bool,
}

impl FrameFormatFlags {
    pub fn has_unsupported(&self) -> bool {
        self.compression || self.encryption || self.grouping || self.unknown_bits
    }

    pub fn is_zero(&self) -> bool {
        !self.unsync
            && !self.dli
            && !self.compression
            && !self.encryption
            && !self.grouping
            && !self.unknown_bits
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyltFragment {
    pub text: RawTextComponent,
    pub timestamp: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ParsedFrameContent {
    /// Standard or non-standard `T*` frame (excluding `TXXX`, `IPLS`/`TIPL`/`TMCL`) and `GRP1`.
    Text {
        encoding_byte: u8,
        values: Vec<RawTextComponent>,
    },
    /// `TXXX` / `TXX` user-defined text frame.
    UserText {
        encoding_byte: u8,
        description: RawTextComponent,
        values: Vec<RawTextComponent>,
    },
    /// Standard or non-standard `W*` URL frame (excluding `WXXX`).
    Url {
        url: String,
    },
    /// `WXXX` / `WXX` user-defined URL frame.
    UserUrl {
        encoding_byte: u8,
        description: RawTextComponent,
        url: String,
    },
    /// `COMM` / `COM` comment frame.
    Comment {
        encoding_byte: u8,
        language: String,
        description: RawTextComponent,
        text: RawTextComponent,
    },
    /// `USLT` / `ULT` unsynchronised lyrics frame.
    UnsyncLyrics {
        encoding_byte: u8,
        language: String,
        description: RawTextComponent,
        text: RawTextComponent,
    },
    /// `SYLT` / `SLT` synchronised lyrics frame (timestamps & order preserved, text re-encoded to UTF-8).
    SyncLyrics {
        encoding_byte: u8,
        language: String,
        timestamp_format: u8,
        content_type: u8,
        description: RawTextComponent,
        fragments: Vec<SyltFragment>,
    },
    /// `APIC` / `PIC` picture frame.
    Picture {
        encoding_byte: u8,
        mime_type: String,
        picture_type: u8,
        description: RawTextComponent,
        data: BlobData,
    },
    /// `TIPL` / `TMCL` / valid `IPLS` / `IPL` role-person pairs.
    InvolvedPeople {
        encoding_byte: u8,
        pairs: Vec<(RawTextComponent, RawTextComponent)>,
    },
    /// `UFID` / `UFI` unique file identifier (owner + binary ID).
    Ufid {
        owner: String,
        identifier: BlobData,
        raw_payload: BlobData,
    },
    /// `PRIV` private frame (owner + binary data).
    Priv {
        owner: String,
        data: BlobData,
        raw_payload: BlobData,
    },
    /// `POPM` / `POP` popularimeter (email + rating + optional counter).
    Popm {
        email: String,
        rating: u8,
        counter: Vec<u8>,
        raw_payload: BlobData,
    },
    /// `PCNT` / `CNT` play counter.
    Pcnt {
        counter_bytes: Vec<u8>,
        raw_payload: BlobData,
    },
    /// `MCDI` / `MCI` music CD identifier (depends on TRCK!).
    Mcdi {
        toc: BlobData,
    },
    /// `GEOB` / `GEO` general encapsulated object (opaque logical payload preserved per T4;
    /// description extracted ONLY for uniqueness key checking, internal encoding NOT rewritten!).
    Geob {
        description_key: Option<String>,
        mime_preview: String,
        filename_preview: String,
        raw_payload: BlobData,
    },
    /// Compatible opaque frame from v2.3 whitelist (`ETCO`, `MLLT`, `SYTC`, `RVRB`, `POSS`)
    /// or opaque v2.4 frame (e.g. `RVA2`, `ETCO`, custom `XABC`).
    OpaqueCompatible {
        raw_payload: BlobData,
        /// Exact original 10-byte v2.4 header if it can be copied whole (v2.4 without unsync/DLI).
        exact_v24_header: Option<[u8; 10]>,
    },
    /// `TSIZ` / `TSI` — obsolete computed file size; auto-excluded with summary notice per T4.
    AutoExcludedObsolete {
        reason: String,
        display_value: String,
    },
    /// `SEEK`, `ASPI`, `SIGN` — allowed untouched in unchanged P4, require decision on rebuild per T1/T4.
    DependentFrame {
        reason: String,
        raw_payload: BlobData,
        exact_v24_header: Option<[u8; 10]>,
    },
    /// Unsupported, corrupted, malformed, or disallowed-flag frame (must be explicitly excluded or file skipped).
    Unsupported {
        reason: String,
        raw_payload: Option<BlobData>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawId3v2Frame {
    pub original_id: String,
    pub target_v24_id: Option<String>,
    pub source_version: Id3v2Version,
    pub block_offset: u64,
    pub frame_index: usize,
    pub raw_frame_offset: u64,
    pub raw_frame_len: usize,
    /// Exact on-disk start/raw length of payload data AFTER frame header and valid v2.4 DLI bytes.
    pub payload_data_offset: Option<u64>,
    pub payload_data_raw_len: Option<usize>,
    pub payload_strip_unsync: bool,
    pub status_flags: FrameStatusFlags,
    pub format_flags: FrameFormatFlags,
    /// Exact original 10-byte header for v2.4 frames without tag/frame unsync or DLI (for T4 byte-exact verification).
    pub exact_v24_header: Option<[u8; 10]>,
    /// Exact original logical payload (after single-pass unsync & DLI removal) stored whenever
    /// `status_flags.read_only` is set, so T4 read-only payload integrity is enforced byte-for-byte
    /// without extra RAM overhead on normal non-read-only frames!
    #[serde(default)]
    pub readonly_logical_payload: Option<BlobData>,
    pub content: ParsedFrameContent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Id3v2Block {
    pub version: Id3v2Version,
    pub revision: u8,
    pub offset: u64,
    pub total_len: u64,
    pub is_trailing: bool,
    pub has_unsync: bool,
    pub has_extended_header: bool,
    pub has_experimental: bool,
    pub has_footer: bool,
    pub has_unsupported_header_flags: bool,
    pub padding_len: usize,
    /// True if trailing non-zero garbage or truncated frame header was found inside the tag body.
    pub has_structural_error: bool,
    pub structural_error_message: Option<String>,
    /// Hash of the whole on-disk block when an extended header prevents frame parsing.
    #[serde(default)]
    pub unparsed_extension_block_sha256: Option<String>,
    pub is_reliably_empty: bool,
    pub frames: Vec<RawId3v2Frame>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Id3v2DetectResult {
    NotPresent,
    Valid(Id3v2Block),
    AmbiguousBoundary(String),
}

// ============================================================================
// Low-level ID3v2 helpers
// ============================================================================

pub fn decode_synchsafe(b: [u8; 4]) -> Option<u32> {
    if (b[0] | b[1] | b[2] | b[3]) & 0x80 != 0 {
        return None;
    }
    Some(
        ((b[0] as u32) << 21)
            | ((b[1] as u32) << 14)
            | ((b[2] as u32) << 7)
            | (b[3] as u32),
    )
}

pub fn encode_synchsafe(val: u32) -> [u8; 4] {
    [
        ((val >> 21) & 0x7F) as u8,
        ((val >> 14) & 0x7F) as u8,
        ((val >> 7) & 0x7F) as u8,
        (val & 0x7F) as u8,
    ]
}

/// Remove ID3 unsynchronisation (`0xFF 0x00` -> `0xFF`) in a single pass.
pub fn undo_unsync(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        out.push(data[i]);
        if data[i] == 0xFF && i + 1 < data.len() && data[i + 1] == 0x00 {
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

/// Apply ID3 unsynchronisation (used in test builders).
pub fn apply_unsync(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for i in 0..data.len() {
        out.push(data[i]);
        if data[i] == 0xFF {
            let next = data.get(i + 1).copied();
            if next == Some(0x00) || next.map(|b| (b & 0xE0) == 0xE0).unwrap_or(false) {
                out.push(0x00);
            }
        }
    }
    out
}

fn is_valid_frame_id_4(bytes: &[u8; 4]) -> bool {
    bytes
        .iter()
        .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_valid_frame_id_3(bytes: &[u8; 3]) -> bool {
    bytes
        .iter()
        .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Complete standard ID3v2.2 -> ID3v2.4 frame ID mapping table (T4).
/// Unlisted v2.2 IDs return None and are NOT mechanically padded to 4 letters!
pub fn map_v22_to_v24_id(id3: &str) -> Option<&'static str> {
    match id3 {
        "TT2" => Some("TIT2"),
        "TT1" => Some("TIT1"),
        "TT3" => Some("TIT3"),
        "TP1" => Some("TPE1"),
        "TP2" => Some("TPE2"),
        "TP3" => Some("TPE3"),
        "TP4" => Some("TPE4"),
        "TAL" => Some("TALB"),
        "TRK" => Some("TRCK"),
        "TPA" => Some("TPOS"),
        "TYE" => Some("TYER"), // combined into TDRC in analyzer
        "TDA" => Some("TDAT"), // combined into TDRC in analyzer
        "TIM" => Some("TIME"), // combined into TDRC in analyzer
        "TRD" => Some("TRDA"), // legacy recording dates -> requires decision per T5
        "TOR" => Some("TDOR"),
        "TCO" => Some("TCON"),
        "TCM" => Some("TCOM"),
        "TBP" => Some("TBPM"),
        "TKE" => Some("TKEY"),
        "TLA" => Some("TLAN"),
        "TLE" => Some("TLEN"),
        "TMT" => Some("TMED"),
        "TOA" => Some("TOPE"),
        "TOF" => Some("TOFN"),
        "TOL" => Some("TOLY"),
        "TOT" => Some("TOAL"),
        "TPB" => Some("TPUB"),
        "TCR" => Some("TCOP"),
        "TEN" => Some("TENC"),
        "TSS" => Some("TSSE"),
        "TDY" => Some("TDLY"),
        "TFT" => Some("TFLT"),
        "TXT" => Some("TEXT"),
        "TRC" => Some("TSRC"),
        "TCP" => Some("TCMP"),
        "TSI" => Some("TSIZ"),
        "TXX" => Some("TXXX"),
        "WAF" => Some("WOAF"),
        "WAR" => Some("WOAR"),
        "WAS" => Some("WOAS"),
        "WCM" => Some("WCOM"),
        "WCP" => Some("WCOP"),
        "WPB" => Some("WPUB"),
        "WXX" => Some("WXXX"),
        "COM" => Some("COMM"),
        "ULT" => Some("USLT"),
        "SLT" => Some("SYLT"),
        "PIC" => Some("APIC"),
        "MCI" => Some("MCDI"),
        "IPL" => Some("TIPL"),
        "UFI" => Some("UFID"),
        "CNT" => Some("PCNT"),
        "POP" => Some("POPM"),
        "GEO" => Some("GEOB"),
        "ETC" => Some("ETCO"),
        "MLL" => Some("MLLT"),
        "STC" => Some("SYTC"),
        "REV" => Some("RVRB"),
        "RVA" => Some("RVAD"),
        "EQU" => Some("EQUA"),
        _ => None,
    }
}

pub fn map_id_to_v24(version: Id3v2Version, id: &str) -> Option<String> {
    match version {
        Id3v2Version::V2_2 => map_v22_to_v24_id(id).map(|s| s.to_string()),
        Id3v2Version::V2_3 => match id {
            "TORY" => Some("TDOR".to_string()),
            "IPLS" => Some("TIPL".to_string()),
            other => Some(other.to_string()),
        },
        Id3v2Version::V2_4 => Some(id.to_string()),
    }
}

/// Compatible v2.3 binary frames whose logical payload is preserved with rebuilt v2.4 header (T4).
pub fn is_v23_compatible_opaque(id: &str) -> bool {
    matches!(
        id,
        "GEOB" | "ETCO" | "MLLT" | "SYTC" | "RVRB" | "POSS" | "UFID" | "PRIV" | "PCNT" | "POPM" | "MCDI"
    )
}

/// Dependent frames that cannot be blindly copied on rebuild (T1/T4).
pub fn is_dependent_frame(id: &str) -> bool {
    matches!(id, "SEEK" | "ASPI" | "SIGN")
}

/// Check if an ID3v2 frame ID falls under the parsed text/URL/known-structure rules
/// (NEVER allowed to be treated as opaque passthrough in v2.4 per T4!).
fn is_general_text_id(id: &str) -> bool {
    (id.starts_with('T') && id != "TXXX" && id != "TIPL" && id != "TMCL" && id != "IPLS")
        || id == "GRP1"
}

fn is_general_url_id(id: &str) -> bool {
    id.starts_with('W') && id != "WXXX"
}

/// Convert v2.2 3-char PIC format to APIC MIME type (T4).
fn v22_pic_format_to_mime(fmt: &[u8; 3]) -> String {
    let s = std::str::from_utf8(fmt).unwrap_or("").trim();
    match s.to_ascii_uppercase().as_str() {
        "JPG" | "JPE" => "image/jpeg".into(),
        "PNG" => "image/png".into(),
        "GIF" => "image/gif".into(),
        "BMP" => "image/bmp".into(),
        "TIF" => "image/tiff".into(),
        "-->" => "-->".into(),
        other if !other.is_empty() => format!("image/{}", other.to_ascii_lowercase()),
        _ => "application/octet-stream".into(),
    }
}

/// Split a single-byte or double-byte NUL-terminated string from `data`.
/// Returns `(string_bytes_without_nul, rest_after_nul)` or `None` if terminator is missing.
fn split_nul_terminated(data: &[u8], encoding_byte: u8) -> Option<(&[u8], &[u8])> {
    if encoding_byte == 1 || encoding_byte == 2 {
        // 2-byte aligned 0x00 0x00 terminator
        let mut i = 0;
        while i + 1 < data.len() {
            if data[i] == 0 && data[i + 1] == 0 {
                return Some((&data[..i], &data[i + 2..]));
            }
            i += 2;
        }
        None
    } else {
        // 1-byte 0x00 terminator
        let pos = data.iter().position(|&b| b == 0)?;
        Some((&data[..pos], &data[pos + 1..]))
    }
}

/// Split multi-value text frame payload (after encoding byte) on NUL separators,
/// stripping trailing terminators and padding while keeping internal empty positions.
fn split_text_values(data: &[u8], encoding_byte: u8) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut rest = data;
    if encoding_byte == 1 || encoding_byte == 2 {
        if rest.iter().all(|&byte| byte == 0) {
            return parts;
        }
        loop {
            if rest.is_empty() {
                break;
            }
            let mut found = None;
            let mut i = 0;
            while i + 1 < rest.len() {
                if rest[i] == 0 && rest[i + 1] == 0 {
                    found = Some(i);
                    break;
                }
                i += 2;
            }
            match found {
                Some(pos) => {
                    parts.push(&rest[..pos]);
                    rest = &rest[pos + 2..];
                    // If remainder is all zeros (padding terminators), stop
                    if rest.iter().all(|&b| b == 0) {
                        break;
                    }
                }
                None => {
                    parts.push(rest);
                    break;
                }
            }
        }
    } else {
        // Trim trailing NULs
        let mut end = rest.len();
        while end > 0 && rest[end - 1] == 0 {
            end -= 1;
        }
        if end == 0 {
            return Vec::new();
        }
        for slice in rest[..end].split(|&b| b == 0) {
            parts.push(slice);
        }
    }
    parts
}

/// Trim trailing NUL terminator(s) from the final text component of a frame (e.g. COMM/USLT body).
fn trim_trailing_nul(data: &[u8], encoding_byte: u8) -> &[u8] {
    if encoding_byte == 1 || encoding_byte == 2 {
        let mut end = data.len();
        while end >= 2 && data[end - 1] == 0 && data[end - 2] == 0 {
            end -= 2;
        }
        &data[..end]
    } else {
        let mut end = data.len();
        while end > 0 && data[end - 1] == 0 {
            end -= 1;
        }
        &data[..end]
    }
}

/// Parse a leading ID3v2 block starting strictly at `start_offset`.
pub fn detect_leading_id3v2<R: Read + Seek>(
    reader: &mut R,
    start_offset: u64,
    file_len: u64,
) -> Result<Id3v2DetectResult, std::io::Error> {
    if start_offset + 10 > file_len {
        return Ok(Id3v2DetectResult::NotPresent);
    }
    reader.seek(SeekFrom::Start(start_offset))?;
    let mut hdr = [0u8; 10];
    reader.read_exact(&mut hdr)?;
    if &hdr[0..3] != b"ID3" {
        return Ok(Id3v2DetectResult::NotPresent);
    }
    parse_id3v2_from_header(reader, start_offset, file_len, hdr, false)
}

/// Detect a trailing ID3v2.4 block with `3DI` footer ending strictly at `end_offset`.
pub fn detect_trailing_id3v2<R: Read + Seek>(
    reader: &mut R,
    min_offset: u64,
    end_offset: u64,
) -> Result<Id3v2DetectResult, std::io::Error> {
    if end_offset < min_offset + 20 {
        return Ok(Id3v2DetectResult::NotPresent);
    }
    reader.seek(SeekFrom::Start(end_offset - 10))?;
    let mut footer = [0u8; 10];
    reader.read_exact(&mut footer)?;
    if &footer[0..3] != b"3DI" {
        return Ok(Id3v2DetectResult::NotPresent);
    }
    let major = footer[3];
    let rev = footer[4];
    let flags = footer[5];
    if major != 4 || rev == 0xFF || (flags & 0x10) == 0 {
        return Ok(Id3v2DetectResult::AmbiguousBoundary(
            "Обнаружен хвостовой маркер 3DI с некорректной версией или флагами".into(),
        ));
    }
    let Some(body_size) = decode_synchsafe([footer[6], footer[7], footer[8], footer[9]]) else {
        return Ok(Id3v2DetectResult::AmbiguousBoundary(
            "Некорректный synchsafe-размер в хвостовом footer 3DI".into(),
        ));
    };
    let total_len = 20u64 + body_size as u64;
    if end_offset < min_offset + total_len {
        return Ok(Id3v2DetectResult::AmbiguousBoundary(
            "Хвостовой блок ID3v2.4 выходит за допустимые пределы файла".into(),
        ));
    }
    let start_offset = end_offset - total_len;
    reader.seek(SeekFrom::Start(start_offset))?;
    let mut hdr = [0u8; 10];
    reader.read_exact(&mut hdr)?;
    if &hdr[0..3] != b"ID3" || hdr[3..10] != footer[3..10] {
        return Ok(Id3v2DetectResult::AmbiguousBoundary(
            "Хвостовой footer 3DI не совпадает с заголовком ID3v2.4 по расчётному смещению".into(),
        ));
    }
    parse_id3v2_from_header(reader, start_offset, end_offset, hdr, true)
}

fn parse_id3v2_from_header<R: Read + Seek>(
    reader: &mut R,
    start_offset: u64,
    max_end: u64,
    hdr: [u8; 10],
    is_trailing: bool,
) -> Result<Id3v2DetectResult, std::io::Error> {
    let major = hdr[3];
    let revision = hdr[4];
    let flags = hdr[5];

    if revision == 0xFF {
        return Ok(Id3v2DetectResult::AmbiguousBoundary(
            "Некорректная ревизия заголовка ID3v2 (0xFF)".into(),
        ));
    }
    let version = match major {
        2 => Id3v2Version::V2_2,
        3 => Id3v2Version::V2_3,
        4 => Id3v2Version::V2_4,
        other => {
            return Ok(Id3v2DetectResult::AmbiguousBoundary(format!(
                "Неподдерживаемая версия ID3v2.{other} (нельзя надёжно определить границы)"
            )));
        }
    };
    let Some(body_size) = decode_synchsafe([hdr[6], hdr[7], hdr[8], hdr[9]]) else {
        return Ok(Id3v2DetectResult::AmbiguousBoundary(format!(
            "Некорректный synchsafe-размер в заголовке {}",
            version.label()
        )));
    };

    let (has_unsync, has_extended_header, has_experimental, has_footer, has_unsupported_header_flags) =
        match version {
            Id3v2Version::V2_2 => (
                (flags & 0x80) != 0,
                false,
                false,
                false,
                (flags & 0x7F) != 0, // bit 6 = v2.2 compression (unsupported!), bits 5..0 unknown
            ),
            Id3v2Version::V2_3 => (
                (flags & 0x80) != 0,
                (flags & 0x40) != 0,
                (flags & 0x20) != 0,
                false,
                (flags & 0x1F) != 0,
            ),
            Id3v2Version::V2_4 => (
                (flags & 0x80) != 0,
                (flags & 0x40) != 0,
                (flags & 0x20) != 0,
                (flags & 0x10) != 0,
                (flags & 0x0F) != 0,
            ),
        };

    let total_len = 10u64 + body_size as u64 + if has_footer { 10 } else { 0 };
    if start_offset + total_len > max_end {
        return Ok(Id3v2DetectResult::AmbiguousBoundary(format!(
            "Размер блока {} ({total_len} Б) выходит за границы файла",
            version.label()
        )));
    }

    // Verify footer if declared on a leading v2.4 block
    if has_footer && !is_trailing {
        reader.seek(SeekFrom::Start(start_offset + 10 + body_size as u64))?;
        let mut footer = [0u8; 10];
        reader.read_exact(&mut footer)?;
        if &footer[0..3] != b"3DI" || footer[3..10] != hdr[3..10] {
            return Ok(Id3v2DetectResult::AmbiguousBoundary(
                "Установлен флаг footer ID3v2.4, но маркер 3DI не совпадает с заголовком".into(),
            ));
        }
    }

    // Parse body!
    let mut block = Id3v2Block {
        version,
        revision,
        offset: start_offset,
        total_len,
        is_trailing,
        has_unsync,
        has_extended_header,
        has_experimental,
        has_footer,
        has_unsupported_header_flags,
        padding_len: 0,
        has_structural_error: false,
        structural_error_message: None,
        unparsed_extension_block_sha256: None,
        is_reliably_empty: false,
        frames: Vec::new(),
    };

    if has_unsupported_header_flags {
        block.has_structural_error = true;
        block.structural_error_message = Some(format!(
            "Заголовок {} содержит неподдерживаемые флаги (0x{flags:02X})",
            version.label()
        ));
        return Ok(Id3v2DetectResult::Valid(block));
    }

    let body_file_offset = start_offset + 10;
    let undo_tag_unsync = version != Id3v2Version::V2_4 && has_unsync;
    let body_size = body_size as usize;
    let (frames_start, declared_padding) = if has_extended_header {
        // Up to 15 logical bytes are sufficient for any supported extended header.
        // Tag-level v2.3 unsync can at most double that prefix on disk.
        let mut prefix = [0u8; 30];
        let len = body_size.min(if undo_tag_unsync { 30 } else { 15 });
        reader.seek(SeekFrom::Start(body_file_offset))?;
        reader.read_exact(&mut prefix[..len])?;
        let logical_prefix;
        let header = if undo_tag_unsync {
            logical_prefix = undo_unsync(&prefix[..len]);
            logical_prefix.as_slice()
        } else {
            &prefix[..len]
        };
        match parse_extended_header(version, header, body_size) {
            Ok(layout) => layout,
            Err(reason) => return unparsed_extension_block(reader, block, reason),
        }
    } else {
        (0, None)
    };

    if undo_tag_unsync {
        // v2.2 / v2.3 tag-level unsync: undo unsync once over entire tag body before frame parsing.
        // Cap absurdly huge tag bodies (> 128 MiB) safely.
        if body_size > 128 * 1024 * 1024 {
            block.has_structural_error = true;
            block.structural_error_message = Some("Блок ID3v2 слишком велик для декодирования unsync".into());
            return Ok(Id3v2DetectResult::Valid(block));
        }
        reader.seek(SeekFrom::Start(body_file_offset))?;
        let mut raw_body = vec![0u8; body_size];
        reader.read_exact(&mut raw_body)?;
        let logical_body = undo_unsync(&raw_body);
        drop(raw_body);
        let padding = declared_padding.unwrap_or(0);
        let end = logical_body.len().saturating_sub(padding);
        if frames_start > end || padding > logical_body.len() {
            return unparsed_extension_block(reader, block, INVALID_EXT_PADDING.into());
        }
        if logical_body[end..].iter().any(|&b| b != 0) {
            return unparsed_extension_block(reader, block, NONZERO_EXT_PADDING.into());
        }
        block.padding_len = padding;
        parse_frames_in_memory(&mut block, &logical_body[..end], frames_start);
    } else {
        // Stream frames directly from reader so large embedded cover art (1 MB+ × 1,000 files)
        // never stays in RAM!
        let padding = declared_padding.unwrap_or(0);
        let end = body_size - padding;
        if padding > 0 && !verify_all_zeros(reader, body_file_offset + end as u64, padding)? {
            return unparsed_extension_block(reader, block, NONZERO_EXT_PADDING.into());
        }
        block.padding_len = padding;
        parse_frames_streaming(reader, &mut block, body_file_offset, frames_start, end)?;
    }
    if let Some(padding) = declared_padding
        && block.padding_len != padding
    {
        return unparsed_extension_block(reader, block, INVALID_EXT_PADDING.into());
    }

    // Reliably empty check (T1/T8): zero frames, no structural error, no unsupported flags
    block.is_reliably_empty =
        block.frames.is_empty() && !block.has_structural_error && !block.has_unsupported_header_flags;

    Ok(Id3v2DetectResult::Valid(block))
}

const INVALID_EXT_PADDING: &str =
    "Объявленная длина padding ID3v2.3 не соответствует телу тега";
const NONZERO_EXT_PADDING: &str =
    "Объявленная область padding ID3v2.3 содержит ненулевые байты";

fn unparsed_extension_block<R: Read + Seek>(
    reader: &mut R,
    mut block: Id3v2Block,
    reason: String,
) -> Result<Id3v2DetectResult, std::io::Error> {
    let mut hasher = Sha256Hasher::new();
    super::hash_range(reader, block.offset, block.total_len, &mut hasher)?;
    block.unparsed_extension_block_sha256 = Some(hasher.finalize_hex());
    block.has_structural_error = true;
    block.structural_error_message = Some(reason);
    block.padding_len = 0;
    block.frames.clear();
    Ok(Id3v2DetectResult::Valid(block))
}

/// Return the frame start and the number of padding bytes declared by ID3v2.3.
/// For a tag with v2.3 unsync, body_size is an upper bound until the body is decoded.
fn parse_extended_header(
    version: Id3v2Version,
    prefix: &[u8],
    body_size: usize,
) -> Result<(usize, Option<usize>), String> {
    if version == Id3v2Version::V2_3 {
        if prefix.len() < 10 {
            return Err("Обрезанный расширенный заголовок ID3v2.3".into());
        }
        let size = u32::from_be_bytes(prefix[..4].try_into().unwrap()) as usize;
        let flags = u16::from_be_bytes([prefix[4], prefix[5]]);
        if flags & !0x8000 != 0 {
            return Err(format!("Неизвестные флаги расширенного заголовка ID3v2.3 (0x{flags:04X})"));
        }
        let expected = if flags == 0x8000 { 10 } else { 6 };
        let frames_start = 4 + expected;
        if size != expected || frames_start > prefix.len() {
            return Err(format!("Размер расширенного заголовка ID3v2.3 ({size} Б) не согласуется с флагом CRC"));
        }
        let padding = u32::from_be_bytes(prefix[6..10].try_into().unwrap()) as usize;
        if padding > body_size - frames_start {
            return Err(INVALID_EXT_PADDING.into());
        }
        return Ok((frames_start, Some(padding)));
    }

    if prefix.len() < 6 {
        return Err("Обрезанный расширенный заголовок ID3v2.4".into());
    }
    let size = decode_synchsafe(prefix[..4].try_into().unwrap())
        .ok_or("Некорректный synchsafe-размер расширенного заголовка ID3v2.4")?
        as usize;
    if !(6..=body_size).contains(&size) {
        return Err(format!("Недопустимый размер расширенного заголовка ID3v2.4: {size} Б"));
    }
    if prefix[4] != 1 {
        return Err(format!(
            "Неподдерживаемое число байтов флагов расширенного заголовка ID3v2.4: {}",
            prefix[4]
        ));
    }
    let flags = prefix[5];
    if flags & !0x70 != 0 {
        return Err(format!("Неизвестные флаги расширенного заголовка ID3v2.4 (0x{flags:02X})"));
    }
    let data = &prefix[..size.min(prefix.len())];
    let mut pos = 6;
    for (flag, len, label) in [(0x40, 0, "обновление"), (0x20, 5, "CRC"), (0x10, 1, "ограничения")] {
        if flags & flag == 0 {
            continue;
        }
        let end = pos + 1 + len;
        if end > data.len() || data[pos] as usize != len {
            return Err(format!("Некорректная длина поля «{label}» расширенного заголовка ID3v2.4"));
        }
        if flag == 0x20 && (data[pos + 1] > 0x0F || data[pos + 2..end].iter().any(|b| b & 0x80 != 0)) {
            return Err("Некорректное synchsafe-представление CRC в расширенном заголовке ID3v2.4".into());
        }
        pos = end;
    }
    if pos != size {
        return Err("В расширенном заголовке ID3v2.4 остались необъяснённые байты".into());
    }
    if flags & 0x40 != 0 {
        return Err("Связанное обновление ID3v2.4 (Tag is an update) не поддерживается".into());
    }
    Ok((size, None))
}

fn parse_frames_in_memory(block: &mut Id3v2Block, body: &[u8], mut pos: usize) {
    let end = body.len();
    let mut frame_index = 0usize;
    while pos < end {
        if body[pos] == 0 {
            if body[pos..end].iter().all(|&b| b == 0) {
                block.padding_len += end - pos;
                break;
            } else {
                block.has_structural_error = true;
                block.structural_error_message =
                    Some("Обнаружены ненулевые байты после padding внутри блока ID3v2".into());
                break;
            }
        }

        if block.version == Id3v2Version::V2_2 {
            if pos + 6 > end {
                block.has_structural_error = true;
                block.structural_error_message = Some("Обрезанный заголовок кадра ID3v2.2".into());
                break;
            }
            let id_bytes: [u8; 3] = [body[pos], body[pos + 1], body[pos + 2]];
            if !is_valid_frame_id_3(&id_bytes) {
                block.has_structural_error = true;
                block.structural_error_message = Some(format!(
                    "Некорректный идентификатор кадра ID3v2.2 по смещению {pos}"
                ));
                break;
            }
            let frame_size = ((body[pos + 3] as usize) << 16)
                | ((body[pos + 4] as usize) << 8)
                | (body[pos + 5] as usize);
            if pos + 6 + frame_size > end {
                block.has_structural_error = true;
                block.structural_error_message =
                    Some("Размер кадра ID3v2.2 выходит за границы блока".into());
                break;
            }
            let id_str = String::from_utf8_lossy(&id_bytes).into_owned();
            let payload = &body[pos + 6..pos + 6 + frame_size];
            let frame = decode_frame_payload(
                block.version,
                block.offset,
                frame_index,
                block.offset + 10 + pos as u64,
                6 + frame_size,
                &id_str,
                FrameStatusFlags::default(),
                FrameFormatFlags::default(),
                None,
                payload,
                None,
            );
            block.frames.push(frame);
            pos += 6 + frame_size;
            frame_index += 1;
        } else {
            // v2.3 in-memory (tag-unsynced)
            if pos + 10 > end {
                block.has_structural_error = true;
                block.structural_error_message = Some("Обрезанный заголовок кадра ID3v2.3".into());
                break;
            }
            let id_bytes: [u8; 4] = [body[pos], body[pos + 1], body[pos + 2], body[pos + 3]];
            if !is_valid_frame_id_4(&id_bytes) {
                block.has_structural_error = true;
                block.structural_error_message = Some(format!(
                    "Некорректный идентификатор кадра ID3v2.3 по смещению {pos}"
                ));
                break;
            }
            let frame_size = u32::from_be_bytes([
                body[pos + 4],
                body[pos + 5],
                body[pos + 6],
                body[pos + 7],
            ]) as usize;
            if pos + 10 + frame_size > end {
                block.has_structural_error = true;
                block.structural_error_message =
                    Some("Размер кадра ID3v2.3 выходит за границы блока".into());
                break;
            }
            let (status_flags, format_flags) = parse_v23_flags(body[pos + 8], body[pos + 9]);
            let id_str = String::from_utf8_lossy(&id_bytes).into_owned();
            let payload = &body[pos + 10..pos + 10 + frame_size];
            let frame = decode_frame_payload(
                block.version,
                block.offset,
                frame_index,
                block.offset + 10 + pos as u64,
                10 + frame_size,
                &id_str,
                status_flags,
                format_flags,
                None,
                payload,
                None,
            );
            block.frames.push(frame);
            pos += 10 + frame_size;
            frame_index += 1;
        }
    }
}

fn parse_v23_flags(b0: u8, b1: u8) -> (FrameStatusFlags, FrameFormatFlags) {
    let status = FrameStatusFlags {
        tag_alter_preservation: (b0 & 0x80) != 0,
        file_alter_preservation: (b0 & 0x40) != 0,
        read_only: (b0 & 0x20) != 0,
    };
    let format = FrameFormatFlags {
        unsync: false,
        dli: false,
        compression: (b1 & 0x80) != 0,
        encryption: (b1 & 0x40) != 0,
        grouping: (b1 & 0x20) != 0,
        unknown_bits: (b0 & 0x1F) != 0 || (b1 & 0x1F) != 0,
    };
    (status, format)
}

fn parse_v24_flags(b0: u8, b1: u8) -> (FrameStatusFlags, FrameFormatFlags) {
    let status = FrameStatusFlags {
        tag_alter_preservation: (b0 & 0x40) != 0,
        file_alter_preservation: (b0 & 0x20) != 0,
        read_only: (b0 & 0x10) != 0,
    };
    let format = FrameFormatFlags {
        grouping: (b1 & 0x40) != 0,
        compression: (b1 & 0x08) != 0,
        encryption: (b1 & 0x04) != 0,
        unsync: (b1 & 0x02) != 0,
        dli: (b1 & 0x01) != 0,
        unknown_bits: (b0 & 0x8F) != 0 || (b1 & 0xB0) != 0,
    };
    (status, format)
}

fn parse_frames_streaming<R: Read + Seek>(
    reader: &mut R,
    block: &mut Id3v2Block,
    body_file_offset: u64,
    mut pos: usize,
    end: usize,
) -> Result<(), std::io::Error> {
    let mut frame_index = 0usize;
    while pos < end {
        reader.seek(SeekFrom::Start(body_file_offset + pos as u64))?;
        let mut first = [0u8; 1];
        reader.read_exact(&mut first)?;
        if first[0] == 0 {
            let rem = end - pos;
            if verify_all_zeros(reader, body_file_offset + pos as u64, rem)? {
                block.padding_len += rem;
                break;
            } else {
                block.has_structural_error = true;
                block.structural_error_message =
                    Some("Обнаружены ненулевые байты после padding внутри блока ID3v2".into());
                break;
            }
        }

        let (hdr_len, id_str, raw_frame_size, status_flags, format_flags, exact_v24_hdr) =
            match block.version {
                Id3v2Version::V2_2 => {
                    if pos + 6 > end {
                        block.has_structural_error = true;
                        block.structural_error_message =
                            Some("Обрезанный заголовок кадра ID3v2.2".into());
                        break;
                    }
                    let mut fh = [0u8; 6];
                    fh[0] = first[0];
                    reader.read_exact(&mut fh[1..])?;
                    let id_b = [fh[0], fh[1], fh[2]];
                    if !is_valid_frame_id_3(&id_b) {
                        block.has_structural_error = true;
                        block.structural_error_message = Some(format!(
                            "Некорректный идентификатор кадра ID3v2.2 по смещению {pos}"
                        ));
                        break;
                    }
                    let sz = ((fh[3] as usize) << 16) | ((fh[4] as usize) << 8) | (fh[5] as usize);
                    (
                        6usize,
                        String::from_utf8_lossy(&id_b).into_owned(),
                        sz,
                        FrameStatusFlags::default(),
                        FrameFormatFlags::default(),
                        None,
                    )
                }
                Id3v2Version::V2_3 => {
                    if pos + 10 > end {
                        block.has_structural_error = true;
                        block.structural_error_message =
                            Some("Обрезанный заголовок кадра ID3v2.3".into());
                        break;
                    }
                    let mut fh = [0u8; 10];
                    fh[0] = first[0];
                    reader.read_exact(&mut fh[1..])?;
                    let id_b = [fh[0], fh[1], fh[2], fh[3]];
                    if !is_valid_frame_id_4(&id_b) {
                        block.has_structural_error = true;
                        block.structural_error_message = Some(format!(
                            "Некорректный идентификатор кадра ID3v2.3 по смещению {pos}"
                        ));
                        break;
                    }
                    let sz = u32::from_be_bytes([fh[4], fh[5], fh[6], fh[7]]) as usize;
                    let (sf, ff) = parse_v23_flags(fh[8], fh[9]);
                    (
                        10usize,
                        String::from_utf8_lossy(&id_b).into_owned(),
                        sz,
                        sf,
                        ff,
                        None,
                    )
                }
                Id3v2Version::V2_4 => {
                    if pos + 10 > end {
                        block.has_structural_error = true;
                        block.structural_error_message =
                            Some("Обрезанный заголовок кадра ID3v2.4".into());
                        break;
                    }
                    let mut fh = [0u8; 10];
                    fh[0] = first[0];
                    reader.read_exact(&mut fh[1..])?;
                    let id_b = [fh[0], fh[1], fh[2], fh[3]];
                    if !is_valid_frame_id_4(&id_b) {
                        block.has_structural_error = true;
                        block.structural_error_message = Some(format!(
                            "Некорректный идентификатор кадра ID3v2.4 по смещению {pos}"
                        ));
                        break;
                    }
                    let Some(sz) = decode_synchsafe([fh[4], fh[5], fh[6], fh[7]]) else {
                        block.has_structural_error = true;
                        block.structural_error_message = Some(format!(
                            "Некорректный synchsafe-размер кадра {} в ID3v2.4",
                            String::from_utf8_lossy(&id_b)
                        ));
                        break;
                    };
                    let (sf, ff) = parse_v24_flags(fh[8], fh[9]);
                    let exact = if !block.has_unsync && ff.is_zero() {
                        Some(fh)
                    } else {
                        None
                    };
                    (
                        10usize,
                        String::from_utf8_lossy(&id_b).into_owned(),
                        sz as usize,
                        sf,
                        ff,
                        exact,
                    )
                }
            };

        if pos + hdr_len + raw_frame_size > end {
            block.has_structural_error = true;
            block.structural_error_message = Some(format!(
                "Размер кадра {id_str} ({raw_frame_size} Б) выходит за границы блока {}",
                block.version.label()
            ));
            break;
        }

        let payload_file_offset = body_file_offset + (pos + hdr_len) as u64;
        let frame_file_offset = body_file_offset + pos as u64;

        // Per T4: for v2.4, determine whether this frame needs single-pass unsync removal
        let strip_unsync_v24 =
            block.version == Id3v2Version::V2_4 && (block.has_unsync || format_flags.unsync);

        // Stream-parse huge binary frames (> 16 KiB) without buffering full image/object in RAM!
        let target_id_opt = map_id_to_v24(block.version, &id_str);

        let frame = if format_flags.has_unsupported() {
            // Unsupported format flags (compression, encryption, grouping, unknown bits)
            let blob = stream_hash_slice(reader, payload_file_offset, raw_frame_size, false)?;
            RawId3v2Frame {
                original_id: id_str,
                target_v24_id: target_id_opt,
                source_version: block.version,
                block_offset: block.offset,
                frame_index,
                raw_frame_offset: frame_file_offset,
                raw_frame_len: hdr_len + raw_frame_size,
                payload_data_offset: Some(payload_file_offset),
                payload_data_raw_len: Some(raw_frame_size),
                payload_strip_unsync: false,
                status_flags,
                format_flags,
                exact_v24_header: exact_v24_hdr,
                readonly_logical_payload: if status_flags.read_only {
                    Some(blob.clone())
                } else {
                    None
                },
                content: ParsedFrameContent::Unsupported {
                    reason: describe_unsupported_flags(format_flags),
                    raw_payload: Some(blob),
                },
            }
        } else if raw_frame_size > 16_384
            && is_streamable_binary_frame(target_id_opt.as_deref(), block.version)
        {
            parse_large_frame_streaming(
                reader,
                block.version,
                block.offset,
                frame_index,
                frame_file_offset,
                hdr_len + raw_frame_size,
                &id_str,
                target_id_opt,
                status_flags,
                format_flags,
                exact_v24_hdr,
                payload_file_offset,
                raw_frame_size,
                strip_unsync_v24,
            )?
        } else {
            // Small frame (<= 16 KiB) or text/lyrics frame: read payload directly
            reader.seek(SeekFrom::Start(payload_file_offset))?;
            let mut raw_data = vec![0u8; raw_frame_size];
            reader.read_exact(&mut raw_data)?;

            // Handle v2.4 DLI + single-pass unsync (T4!)
            let (logical_slice, dli_err, data_file_off) = if block.version == Id3v2Version::V2_4 {
                match extract_v24_logical_payload(&raw_data, format_flags.dli, strip_unsync_v24) {
                    Ok((logical, dli_len)) => {
                        let off = payload_file_offset + dli_len as u64;
                        (logical, None, Some((off, raw_frame_size - dli_len, strip_unsync_v24)))
                    }
                    Err(e) => (Vec::new(), Some(e), None),
                }
            } else {
                (raw_data, None, Some((payload_file_offset, raw_frame_size, false)))
            };

            if let Some(err) = dli_err {
                let blob = stream_hash_slice(reader, payload_file_offset, raw_frame_size, false)?;
                RawId3v2Frame {
                    original_id: id_str,
                    target_v24_id: target_id_opt,
                    source_version: block.version,
                    block_offset: block.offset,
                    frame_index,
                    raw_frame_offset: frame_file_offset,
                    raw_frame_len: hdr_len + raw_frame_size,
                    payload_data_offset: Some(payload_file_offset),
                    payload_data_raw_len: Some(raw_frame_size),
                    payload_strip_unsync: false,
                    status_flags,
                    format_flags,
                    exact_v24_header: exact_v24_hdr,
                    readonly_logical_payload: if status_flags.read_only {
                        Some(blob.clone())
                    } else {
                        None
                    },
                    content: ParsedFrameContent::Unsupported {
                        reason: err,
                        raw_payload: Some(blob),
                    },
                }
            } else {
                decode_frame_payload(
                    block.version,
                    block.offset,
                    frame_index,
                    frame_file_offset,
                    hdr_len + raw_frame_size,
                    &id_str,
                    status_flags,
                    format_flags,
                    exact_v24_hdr,
                    &logical_slice,
                    data_file_off,
                )
            }
        };

        block.frames.push(frame);
        pos += hdr_len + raw_frame_size;
        frame_index += 1;
    }

    Ok(())
}

fn verify_all_zeros<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    len: usize,
) -> Result<bool, std::io::Error> {
    reader.seek(SeekFrom::Start(offset))?;
    let mut rem = len;
    let mut buf = [0u8; 8192];
    while rem > 0 {
        let want = rem.min(buf.len());
        reader.read_exact(&mut buf[..want])?;
        if buf[..want].iter().any(|&b| b != 0) {
            return Ok(false);
        }
        rem -= want;
    }
    Ok(true)
}

/// Stream-hash a slice from disk (optionally applying single-pass unsync removal on the fly)
/// without keeping the slice in RAM!
fn stream_hash_slice<R: Read + Seek>(
    reader: &mut R,
    file_offset: u64,
    raw_len: usize,
    strip_unsync: bool,
) -> Result<BlobData, std::io::Error> {
    reader.seek(SeekFrom::Start(file_offset))?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 16_384];
    let mut rem = raw_len;
    let mut logical_len = 0usize;
    let mut prev_ff = false;

    while rem > 0 {
        let want = rem.min(buf.len());
        reader.read_exact(&mut buf[..want])?;
        if !strip_unsync {
            hasher.update(&buf[..want]);
            logical_len += want;
        } else {
            let mut decoded = Vec::with_capacity(want);
            for &b in &buf[..want] {
                if prev_ff && b == 0x00 {
                    prev_ff = false;
                    continue;
                }
                decoded.push(b);
                prev_ff = b == 0xFF;
            }
            hasher.update(&decoded);
            logical_len += decoded.len();
        }
        rem -= want;
    }

    Ok(BlobData::FileSlice {
        file_offset,
        raw_len,
        logical_len,
        strip_unsync,
        sha256: hasher.finalize_hex(),
    })
}

fn is_streamable_binary_frame(target_id: Option<&str>, ver: Id3v2Version) -> bool {
    match target_id {
        Some("APIC" | "GEOB" | "PRIV" | "UFID" | "MCDI" | "ETCO" | "MLLT" | "SYTC" | "RVRB" | "POSS" | "SEEK" | "ASPI" | "SIGN") => true,
        Some(id) if ver == Id3v2Version::V2_4 && !is_general_text_id(id) && !is_general_url_id(id)
            && !matches!(id, "TXXX" | "WXXX" | "COMM" | "USLT" | "SYLT" | "TIPL" | "TMCL") => true,
        Some(_) if ver == Id3v2Version::V2_3 => {
            let id = target_id.unwrap();
            !is_general_text_id(id)
                && !is_general_url_id(id)
                && !matches!(id, "TXXX" | "WXXX" | "COMM" | "USLT" | "SYLT" | "IPLS" | "TSIZ")
        }
        None => true,
        _ => false,
    }
}

/// Extract v2.4 logical payload: validate & strip 4-byte synchsafe DLI (if present),
/// then undo unsync EXACTLY ONCE (if `strip_unsync`), then verify decoded length == DLI!
fn extract_v24_logical_payload(
    raw_data: &[u8],
    has_dli: bool,
    strip_unsync: bool,
) -> Result<(Vec<u8>, usize), String> {
    let (expected_dli, body, dli_len) = if has_dli {
        if raw_data.len() < 4 {
            return Err("Повреждённый data-length indicator (меньше 4 байт)".into());
        }
        let Some(dli) = decode_synchsafe([raw_data[0], raw_data[1], raw_data[2], raw_data[3]]) else {
            return Err("Некорректный synchsafe-размер в data-length indicator (DLI)".into());
        };
        (Some(dli as usize), &raw_data[4..], 4usize)
    } else {
        (None, raw_data, 0usize)
    };

    let logical = if strip_unsync {
        undo_unsync(body)
    } else {
        body.to_vec()
    };

    if let Some(expected) = expected_dli {
        if logical.len() != expected {
            return Err(format!(
                "Несоответствие data-length indicator (DLI): указано {expected} Б, фактически {} Б",
                logical.len()
            ));
        }
    }

    Ok((logical, dli_len))
}

#[allow(clippy::too_many_arguments)]
fn parse_large_frame_streaming<R: Read + Seek>(
    reader: &mut R,
    version: Id3v2Version,
    block_offset: u64,
    frame_index: usize,
    raw_frame_offset: u64,
    raw_frame_len: usize,
    original_id: &str,
    target_v24_id: Option<String>,
    status_flags: FrameStatusFlags,
    format_flags: FrameFormatFlags,
    exact_v24_header: Option<[u8; 10]>,
    payload_file_offset: u64,
    raw_payload_len: usize,
    strip_unsync_v24: bool,
) -> Result<RawId3v2Frame, std::io::Error> {
    // Handle optional DLI first for v2.4
    let (expected_dli, data_start_offset, data_raw_len) =
        if version == Id3v2Version::V2_4 && format_flags.dli {
            if raw_payload_len < 4 {
                let blob = stream_hash_slice(reader, payload_file_offset, raw_payload_len, false)?;
                return Ok(RawId3v2Frame {
                    original_id: original_id.to_string(),
                    target_v24_id,
                    source_version: version,
                    block_offset,
                    frame_index,
                    raw_frame_offset,
                    raw_frame_len,
                    payload_data_offset: Some(payload_file_offset),
                    payload_data_raw_len: Some(raw_payload_len),
                    payload_strip_unsync: false,
                    status_flags,
                    format_flags,
                    exact_v24_header,
                    readonly_logical_payload: if status_flags.read_only {
                        Some(blob.clone())
                    } else {
                        None
                    },
                    content: ParsedFrameContent::Unsupported {
                        reason: "Повреждённый data-length indicator (меньше 4 байт)".into(),
                        raw_payload: Some(blob),
                    },
                });
            }
            reader.seek(SeekFrom::Start(payload_file_offset))?;
            let mut dli_b = [0u8; 4];
            reader.read_exact(&mut dli_b)?;
            let Some(dli) = decode_synchsafe(dli_b) else {
                let blob = stream_hash_slice(reader, payload_file_offset, raw_payload_len, false)?;
                return Ok(RawId3v2Frame {
                    original_id: original_id.to_string(),
                    target_v24_id,
                    source_version: version,
                    block_offset,
                    frame_index,
                    raw_frame_offset,
                    raw_frame_len,
                    payload_data_offset: Some(payload_file_offset),
                    payload_data_raw_len: Some(raw_payload_len),
                    payload_strip_unsync: false,
                    status_flags,
                    format_flags,
                    exact_v24_header,
                    readonly_logical_payload: if status_flags.read_only {
                        Some(blob.clone())
                    } else {
                        None
                    },
                    content: ParsedFrameContent::Unsupported {
                        reason: "Некорректный synchsafe-размер в DLI".into(),
                        raw_payload: Some(blob),
                    },
                });
            };
            (Some(dli as usize), payload_file_offset + 4, raw_payload_len - 4)
        } else {
            (None, payload_file_offset, raw_payload_len)
        };

    // Stream-hash full logical payload to check DLI and build BlobData::FileSlice!
    let full_blob = stream_hash_slice(reader, data_start_offset, data_raw_len, strip_unsync_v24)?;
    if let Some(expected) = expected_dli {
        if full_blob.logical_len() != expected {
            return Ok(RawId3v2Frame {
                original_id: original_id.to_string(),
                target_v24_id,
                source_version: version,
                block_offset,
                frame_index,
                raw_frame_offset,
                raw_frame_len,
                payload_data_offset: Some(data_start_offset),
                payload_data_raw_len: Some(data_raw_len),
                payload_strip_unsync: strip_unsync_v24,
                status_flags,
                format_flags,
                exact_v24_header,
                readonly_logical_payload: if status_flags.read_only {
                    Some(full_blob.clone())
                } else {
                    None
                },
                content: ParsedFrameContent::Unsupported {
                    reason: format!(
                        "Несоответствие DLI: указано {expected} Б, фактически {} Б",
                        full_blob.logical_len()
                    ),
                    raw_payload: Some(full_blob),
                },
            });
        }
    }

    // Read small header prefix (up to 4096 bytes) to inspect APIC/PIC/GEOB/PRIV/UFID metadata
    let prefix_raw_len = data_raw_len.min(4096);
    reader.seek(SeekFrom::Start(data_start_offset))?;
    let mut prefix_raw = vec![0u8; prefix_raw_len];
    reader.read_exact(&mut prefix_raw)?;

    let ro_blob = if status_flags.read_only {
        Some(full_blob.clone())
    } else {
        None
    };

    let content = match target_v24_id.as_deref() {
        Some("APIC") => {
            parse_large_picture_from_prefix(
                reader,
                version,
                &prefix_raw,
                data_start_offset,
                data_raw_len,
                strip_unsync_v24,
            )?
        }
        Some("GEOB") => {
            let prefix_logical = if strip_unsync_v24 {
                undo_unsync(&prefix_raw)
            } else {
                prefix_raw
            };
            let (desc_key, mime_prev, fname_prev) = parse_geob_header_preview(&prefix_logical);
            ParsedFrameContent::Geob {
                description_key: desc_key,
                mime_preview: mime_prev,
                filename_preview: fname_prev,
                raw_payload: full_blob,
            }
        }
        Some("PRIV") => {
            let prefix_logical = if strip_unsync_v24 {
                undo_unsync(&prefix_raw)
            } else {
                prefix_raw.clone()
            };
            if let Some(nul) = prefix_logical.iter().position(|&b| b == 0) {
                let owner = decode_latin1(&prefix_logical[..nul]);
                let raw_hdr_consumed = raw_offset_for_logical_len(&prefix_raw, nul + 1, strip_unsync_v24);
                let data_blob = stream_hash_slice(
                    reader,
                    data_start_offset + raw_hdr_consumed as u64,
                    data_raw_len - raw_hdr_consumed,
                    strip_unsync_v24,
                )?;
                ParsedFrameContent::Priv {
                    owner,
                    data: data_blob,
                    raw_payload: full_blob,
                }
            } else {
                ParsedFrameContent::Unsupported {
                    reason: "Повреждённый кадр PRIV (отсутствует разделитель владельца)".into(),
                    raw_payload: Some(full_blob),
                }
            }
        }
        Some("UFID") => {
            let prefix_logical = if strip_unsync_v24 {
                undo_unsync(&prefix_raw)
            } else {
                prefix_raw.clone()
            };
            if let Some(nul) = prefix_logical.iter().position(|&b| b == 0) {
                let owner = decode_latin1(&prefix_logical[..nul]);
                let raw_hdr_consumed = raw_offset_for_logical_len(&prefix_raw, nul + 1, strip_unsync_v24);
                let id_blob = stream_hash_slice(
                    reader,
                    data_start_offset + raw_hdr_consumed as u64,
                    data_raw_len - raw_hdr_consumed,
                    strip_unsync_v24,
                )?;
                ParsedFrameContent::Ufid {
                    owner,
                    identifier: id_blob,
                    raw_payload: full_blob,
                }
            } else {
                ParsedFrameContent::Unsupported {
                    reason: "Повреждённый кадр UFID (отсутствует разделитель владельца)".into(),
                    raw_payload: Some(full_blob),
                }
            }
        }
        Some("MCDI") => ParsedFrameContent::Mcdi { toc: full_blob },
        Some(id) if is_dependent_frame(id) => ParsedFrameContent::DependentFrame {
            reason: format!(
                "Кадр {id} зависит от смещений/структуры тега и не может копироваться вслепую при пересборке"
            ),
            raw_payload: full_blob,
            exact_v24_header,
        },
        Some(id) if version == Id3v2Version::V2_4 || is_v23_compatible_opaque(id) => {
            ParsedFrameContent::OpaqueCompatible {
                raw_payload: full_blob,
                exact_v24_header,
            }
        }
        _ => ParsedFrameContent::Unsupported {
            reason: format!(
                "Неподдерживаемый бинарный кадр {original_id} из {}",
                version.label()
            ),
            raw_payload: Some(full_blob),
        },
    };

    Ok(RawId3v2Frame {
        original_id: original_id.to_string(),
        target_v24_id,
        source_version: version,
        block_offset,
        frame_index,
        raw_frame_offset,
        raw_frame_len,
        payload_data_offset: Some(data_start_offset),
        payload_data_raw_len: Some(data_raw_len),
        payload_strip_unsync: strip_unsync_v24,
        status_flags,
        format_flags,
        exact_v24_header,
        readonly_logical_payload: ro_blob,
        content,
    })
}

/// Given raw bytes (possibly unsynced) and a logical byte count `logical_pos`, find how many raw bytes
/// correspond to `logical_pos` decoded bytes.
fn raw_offset_for_logical_len(raw: &[u8], logical_pos: usize, strip_unsync: bool) -> usize {
    if !strip_unsync {
        return logical_pos.min(raw.len());
    }
    let mut i = 0usize;
    let mut log = 0usize;
    while i < raw.len() && log < logical_pos {
        if raw[i] == 0xFF && i + 1 < raw.len() && raw[i + 1] == 0x00 {
            i += 2;
        } else {
            i += 1;
        }
        log += 1;
    }
    i
}

fn parse_large_picture_from_prefix<R: Read + Seek>(
    reader: &mut R,
    version: Id3v2Version,
    prefix_raw: &[u8],
    data_start_offset: u64,
    data_raw_len: usize,
    strip_unsync: bool,
) -> Result<ParsedFrameContent, std::io::Error> {
    let prefix = if strip_unsync {
        undo_unsync(prefix_raw)
    } else {
        prefix_raw.to_vec()
    };
    if prefix.len() < 6 {
        let blob = stream_hash_slice(reader, data_start_offset, data_raw_len, strip_unsync)?;
        return Ok(ParsedFrameContent::Unsupported {
            reason: "Повреждённый кадр изображения (слишком короткий)".into(),
            raw_payload: Some(blob),
        });
    }
    let enc = prefix[0];
    if enc > 3 {
        let blob = stream_hash_slice(reader, data_start_offset, data_raw_len, strip_unsync)?;
        return Ok(ParsedFrameContent::Unsupported {
            reason: format!("Некорректная кодировка {enc} в кадре изображения"),
            raw_payload: Some(blob),
        });
    }
    let (mime_type, pic_type, desc_start_logical) = if version == Id3v2Version::V2_2 {
        let fmt = [prefix[1], prefix[2], prefix[3]];
        (v22_pic_format_to_mime(&fmt), prefix[4], 5usize)
    } else {
        let Some(nul) = prefix[1..].iter().position(|&b| b == 0) else {
            let blob = stream_hash_slice(reader, data_start_offset, data_raw_len, strip_unsync)?;
            return Ok(ParsedFrameContent::Unsupported {
                reason: "Не найден разделитель MIME-типа в кадре APIC".into(),
                raw_payload: Some(blob),
            });
        };
        let mime = decode_latin1(&prefix[1..1 + nul]);
        let pt_pos = 1 + nul + 1;
        if pt_pos >= prefix.len() {
            let blob = stream_hash_slice(reader, data_start_offset, data_raw_len, strip_unsync)?;
            return Ok(ParsedFrameContent::Unsupported {
                reason: "Обрезанный кадр APIC".into(),
                raw_payload: Some(blob),
            });
        }
        (mime, prefix[pt_pos], pt_pos + 1)
    };

    let Some((desc_bytes, after_desc)) = split_nul_terminated(&prefix[desc_start_logical..], enc) else {
        let blob = stream_hash_slice(reader, data_start_offset, data_raw_len, strip_unsync)?;
        return Ok(ParsedFrameContent::Unsupported {
            reason: "Не найден разделитель описания в кадре изображения".into(),
            raw_payload: Some(blob),
        });
    };
    let img_start_logical = prefix.len() - after_desc.len();
    let img_start_raw = raw_offset_for_logical_len(prefix_raw, img_start_logical, strip_unsync);
    let img_blob = stream_hash_slice(
        reader,
        data_start_offset + img_start_raw as u64,
        data_raw_len - img_start_raw,
        strip_unsync,
    )?;
    let description = RawTextComponent::decode(enc, desc_bytes);
    Ok(ParsedFrameContent::Picture {
        encoding_byte: enc,
        mime_type: normalize_mime(&mime_type),
        picture_type: pic_type,
        description,
        data: img_blob,
    })
}

fn normalize_mime(mime: &str) -> String {
    let m = mime.trim();
    if m.eq_ignore_ascii_case("image/jpg") || m.eq_ignore_ascii_case("jpg") || m.eq_ignore_ascii_case("jpeg") {
        "image/jpeg".into()
    } else if m.eq_ignore_ascii_case("png") {
        "image/png".into()
    } else if m.is_empty() {
        "image/".into()
    } else {
        m.to_string()
    }
}

fn describe_unsupported_flags(ff: FrameFormatFlags) -> String {
    let mut parts = Vec::new();
    if ff.compression {
        parts.push("сжатие");
    }
    if ff.encryption {
        parts.push("шифрование");
    }
    if ff.grouping {
        parts.push("группировка");
    }
    if ff.unknown_bits {
        parts.push("неизвестные флаги");
    }
    format!(
        "Кадр использует неподдерживаемые форматные флаги ({})",
        parts.join(", ")
    )
}

fn parse_geob_header_preview(payload: &[u8]) -> (Option<String>, String, String) {
    if payload.len() < 4 {
        return (None, String::new(), String::new());
    }
    let enc = payload[0];
    if enc > 3 {
        return (None, String::new(), String::new());
    }
    let Some(mime_nul) = payload[1..].iter().position(|&b| b == 0) else {
        return (None, String::new(), String::new());
    };
    let mime = decode_latin1(&payload[1..1 + mime_nul]);
    let rest = &payload[1 + mime_nul + 1..];
    let Some((fname_bytes, rest2)) = split_nul_terminated(rest, enc) else {
        return (None, mime, String::new());
    };
    let fname = RawTextComponent::decode(enc, fname_bytes).decoded_initial;
    let Some((desc_bytes, _)) = split_nul_terminated(rest2, enc) else {
        return (None, mime, fname);
    };
    let desc = RawTextComponent::decode(enc, desc_bytes).decoded_initial;
    (Some(desc), mime, fname)
}

#[allow(clippy::too_many_arguments)]
fn decode_frame_payload(
    version: Id3v2Version,
    block_offset: u64,
    frame_index: usize,
    raw_frame_offset: u64,
    raw_frame_len: usize,
    original_id: &str,
    status_flags: FrameStatusFlags,
    format_flags: FrameFormatFlags,
    exact_v24_header: Option<[u8; 10]>,
    payload: &[u8],
    file_loc: Option<(u64, usize, bool)>,
) -> RawId3v2Frame {
    let target_v24_id = map_id_to_v24(version, original_id);
    let (payload_data_offset, payload_data_raw_len, payload_strip_unsync) = match file_loc {
        Some((off, len, su)) => (Some(off), Some(len), su),
        None => (None, None, false),
    };

    if format_flags.has_unsupported() {
        return RawId3v2Frame {
            original_id: original_id.to_string(),
            target_v24_id,
            source_version: version,
            block_offset,
            frame_index,
            raw_frame_offset,
            raw_frame_len,
            payload_data_offset,
            payload_data_raw_len,
            payload_strip_unsync,
            status_flags,
            format_flags,
            exact_v24_header,
            readonly_logical_payload: if status_flags.read_only {
                Some(BlobData::inline(payload.to_vec()))
            } else {
                None
            },
            content: ParsedFrameContent::Unsupported {
                reason: describe_unsupported_flags(format_flags),
                raw_payload: Some(BlobData::inline(payload.to_vec())),
            },
        };
    }

    let content = match target_v24_id.as_deref() {
        None => ParsedFrameContent::Unsupported {
            reason: format!(
                "Кадр {original_id} из ID3v2.2 не имеет стандартного соответствия в ID3v2.4"
            ),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        },
        Some("TSIZ") => {
            let disp = if payload.len() >= 2 && payload[0] <= 3 {
                RawTextComponent::decode(payload[0], trim_trailing_nul(&payload[1..], payload[0]))
                    .decoded_initial
            } else {
                format!("{} Б", payload.len())
            };
            ParsedFrameContent::AutoExcludedObsolete {
                reason: "Устаревший вычисляемый размер исходного файла (TSIZ) не переносится в ID3v2.4".into(),
                display_value: disp,
            }
        }
        Some("RVAD" | "EQUA") => ParsedFrameContent::Unsupported {
            reason: format!(
                "Кадр {original_id} ({}) не преобразуется автоматически в первой версии (переименование в RVA2/EQU2 запрещено)",
                version.label()
            ),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        },
        Some(id) if is_dependent_frame(id) => ParsedFrameContent::DependentFrame {
            reason: format!(
                "Кадр {id} зависит от структуры/смещений тега и требует решения при пересборке"
            ),
            raw_payload: BlobData::inline(payload.to_vec()),
            exact_v24_header,
        },
        Some("TXXX") => parse_txxx(payload),
        Some("WXXX") => parse_wxxx(payload),
        Some("COMM") => parse_comm_or_uslt(payload, true),
        Some("USLT") => parse_comm_or_uslt(payload, false),
        Some("SYLT") => parse_sylt(version, original_id, payload),
        Some("APIC") => parse_picture_inline(version, payload),
        Some("TIPL" | "TMCL" | "IPLS") => parse_involved_people(original_id, payload),
        Some("UFID") => parse_ufid(payload),
        Some("PRIV") => parse_priv(payload),
        Some("POPM") => parse_popm(payload),
        Some("PCNT") => parse_pcnt(payload),
        Some("MCDI") => {
            if payload.is_empty() {
                ParsedFrameContent::Unsupported {
                    reason: "Пустой кадр MCDI".into(),
                    raw_payload: Some(BlobData::inline(payload.to_vec())),
                }
            } else {
                ParsedFrameContent::Mcdi {
                    toc: BlobData::inline(payload.to_vec()),
                }
            }
        }
        Some("GEOB") => {
            let (desc_key, mime_prev, fname_prev) = parse_geob_header_preview(payload);
            ParsedFrameContent::Geob {
                description_key: desc_key,
                mime_preview: mime_prev,
                filename_preview: fname_prev,
                raw_payload: BlobData::inline(payload.to_vec()),
            }
        }
        Some(id) if is_general_text_id(id) => parse_text_frame(id, payload),
        Some(id) if is_general_url_id(id) => parse_url_frame(id, payload),
        Some(id) if version == Id3v2Version::V2_4 || is_v23_compatible_opaque(id) => {
            ParsedFrameContent::OpaqueCompatible {
                raw_payload: BlobData::inline(payload.to_vec()),
                exact_v24_header,
            }
        }
        Some(id) => ParsedFrameContent::Unsupported {
            reason: format!(
                "Бинарный кадр {id} из {} не входит в проверенный список совместимых структур",
                version.label()
            ),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        },
    };

    RawId3v2Frame {
        original_id: original_id.to_string(),
        target_v24_id,
        source_version: version,
        block_offset,
        frame_index,
        raw_frame_offset,
        raw_frame_len,
        payload_data_offset,
        payload_data_raw_len,
        payload_strip_unsync,
        status_flags,
        format_flags,
        exact_v24_header,
        readonly_logical_payload: if status_flags.read_only {
            Some(BlobData::inline(payload.to_vec()))
        } else {
            None
        },
        content,
    }
}

fn parse_text_frame(id: &str, payload: &[u8]) -> ParsedFrameContent {
    if payload.is_empty() {
        return ParsedFrameContent::Unsupported {
            reason: format!("Некорректная структура текстового кадра {id} (отсутствует байт кодировки)"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let enc = payload[0];
    if enc > 3 {
        return ParsedFrameContent::Unsupported {
            reason: format!("Некорректный байт кодировки {enc} в текстовом кадре {id}"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let body = &payload[1..];
    if (enc == 1 || enc == 2) && body.len() % 2 != 0 {
        return ParsedFrameContent::Unsupported {
            reason: format!("Некорректная длина UTF-16 в текстовом кадре {id}"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let parts = split_text_values(body, enc);
    let values = parts
        .into_iter()
        .map(|p| RawTextComponent::decode(enc, p))
        .collect();
    ParsedFrameContent::Text {
        encoding_byte: enc,
        values,
    }
}

fn parse_txxx(payload: &[u8]) -> ParsedFrameContent {
    if payload.is_empty() || payload[0] > 3 {
        return ParsedFrameContent::Unsupported {
            reason: "Некорректная структура кадра TXXX".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let enc = payload[0];
    let Some((desc_bytes, rest)) = split_nul_terminated(&payload[1..], enc) else {
        return ParsedFrameContent::Unsupported {
            reason: "В кадре TXXX отсутствует разделитель описания".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    };
    let description = RawTextComponent::decode(enc, desc_bytes);
    let parts = split_text_values(rest, enc);
    let values = if parts.is_empty() {
        vec![RawTextComponent::decode(enc, &[])]
    } else {
        parts
            .into_iter()
            .map(|p| RawTextComponent::decode(enc, p))
            .collect()
    };
    ParsedFrameContent::UserText {
        encoding_byte: enc,
        description,
        values,
    }
}

fn url_without_padding(bytes: &[u8]) -> Result<&[u8], &'static str> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    if bytes[end..].iter().any(|&b| b != 0) {
        return Err("ненулевые данные после терминатора URL");
    }
    let url = &bytes[..end];
    if url.iter().any(|&b| b < 0x20 || b == 0x7F) {
        return Err("управляющие байты в URL");
    }
    Ok(url)
}

fn parse_url_frame(id: &str, payload: &[u8]) -> ParsedFrameContent {
    match url_without_padding(payload) {
        Ok(url) => ParsedFrameContent::Url { url: decode_latin1(url) },
        Err(reason) => ParsedFrameContent::Unsupported {
            reason: format!("Кадр {id}: {reason}"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        },
    }
}

fn parse_wxxx(payload: &[u8]) -> ParsedFrameContent {
    if payload.is_empty() || payload[0] > 3 {
        return ParsedFrameContent::Unsupported {
            reason: "Некорректная структура кадра WXXX".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let enc = payload[0];
    let Some((desc_bytes, rest)) = split_nul_terminated(&payload[1..], enc) else {
        return ParsedFrameContent::Unsupported {
            reason: "В кадре WXXX отсутствует разделитель описания".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    };
    let url_slice = match url_without_padding(rest) {
        Ok(url) => url,
        Err(reason) => return ParsedFrameContent::Unsupported {
            reason: format!("Кадр WXXX: {reason}"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        },
    };
    ParsedFrameContent::UserUrl {
        encoding_byte: enc,
        description: RawTextComponent::decode(enc, desc_bytes),
        url: decode_latin1(url_slice),
    }
}

fn parse_comm_or_uslt(payload: &[u8], is_comm: bool) -> ParsedFrameContent {
    let kind = if is_comm { "COMM" } else { "USLT" };
    if payload.len() < 5 || payload[0] > 3 {
        return ParsedFrameContent::Unsupported {
            reason: format!("Некорректная структура кадра {kind}"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let enc = payload[0];
    let lang_bytes = &payload[1..4];
    if !valid_language(lang_bytes) {
        return ParsedFrameContent::Unsupported {
            reason: format!("Кадр {kind} – повреждён код языка ({:02X} {:02X} {:02X})",
                lang_bytes[0], lang_bytes[1], lang_bytes[2]),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let language = std::str::from_utf8(lang_bytes).expect("ASCII language").to_owned();
    let Some((desc_bytes, text_rest)) = split_nul_terminated(&payload[4..], enc) else {
        return ParsedFrameContent::Unsupported {
            reason: format!("В кадре {kind} отсутствует разделитель описания"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    };
    let text_bytes = trim_trailing_nul(text_rest, enc);
    let description = RawTextComponent::decode(enc, desc_bytes);
    let text = RawTextComponent::decode(enc, text_bytes);
    if is_comm {
        ParsedFrameContent::Comment {
            encoding_byte: enc,
            language,
            description,
            text,
        }
    } else {
        ParsedFrameContent::UnsyncLyrics {
            encoding_byte: enc,
            language,
            description,
            text,
        }
    }
}

pub(crate) fn valid_language(bytes: &[u8]) -> bool {
    bytes.len() == 3 && bytes.iter().all(u8::is_ascii_alphabetic)
}

pub(crate) fn valid_sylt_header(version: Id3v2Version, language: &[u8], unit: u8, kind: u8) -> bool {
    valid_language(language)
        && matches!(unit, 1 | 2) && kind <= sylt_max_kind(version)
}

fn sylt_max_kind(version: Id3v2Version) -> u8 {
    match version {
        Id3v2Version::V2_2 => 5,
        Id3v2Version::V2_3 => 6,
        Id3v2Version::V2_4 => 8,
    }
}

fn parse_sylt(version: Id3v2Version, id: &str, payload: &[u8]) -> ParsedFrameContent {
    let invalid = |reason: String| ParsedFrameContent::Unsupported {
            reason: format!("Кадр {id} · {} – {reason}", version.label()),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
    };
    if payload.len() < 7 {
        return invalid("обрезан заголовок или разделитель описания".into());
    }
    let enc = payload[0];
    let max_encoding = if version == Id3v2Version::V2_4 { 3 } else { 1 };
    if enc > max_encoding {
        return invalid(format!("неподдерживаемый байт кодировки {enc:02X}"));
    }
    let lang_bytes = &payload[1..4];
    if !valid_language(lang_bytes) {
        return invalid(format!("повреждён код языка ({:02X} {:02X} {:02X})", lang_bytes[0], lang_bytes[1], lang_bytes[2]));
    }
    let language = std::str::from_utf8(lang_bytes).expect("ASCII language").to_owned();
    let timestamp_format = payload[4];
    if !matches!(timestamp_format, 1 | 2) {
        return invalid(format!("неизвестный формат временной метки {timestamp_format:02X}"));
    }
    let content_type = payload[5];
    if content_type > sylt_max_kind(version) {
        return invalid(format!("неизвестный тип содержимого {content_type:02X}"));
    }
    let Some((desc_bytes, mut rest)) = split_nul_terminated(&payload[6..], enc) else {
        return invalid("отсутствует разделитель описания".into());
    };
    let description = RawTextComponent::decode(enc, desc_bytes);
    if let Some(error) = &description.unicode_error {
        return invalid(format!("повреждено описание ({error})"));
    }
    let mut byte_order = (enc == 1).then(|| desc_bytes.get(..2)).flatten();
    let mut fragments = Vec::new();
    while !rest.is_empty() {
        let number = fragments.len() + 1;
        let Some((seg_bytes, after_seg)) = split_nul_terminated(rest, enc) else {
            return invalid(format!("отсутствует разделитель фрагмента {number}"));
        };
        if after_seg.len() < 4 {
            return invalid(format!("обрезана временная метка фрагмента {number}"));
        }
        let text = RawTextComponent::decode(enc, seg_bytes);
        if let Some(error) = &text.unicode_error {
            return invalid(format!("повреждён текст фрагмента {number} ({error})"));
        }
        if enc == 1 && let Some(order) = seg_bytes.get(..2) {
            if order != *byte_order.get_or_insert(order) {
                return invalid(format!("изменился порядок байтов UTF-16 во фрагменте {number}"));
            }
        }
        let ts = u32::from_be_bytes([after_seg[0], after_seg[1], after_seg[2], after_seg[3]]);
        fragments.push(SyltFragment { text, timestamp: ts });
        rest = &after_seg[4..];
    }
    ParsedFrameContent::SyncLyrics {
        encoding_byte: enc,
        language,
        timestamp_format,
        content_type,
        description,
        fragments,
    }
}

fn parse_picture_inline(version: Id3v2Version, payload: &[u8]) -> ParsedFrameContent {
    if payload.len() < 6 || payload[0] > 3 {
        return ParsedFrameContent::Unsupported {
            reason: "Повреждённый кадр изображения".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let enc = payload[0];
    let (mime_type, pic_type, desc_start) = if version == Id3v2Version::V2_2 {
        let fmt = [payload[1], payload[2], payload[3]];
        (v22_pic_format_to_mime(&fmt), payload[4], 5usize)
    } else {
        let Some(nul) = payload[1..].iter().position(|&b| b == 0) else {
            return ParsedFrameContent::Unsupported {
                reason: "Не найден разделитель MIME-типа в кадре APIC".into(),
                raw_payload: Some(BlobData::inline(payload.to_vec())),
            };
        };
        let mime = decode_latin1(&payload[1..1 + nul]);
        let pt_pos = 1 + nul + 1;
        if pt_pos >= payload.len() {
            return ParsedFrameContent::Unsupported {
                reason: "Обрезанный кадр APIC".into(),
                raw_payload: Some(BlobData::inline(payload.to_vec())),
            };
        }
        (mime, payload[pt_pos], pt_pos + 1)
    };
    let Some((desc_bytes, img_bytes)) = split_nul_terminated(&payload[desc_start..], enc) else {
        return ParsedFrameContent::Unsupported {
            reason: "Не найден разделитель описания в кадре изображения".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    };
    ParsedFrameContent::Picture {
        encoding_byte: enc,
        mime_type: normalize_mime(&mime_type),
        picture_type: pic_type,
        description: RawTextComponent::decode(enc, desc_bytes),
        data: BlobData::inline(img_bytes.to_vec()),
    }
}

fn parse_involved_people(id: &str, payload: &[u8]) -> ParsedFrameContent {
    if payload.is_empty() || payload[0] > 3 {
        return ParsedFrameContent::Unsupported {
            reason: format!("Некорректная структура кадра {id}"),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let enc = payload[0];
    let parts = split_text_values(&payload[1..], enc);
    // Per T4: "IPL/IPLS с нечётным или повреждённым списком пар не переносится автоматически."
    if parts.is_empty() || parts.len() % 2 != 0 {
        return ParsedFrameContent::Unsupported {
            reason: format!(
                "Кадр {id} содержит нечётное или пустое число элементов ({}) – не может быть автоматически перенесён как пары «роль – имя»",
                parts.len()
            ),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let mut pairs = Vec::with_capacity(parts.len() / 2);
    for chunk in parts.chunks_exact(2) {
        let role = RawTextComponent::decode(enc, chunk[0]);
        let person = RawTextComponent::decode(enc, chunk[1]);
        if role.unicode_error.is_some() || person.unicode_error.is_some() {
            return ParsedFrameContent::Unsupported {
                reason: format!("Повреждённая кодировка текста в кадре {id}"),
                raw_payload: Some(BlobData::inline(payload.to_vec())),
            };
        }
        pairs.push((role, person));
    }
    ParsedFrameContent::InvolvedPeople {
        encoding_byte: enc,
        pairs,
    }
}

fn parse_ufid(payload: &[u8]) -> ParsedFrameContent {
    let Some(nul) = payload.iter().position(|&b| b == 0) else {
        return ParsedFrameContent::Unsupported {
            reason: "Повреждённый кадр UFID (нет разделителя владельца)".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    };
    let owner = decode_latin1(&payload[..nul]);
    let id_bytes = &payload[nul + 1..];
    if id_bytes.len() > 64 {
        return ParsedFrameContent::Unsupported {
            reason: "Длина идентификатора UFID превышает допустимые 64 байта".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    ParsedFrameContent::Ufid {
        owner,
        identifier: BlobData::inline(id_bytes.to_vec()),
        raw_payload: BlobData::inline(payload.to_vec()),
    }
}

fn parse_priv(payload: &[u8]) -> ParsedFrameContent {
    let Some(nul) = payload.iter().position(|&b| b == 0) else {
        return ParsedFrameContent::Unsupported {
            reason: "Повреждённый кадр PRIV (нет разделителя владельца)".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    };
    let owner = decode_latin1(&payload[..nul]);
    let data = &payload[nul + 1..];
    ParsedFrameContent::Priv {
        owner,
        data: BlobData::inline(data.to_vec()),
        raw_payload: BlobData::inline(payload.to_vec()),
    }
}

fn parse_popm(payload: &[u8]) -> ParsedFrameContent {
    let Some(nul) = payload.iter().position(|&b| b == 0) else {
        return ParsedFrameContent::Unsupported {
            reason: "Повреждённый кадр POPM (нет разделителя адреса)".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    };
    if nul + 1 >= payload.len() {
        return ParsedFrameContent::Unsupported {
            reason: "Повреждённый кадр POPM (отсутствует байт оценки)".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    let email = decode_latin1(&payload[..nul]);
    let rating = payload[nul + 1];
    let counter = payload[nul + 2..].to_vec();
    ParsedFrameContent::Popm {
        email,
        rating,
        counter,
        raw_payload: BlobData::inline(payload.to_vec()),
    }
}

fn parse_pcnt(payload: &[u8]) -> ParsedFrameContent {
    if payload.len() < 4 {
        return ParsedFrameContent::Unsupported {
            reason: "Повреждённый кадр PCNT (меньше 4 байт)".into(),
            raw_payload: Some(BlobData::inline(payload.to_vec())),
        };
    }
    ParsedFrameContent::Pcnt {
        counter_bytes: payload.to_vec(),
        raw_payload: BlobData::inline(payload.to_vec()),
    }
}
