//! ID3v1 / ID3v1.1 parser per T1, T2, T3, T4.

use crate::encoding::{has_non_ascii, sha256_hex};
use crate::genres::{ParsedGenre, genre_from_id3v1_byte};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawLegacyField {
    /// Bytes after stripping ID3v1 trailing 0x00 and 0x20 padding.
    pub raw_bytes: Vec<u8>,
    pub has_non_ascii: bool,
    pub raw_sha256: String,
}

impl RawLegacyField {
    pub fn from_trimmed_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() {
            return None;
        }
        Some(Self {
            raw_bytes: bytes.to_vec(),
            has_non_ascii: has_non_ascii(bytes),
            raw_sha256: sha256_hex(bytes),
        })
    }

    /// After trimming padding, a NUL is always followed by non-padding data.
    pub fn has_internal_nul(&self) -> bool {
        self.raw_bytes.contains(&0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Id3v1Tag {
    pub offset: u64,
    pub len: u64,
    pub is_v1_1: bool,
    /// True if reliably empty per T1:
    /// - Case A: all text fields empty (after trailing 0x00/0x20 strip), no track, genre == 255
    /// - Case B (product rule): exact `TAG` + 125 zero bytes (0x00), including genre == 0
    pub is_reliably_empty: bool,
    pub title: Option<RawLegacyField>,
    pub artist: Option<RawLegacyField>,
    pub album: Option<RawLegacyField>,
    pub year: Option<RawLegacyField>,
    pub comment: Option<RawLegacyField>,
    pub track: Option<u8>,
    pub genre_byte: u8,
    pub genre: Option<ParsedGenre>,
}

pub struct Id3v1TextField<'a> {
    pub id: &'static str,
    pub name: &'static str,
    pub offset: u64,
    pub width: usize,
    pub field: &'a RawLegacyField,
}

impl Id3v1Tag {
    pub fn text_fields(&self) -> impl Iterator<Item = Id3v1TextField<'_>> {
        [
            ("TITLE", "Название", 3, 30, &self.title),
            ("ARTIST", "Исполнитель", 33, 30, &self.artist),
            ("ALBUM", "Альбом", 63, 30, &self.album),
            ("YEAR", "Год", 93, 4, &self.year),
            ("COMMENT", "Комментарий", 97, if self.is_v1_1 { 28 } else { 30 }, &self.comment),
        ]
        .into_iter()
        .filter_map(|(id, name, at, width, field)| field.as_ref().map(|field| Id3v1TextField {
            id,
            name,
            offset: self.offset + at,
            width,
            field,
        }))
    }
}

/// Strip trailing 0x00 and 0x20 bytes from fixed-length ID3v1 text field (T3).
/// Keep internal spaces and any bytes after an internal NUL for source accounting.
fn strip_id3v1_padding(slice: &[u8]) -> &[u8] {
    let end = slice.iter().rposition(|&byte| !matches!(byte, 0 | b' '))
        .map_or(0, |position| position + 1);
    &slice[..end]
}

/// Parse a 128-byte slice starting with `b"TAG"` into `Id3v1Tag`.
pub fn parse_id3v1(bytes: &[u8], offset: u64) -> Option<Id3v1Tag> {
    if bytes.len() != 128 || &bytes[0..3] != b"TAG" {
        return None;
    }

    // Product rule T1: exact `TAG` + 125 zero bytes is reliably empty and does NOT produce Blues!
    let all_125_zero = bytes[3..128].iter().all(|&b| b == 0x00);
    if all_125_zero {
        return Some(Id3v1Tag {
            offset,
            len: 128,
            is_v1_1: false,
            is_reliably_empty: true,
            title: None,
            artist: None,
            album: None,
            year: None,
            comment: None,
            track: None,
            genre_byte: 0,
            genre: None,
        });
    }

    let title = RawLegacyField::from_trimmed_bytes(strip_id3v1_padding(&bytes[3..33]));
    let artist = RawLegacyField::from_trimmed_bytes(strip_id3v1_padding(&bytes[33..63]));
    let album = RawLegacyField::from_trimmed_bytes(strip_id3v1_padding(&bytes[63..93]));
    let year = RawLegacyField::from_trimmed_bytes(strip_id3v1_padding(&bytes[93..97]));

    // ID3v1.1: byte 125 == 0x00 && byte 126 != 0x00 -> comment is 97..125, track is byte 126
    let (is_v1_1, comment, track) = if bytes[125] == 0x00 && bytes[126] != 0x00 {
        (
            true,
            RawLegacyField::from_trimmed_bytes(strip_id3v1_padding(&bytes[97..125])),
            Some(bytes[126]),
        )
    } else {
        (
            false,
            RawLegacyField::from_trimmed_bytes(strip_id3v1_padding(&bytes[97..127])),
            None,
        )
    };

    let genre_byte = bytes[127];
    let genre = genre_from_id3v1_byte(genre_byte);

    // Reliably empty Case A (T1): all text fields empty, no track, genre == 255.
    // Note: Spaces-only text fields + genre == 0 is NOT all_125_zero, so genre == Some("Blues")
    // and is_reliably_empty == false! Matches T1/T9 exactly!
    let is_reliably_empty = title.is_none()
        && artist.is_none()
        && album.is_none()
        && year.is_none()
        && comment.is_none()
        && track.is_none()
        && genre_byte == 255;

    Some(Id3v1Tag {
        offset,
        len: 128,
        is_v1_1,
        is_reliably_empty,
        title,
        artist,
        album,
        year,
        comment,
        track,
        genre_byte,
        genre,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_plus_125_zeros_is_reliably_empty_no_blues() {
        let mut buf = [0u8; 128];
        buf[0..3].copy_from_slice(b"TAG");
        let tag = parse_id3v1(&buf, 1000).unwrap();
        assert!(tag.is_reliably_empty);
        assert!(tag.genre.is_none());
    }

    #[test]
    fn spaces_only_with_genre_zero_produces_blues() {
        let mut buf = [b' '; 128];
        buf[0..3].copy_from_slice(b"TAG");
        buf[127] = 0; // Blues
        let tag = parse_id3v1(&buf, 1000).unwrap();
        assert!(!tag.is_reliably_empty);
        assert_eq!(tag.genre.unwrap().value, "Blues");
    }

    #[test]
    fn empty_fields_with_genre_255_is_reliably_empty() {
        let mut buf = [b' '; 128];
        buf[0..3].copy_from_slice(b"TAG");
        buf[127] = 255;
        let tag = parse_id3v1(&buf, 1000).unwrap();
        assert!(tag.is_reliably_empty);
        assert!(tag.genre.is_none());
    }

    #[test]
    fn parses_v1_1_track_and_padding() {
        let mut buf = [0u8; 128];
        buf[0..3].copy_from_slice(b"TAG");
        buf[3..14].copy_from_slice(b"My  Song   ");
        buf[125] = 0;
        buf[126] = 7;
        buf[127] = 17;
        let tag = parse_id3v1(&buf, 0).unwrap();
        assert!(tag.is_v1_1);
        assert_eq!(tag.title.unwrap().raw_bytes, b"My  Song");
        assert_eq!(tag.track, Some(7));
        assert_eq!(tag.genre.unwrap().value, "Rock");
    }
}
