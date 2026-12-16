//! Text encoding decoding, heuristic suggestion, Unicode NFC normalization/comparison,
//! and fast SHA-256 hashing (hardware-accelerated via macOS CommonCrypto on Apple platforms).

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Supported source encodings for ambiguous 8-bit legacy text (ID3v1 or ID3v2 encoding=0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LegacyEncoding {
    Latin1,
    Windows1251,
    Utf8,
}

impl LegacyEncoding {
    pub fn display_name(self) -> &'static str {
        match self {
            LegacyEncoding::Latin1 => "ISO-8859-1 (Latin-1)",
            LegacyEncoding::Windows1251 => "Windows-1251 (Кириллица)",
            LegacyEncoding::Utf8 => "UTF-8",
        }
    }
}

/// Confidence level of heuristic encoding suggestion (T3: always indicates uncertainty).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HeuristicConfidence {
    High,
    Medium,
    Low,
}

impl HeuristicConfidence {
    pub fn label_ru(self) -> &'static str {
        match self {
            HeuristicConfidence::High => "вероятно (требует проверки)",
            HeuristicConfidence::Medium => "предположительно (может ошибаться)",
            HeuristicConfidence::Low => "низкая уверенность (выберите вручную)",
        }
    }
}

/// One candidate decoding shown in the confirmation preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncodingCandidate {
    pub encoding: LegacyEncoding,
    pub label: String,
    pub decoded: String,
}

/// Heuristic analysis result for suspicious non-ASCII bytes from ID3v1 or encoding=0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncodingAnalysis {
    pub declared_or_preliminary: LegacyEncoding,
    pub suggested: LegacyEncoding,
    pub confidence: HeuristicConfidence,
    pub options: Vec<EncodingCandidate>,
    #[serde(default)]
    pub unavailable_windows1251: bool,
    pub raw_sha256: String,
}

/// Check if slice contains any byte >= 0x80.
pub fn has_non_ascii(bytes: &[u8]) -> bool {
    bytes.iter().any(|&b| b >= 0x80)
}

/// Decode ISO-8859-1 (Latin-1) byte-for-byte into Unicode codepoints U+0000..=U+00FF.
pub fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// Read Windows-1251 literally, even when the first bytes resemble a Unicode BOM.
pub fn decode_windows1251(bytes: &[u8]) -> Option<String> {
    encoding_rs::WINDOWS_1251
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map(|decoded| decoded.into_owned())
}

/// Decode bytes using the selected legacy encoding. Invalid sequences have no reading.
pub fn decode_legacy(bytes: &[u8], enc: LegacyEncoding) -> Option<String> {
    match enc {
        LegacyEncoding::Latin1 => Some(decode_latin1(bytes)),
        LegacyEncoding::Windows1251 => decode_windows1251(bytes),
        LegacyEncoding::Utf8 => std::str::from_utf8(bytes).ok().map(|s| s.to_string()),
    }
}

/// Decode strict UTF-8 (no U+FFFD replacement!).
pub fn decode_utf8_strict(bytes: &[u8]) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .map(|s| s.to_string())
        .map_err(|e| format!("Некорректная последовательность UTF-8 (байт {})", e.valid_up_to()))
}

/// Decode strict UTF-16 with BOM (ID3v2 encoding = 1).
/// No silent U+FFFD replacement!
pub fn decode_utf16_with_bom_strict(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if bytes.len() < 2 || bytes.len() % 2 != 0 {
        return Err("Некорректная длина UTF-16 (нечётное число байт или отсутствует BOM)".into());
    }
    let (be, data) = match (bytes[0], bytes[1]) {
        (0xFE, 0xFF) => (true, &bytes[2..]),
        (0xFF, 0xFE) => (false, &bytes[2..]),
        _ => {
            return Err("Отсутствует обязательный BOM в строке UTF-16".into());
        }
    };
    decode_utf16_units_strict(data, be)
}

/// Decode strict UTF-16BE without BOM (ID3v2 encoding = 2).
/// Tolerates leading FEFF BOM if present per common encoders? Wait: spec ID3v2.4 says UTF-16BE without BOM.
/// If a stray FEFF appears at start, U+FEFF is valid Unicode (ZWNBSP); strip leading BOM only if needed,
/// wait — strict spec says without BOM so we decode directly as big-endian code units without U+FFFD!
pub fn decode_utf16be_strict(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if bytes.len() % 2 != 0 {
        return Err("Некорректная длина UTF-16BE (нечётное число байт)".into());
    }
    let data = if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        &bytes[2..]
    } else {
        bytes
    };
    decode_utf16_units_strict(data, true)
}

fn decode_utf16_units_strict(data: &[u8], be: bool) -> Result<String, String> {
    let mut units = Vec::with_capacity(data.len() / 2);
    for chunk in data.chunks_exact(2) {
        let u = if be {
            u16::from_be_bytes([chunk[0], chunk[1]])
        } else {
            u16::from_le_bytes([chunk[0], chunk[1]])
        };
        units.push(u);
    }
    String::from_utf16(&units).map_err(|_| "Повреждённая суррогатная пара UTF-16".into())
}

/// Score a decoded string for Cyrillic plausibility vs Latin-1 accented Western European plausibility.
fn score_cyrillic(s: &str) -> i32 {
    let mut score = 0i32;
    let mut cyr_letters = 0i32;
    let mut cyr_vowels = 0i32;
    let mut weird_chars = 0i32;
    let mut prev_cyr = false;

    for ch in s.chars() {
        let is_cyr = ('\u{0410}'..='\u{044F}').contains(&ch) || ch == 'Ё' || ch == 'ё';
        if is_cyr {
            cyr_letters += 1;
            if matches!(
                ch,
                'а' | 'е' | 'ё' | 'и' | 'о' | 'у' | 'ы' | 'э' | 'ю' | 'я'
                    | 'А' | 'Е' | 'Ё' | 'И' | 'О' | 'У' | 'Ы' | 'Э' | 'Ю' | 'Я'
            ) {
                cyr_vowels += 1;
            }
            if prev_cyr {
                score += 3;
            }
            prev_cyr = true;
        } else {
            prev_cyr = false;
            if ch.is_control() || ch == '\u{FFFD}' {
                weird_chars += 3;
            } else if ('\u{0400}'..='\u{04FF}').contains(&ch) {
                // Rare Cyrillic extensions (e.g. Ђ, Ѓ, Љ, Њ from CP1251 0x80..0xBF range)
                weird_chars += 2;
            } else if !ch.is_ascii() && !matches!(ch, '«' | '»' | '—' | '–' | '№' | '…' | '€' | '©' | '®' | '™') {
                weird_chars += 1;
            }
        }
    }

    score += cyr_letters * 4;
    if cyr_letters >= 2 && cyr_vowels > 0 {
        score += 10;
    }
    if cyr_letters >= 3 && cyr_vowels == 0 {
        score -= 8;
    }
    score -= weird_chars * 8;
    score
}

fn score_western_latin1(bytes: &[u8]) -> i32 {
    let mut score = 0i32;
    let mut accented_letters = 0i32;
    let mut c1_controls = 0i32;
    let mut upper_run = 0i32;
    let mut max_upper_run = 0i32;
    let mut ascii_letters = 0i32;

    for &b in bytes {
        if b.is_ascii_alphabetic() {
            ascii_letters += 1;
            upper_run = 0;
        } else if (0x80..=0x9F).contains(&b) {
            // C1 control characters in ISO-8859-1 — almost never valid Latin-1 text!
            c1_controls += 1;
            upper_run = 0;
        } else if matches!(
            b,
            0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0xFF
        ) {
            accented_letters += 1;
            if (0xC0..=0xDE).contains(&b) && b != 0xD7 {
                upper_run += 1;
                max_upper_run = max_upper_run.max(upper_run);
            } else {
                upper_run = 0;
            }
        } else {
            upper_run = 0;
        }
    }

    // In French/German/Spanish/Portuguese, accented letters are usually mixed with ASCII letters
    // (e.g., "Café", "Été", "Chanson française", "Über").
    // In CP1251 Cyrillic read as Latin-1, almost ALL letters are 0xC0..0xFF with consecutive runs
    // of Latin-1 accented letters (like "Ïðèâåò" = 0xCF 0xF0 0xE8 0xE2 0xE5 0xF2)!
    let mut consecutive_non_ascii = 0i32;
    let mut max_consecutive_non_ascii = 0i32;
    for &b in bytes {
        if b >= 0xC0 {
            consecutive_non_ascii += 1;
            max_consecutive_non_ascii = max_consecutive_non_ascii.max(consecutive_non_ascii);
        } else {
            consecutive_non_ascii = 0;
        }
    }

    score += accented_letters * 3;
    if ascii_letters > 0 && accented_letters > 0 && max_consecutive_non_ascii <= 2 {
        score += 18;
    }
    if max_consecutive_non_ascii >= 3 {
        // Long runs of >=0xC0 bytes strongly indicate CP1251 Cyrillic, NOT Western Latin-1!
        score -= max_consecutive_non_ascii * 7;
    }
    if max_upper_run >= 3 {
        score -= 12;
    }
    score -= c1_controls * 15;
    score
}

/// Analyze suspicious non-ASCII bytes from ID3v1 or encoding=0 frame per T3.
/// Never auto-approves saving; produces declared/preliminary reading, Windows-1251,
/// and UTF-8 (only when valid UTF-8!), plus heuristic suggestion with uncertainty.
pub fn analyze_legacy_encoding(bytes: &[u8]) -> EncodingAnalysis {
    let latin1 = decode_latin1(bytes);
    let cp1251 = decode_windows1251(bytes);
    let utf8_opt = std::str::from_utf8(bytes).ok().map(|s| s.to_string());

    let mut options = vec![EncodingCandidate {
        encoding: LegacyEncoding::Latin1,
        label: LegacyEncoding::Latin1.display_name().into(),
        decoded: latin1,
    }];
    if let Some(decoded) = &cp1251 {
        options.push(EncodingCandidate {
            encoding: LegacyEncoding::Windows1251,
            label: LegacyEncoding::Windows1251.display_name().into(),
            decoded: decoded.clone(),
        });
    }
    if let Some(ref u) = utf8_opt {
        options.push(EncodingCandidate {
            encoding: LegacyEncoding::Utf8,
            label: LegacyEncoding::Utf8.display_name().into(),
            decoded: u.clone(),
        });
    }

    // Heuristic selection
    let (suggested, confidence) = if let Some(ref u) = utf8_opt {
        // Valid multi-byte UTF-8 with non-ASCII bytes is very unlikely by chance in short strings
        // unless it really is UTF-8! Check for valid printable non-ASCII characters.
        let non_ascii_chars = u.chars().filter(|c| !c.is_ascii() && !c.is_control()).count();
        if non_ascii_chars >= 2 {
            (LegacyEncoding::Utf8, HeuristicConfidence::High)
        } else {
            (LegacyEncoding::Utf8, HeuristicConfidence::Medium)
        }
    } else if let Some(cyrillic) = &cp1251 {
        let cyr_score = score_cyrillic(cyrillic);
        let lat_score = score_western_latin1(bytes);
        if cyr_score > lat_score + 10 {
            let conf = if cyr_score >= 25 && cyr_score - lat_score >= 20 {
                HeuristicConfidence::High
            } else {
                HeuristicConfidence::Medium
            };
            (LegacyEncoding::Windows1251, conf)
        } else if lat_score > cyr_score + 8 {
            let conf = if lat_score >= 18 && lat_score - cyr_score >= 15 {
                HeuristicConfidence::High
            } else {
                HeuristicConfidence::Medium
            };
            (LegacyEncoding::Latin1, conf)
        } else if cyr_score >= lat_score {
            (LegacyEncoding::Windows1251, HeuristicConfidence::Low)
        } else {
            (LegacyEncoding::Latin1, HeuristicConfidence::Low)
        }
    } else {
        (LegacyEncoding::Latin1, HeuristicConfidence::Low)
    };

    EncodingAnalysis {
        declared_or_preliminary: LegacyEncoding::Latin1,
        suggested,
        confidence,
        options,
        unavailable_windows1251: cp1251.is_none(),
        raw_sha256: sha256_hex(bytes),
    }
}

/// Normalize human text to Unicode NFC (used for comparison and newly entered/edited text per T3).
pub fn to_nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Compare two human text strings for canonical NFC equality (no NFKC, no case folding,
/// no whitespace collapsing, no punctuation changes per T3).
pub fn nfc_eq(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    a.nfc().eq(b.nfc())
}

/// Streaming SHA-256 hasher.
/// Uses Apple CommonCrypto (hardware SHA2 on Apple silicon & AES-NI/SHA on Intel) on macOS
/// and falls back to `sha2` crate on other platforms.
pub struct Sha256Hasher {
    #[cfg(target_os = "macos")]
    ctx: CcSha256Ctx,
    #[cfg(not(target_os = "macos"))]
    inner: sha2::Sha256,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct CcSha256Ctx {
    count: [u32; 2],
    hash: [u32; 8],
    wbuf: [u32; 16],
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn CC_SHA256_Init(c: *mut CcSha256Ctx) -> libc::c_int;
    fn CC_SHA256_Update(c: *mut CcSha256Ctx, data: *const libc::c_void, len: u32) -> libc::c_int;
    fn CC_SHA256_Final(md: *mut u8, c: *mut CcSha256Ctx) -> libc::c_int;
}

impl Sha256Hasher {
    pub fn new() -> Self {
        #[cfg(target_os = "macos")]
        {
            let mut ctx = CcSha256Ctx {
                count: [0; 2],
                hash: [0; 8],
                wbuf: [0; 16],
            };
            unsafe {
                CC_SHA256_Init(&mut ctx);
            }
            Self { ctx }
        }
        #[cfg(not(target_os = "macos"))]
        {
            use sha2::Digest;
            Self {
                inner: sha2::Sha256::new(),
            }
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        #[cfg(target_os = "macos")]
        {
            // CC_SHA256_Update takes u32 length; chunk if ever > 1 GiB
            for chunk in data.chunks(1 << 30) {
                unsafe {
                    CC_SHA256_Update(
                        &mut self.ctx,
                        chunk.as_ptr() as *const libc::c_void,
                        chunk.len() as u32,
                    );
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            use sha2::Digest;
            self.inner.update(data);
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        #[cfg(target_os = "macos")]
        {
            let mut out = [0u8; 32];
            unsafe {
                CC_SHA256_Final(out.as_mut_ptr(), &mut self.ctx);
            }
            out
        }
        #[cfg(not(target_os = "macos"))]
        {
            use sha2::Digest;
            self.inner.finalize().into()
        }
    }

    pub fn finalize_hex(self) -> String {
        bytes_to_hex(&self.finalize())
    }
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256Hasher::new();
    h.update(data);
    h.finalize()
}

pub fn sha256_hex(data: &[u8]) -> String {
    bytes_to_hex(&sha256_bytes(data))
}

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vector() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn cp1251_vs_french_latin1_vs_utf8() {
        // "Привет мир" in Windows-1251
        let (cp_bytes, _, _) = encoding_rs::WINDOWS_1251.encode("Привет мир");
        let a = analyze_legacy_encoding(&cp_bytes);
        assert_eq!(a.suggested, LegacyEncoding::Windows1251);
        assert!(a.options.iter().any(|o| o.encoding == LegacyEncoding::Windows1251 && o.decoded == "Привет мир"));
        assert!(a.options.iter().all(|o| o.encoding != LegacyEncoding::Utf8)); // invalid UTF-8

        // "Chanson d'été à Paris" in ISO-8859-1
        let french: Vec<u8> = "Chanson d'été à Paris".chars().map(|c| c as u8).collect();
        let b = analyze_legacy_encoding(&french);
        assert_eq!(b.suggested, LegacyEncoding::Latin1);

        // UTF-8 bytes stored inside encoding=0
        let u_bytes = "Кино — Группа крови".as_bytes();
        let c = analyze_legacy_encoding(u_bytes);
        assert_eq!(c.suggested, LegacyEncoding::Utf8);
        assert!(c.options.iter().any(|o| o.encoding == LegacyEncoding::Utf8 && o.decoded == "Кино — Группа крови"));
    }

    #[test]
    fn nfc_comparison_works() {
        let nfc = "caf\u{00E9}";
        let nfd = "cafe\u{0301}";
        assert_ne!(nfc, nfd);
        assert!(nfc_eq(nfc, nfd));
        assert_eq!(to_nfc(nfd), nfc);
    }
}
