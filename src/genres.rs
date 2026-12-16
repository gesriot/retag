//! Full ID3v1 + Winamp genre table (codes 0..=191) and TCON parsing/formatting
//! per ID3v2.2, ID3v2.3, ID3v2.4 and specification section T4.

/// Complete ID3v1 + Winamp 5.6 genre list (codes 0..=191).
/// Source: Hydrogenaudio ID3v1 specification & Winamp extensions.
pub const ID3V1_GENRES: [&str; 192] = [
    // 0..=19
    "Blues",
    "Classic Rock",
    "Country",
    "Dance",
    "Disco",
    "Funk",
    "Grunge",
    "Hip-Hop",
    "Jazz",
    "Metal",
    "New Age",
    "Oldies",
    "Other",
    "Pop",
    "R&B",
    "Rap",
    "Reggae",
    "Rock",
    "Techno",
    "Industrial",
    // 20..=39
    "Alternative",
    "Ska",
    "Death Metal",
    "Pranks",
    "Soundtrack",
    "Euro-Techno",
    "Ambient",
    "Trip-Hop",
    "Vocal",
    "Jazz+Funk",
    "Fusion",
    "Trance",
    "Classical",
    "Instrumental",
    "Acid",
    "House",
    "Game",
    "Sound Clip",
    "Gospel",
    "Noise",
    // 40..=59
    "AlternRock",
    "Bass",
    "Soul",
    "Punk",
    "Space",
    "Meditative",
    "Instrumental Pop",
    "Instrumental Rock",
    "Ethnic",
    "Gothic",
    "Darkwave",
    "Techno-Industrial",
    "Electronic",
    "Pop-Folk",
    "Eurodance",
    "Dream",
    "Southern Rock",
    "Comedy",
    "Cult",
    "Gangsta",
    // 60..=79
    "Top 40",
    "Christian Rap",
    "Pop/Funk",
    "Jungle",
    "Native American",
    "Cabaret",
    "New Wave",
    "Psychedelic",
    "Rave",
    "Showtunes",
    "Trailer",
    "Lo-Fi",
    "Tribal",
    "Acid Punk",
    "Acid Jazz",
    "Polka",
    "Retro",
    "Musical",
    "Rock & Roll",
    "Hard Rock",
    // 80..=99 (Winamp 0.94+)
    "Folk",
    "Folk-Rock",
    "National Folk",
    "Swing",
    "Fast Fusion",
    "Bebop",
    "Latin",
    "Revival",
    "Celtic",
    "Bluegrass",
    "Avantgarde",
    "Gothic Rock",
    "Progressive Rock",
    "Psychedelic Rock",
    "Symphonic Rock",
    "Slow Rock",
    "Big Band",
    "Chorus",
    "Easy Listening",
    "Acoustic",
    // 100..=119
    "Humour",
    "Speech",
    "Chanson",
    "Opera",
    "Chamber Music",
    "Sonata",
    "Symphony",
    "Booty Bass",
    "Primus",
    "Porn Groove",
    "Satire",
    "Slow Jam",
    "Club",
    "Tango",
    "Samba",
    "Folklore",
    "Ballad",
    "Power Ballad",
    "Rhythmic Soul",
    "Freestyle",
    // 120..=139
    "Duet",
    "Punk Rock",
    "Drum Solo",
    "A Cappella",
    "Euro-House",
    "Dance Hall",
    "Goa",
    "Drum & Bass",
    "Club-House",
    "Hardcore Techno",
    "Terror",
    "Indie",
    "BritPop",
    "Negerpunk",
    "Polsk Punk",
    "Beat",
    "Christian Gangsta Rap",
    "Heavy Metal",
    "Black Metal",
    "Crossover",
    // 140..=159 (Winamp 1.91+)
    "Contemporary Christian",
    "Christian Rock",
    "Merengue",
    "Salsa",
    "Thrash Metal",
    "Anime",
    "Jpop",
    "Synthpop",
    // 148..=191 (Winamp 5.6)
    "Abstract",
    "Art Rock",
    "Baroque",
    "Bhangra",
    "Big Beat",
    "Breakbeat",
    "Chillout",
    "Downtempo",
    "Dub",
    "EBM",
    "Eclectic",
    "Electro",
    // 160..=179
    "Electroclash",
    "Emo",
    "Experimental",
    "Garage",
    "Global",
    "IDM",
    "Illbient",
    "Industro-Goth",
    "Jam Band",
    "Krautrock",
    "Leftfield",
    "Lounge",
    "Math Rock",
    "New Romantic",
    "Nu-Breakz",
    "Post-Punk",
    "Post-Rock",
    "Psytrance",
    "Shoegaze",
    "Space Rock",
    // 180..=191
    "Trop Rock",
    "World Music",
    "Neoclassical",
    "Audiobook",
    "Audio Theatre",
    "Neue Deutsche Welle",
    "Podcast",
    "Indie Rock",
    "G-Funk",
    "Dubstep",
    "Garage Rock",
    "Psybient",
];

/// A parsed genre entry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedGenre {
    /// Stored/display string value (e.g. "Rock", "Remix", "200", "Progressive Metal").
    pub value: String,
    /// UI-only hint when a numeric genre code 192..=254 was encountered.
    /// Per T4: NEVER written to TCON or any extra frame.
    pub unknown_code: bool,
}

impl ParsedGenre {
    pub fn named(s: impl Into<String>) -> Self {
        Self {
            value: s.into(),
            unknown_code: false,
        }
    }

    pub fn unknown_numeric(code: u8) -> Self {
        Self {
            value: code.to_string(),
            unknown_code: true,
        }
    }
}

/// Resolve an ID3v1 genre byte per T4.
/// - 255 => None (absent)
/// - 0..=191 => Some(named genre from ID3V1_GENRES)
/// - 192..=254 => Some(decimal string with unknown_code = true)
pub fn genre_from_id3v1_byte(code: u8) -> Option<ParsedGenre> {
    if code == 255 {
        return None;
    }
    if let Some(name) = ID3V1_GENRES.get(code as usize) {
        Some(ParsedGenre::named(*name))
    } else {
        Some(ParsedGenre::unknown_numeric(code))
    }
}

/// Check if a genre string represents an unknown numeric code in 192..=254 (for UI hint).
pub fn is_unknown_numeric_genre_code(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    matches!(trimmed.parse::<u16>(), Ok(192..=254))
}

fn resolve_token_code(token: &str) -> Option<ParsedGenre> {
    match token {
        "RX" => Some(ParsedGenre::named("Remix")),
        "CR" => Some(ParsedGenre::named("Cover")),
        _ if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) => {
            if let Ok(n) = token.parse::<u16>() {
                if let Some(name) = ID3V1_GENRES.get(n as usize) {
                    Some(ParsedGenre::named(*name))
                } else if (192..=254).contains(&n) {
                    Some(ParsedGenre::unknown_numeric(n as u8))
                } else if n == 255 {
                    // 255 means no genre in ID3v1; preserve literal if explicitly written in TCON?
                    // Actually in TCON "(255)" is undefined/absent; keep None if bare 255?
                    // Wait: T4 says "Отсутствующие значения вроде жанра 255 не считаются потерянными метаданными."
                    // And "Коды 192–254 сохраняются в TCON только как десятичная строка".
                    None
                } else {
                    Some(ParsedGenre::named(token))
                }
            } else {
                Some(ParsedGenre::named(token))
            }
        }
        _ => None,
    }
}

/// Parse a single TCON/TCO string according to ID3v2.2 / ID3v2.3 parenthesized grammar
/// (e.g. "(17)", "(17)(20)", "(17)Classic Rock", "(RX)", "(CR)", "((Parenthesized))", "Rock").
fn parse_v23_tcon_string(s: &str) -> Vec<ParsedGenre> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;

    // Parse leading parenthesized references like (17), (RX), (CR), (200)
    // Note: "((" starts an escaped literal "(" followed by refinement text.
    while i < bytes.len() && bytes[i] == b'(' {
        if i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            // Escaped literal '(' — rest is refinement text with "((" unescaped to "("
            break;
        }
        if let Some(close_rel) = s[i + 1..].find(')') {
            let token = &s[i + 1..i + 1 + close_rel];
            if let Some(resolved) = resolve_token_code(token) {
                out.push(resolved);
                i += 2 + close_rel;
                continue;
            } else if token == "255" {
                i += 2 + close_rel;
                continue;
            } else {
                // Unknown/non-reference parenthesized text, e.g. "(Live)" — do not drop!
                break;
            }
        } else {
            // Unclosed '(' — preserve literally as text
            break;
        }
    }

    if i < s.len() {
        let rest = &s[i..];
        let unescaped = if rest.starts_with("((") {
            format!("({}", &rest[2..])
        } else {
            rest.to_string()
        };
        if out.is_empty() {
            if let Some(resolved) = resolve_token_code(&unescaped) {
                out.push(resolved);
            } else if unescaped != "255" {
                out.push(ParsedGenre::named(&unescaped));
            }
        } else if !out.iter().any(|g| g.value == unescaped) {
            out.push(ParsedGenre::named(&unescaped));
        }
    }

    out
}

/// Parse TCON values for a given ID3v2 major version (2, 3, or 4).
/// `raw_items` are the null-separated strings extracted from the frame.
pub fn parse_tcon(id3_major: u8, raw_items: &[String]) -> Vec<ParsedGenre> {
    let mut out = Vec::new();
    for item in raw_items {
        if item.is_empty() {
            out.push(ParsedGenre::named(item));
        } else if id3_major < 4 {
            out.extend(parse_v23_tcon_string(item));
        } else if let Some(genre) = resolve_token_code(item) {
            out.push(genre);
        } else {
            out.push(ParsedGenre::named(item));
        }
    }
    // References that denote an absent legacy genre can leave only trailing separators.
    while out.last().is_some_and(|genre| genre.value.is_empty()) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winamp_table_check() {
        assert_eq!(ID3V1_GENRES.len(), 192);
        assert_eq!(ID3V1_GENRES[0], "Blues");
        assert_eq!(ID3V1_GENRES[17], "Rock");
        assert_eq!(ID3V1_GENRES[79], "Hard Rock");
        assert_eq!(ID3V1_GENRES[80], "Folk");
        assert_eq!(ID3V1_GENRES[147], "Synthpop");
        assert_eq!(ID3V1_GENRES[191], "Psybient");
    }

    #[test]
    fn id3v1_genre_bytes() {
        assert_eq!(genre_from_id3v1_byte(0), Some(ParsedGenre::named("Blues")));
        assert_eq!(genre_from_id3v1_byte(17), Some(ParsedGenre::named("Rock")));
        assert_eq!(genre_from_id3v1_byte(80), Some(ParsedGenre::named("Folk")));
        assert_eq!(genre_from_id3v1_byte(147), Some(ParsedGenre::named("Synthpop")));
        assert_eq!(genre_from_id3v1_byte(191), Some(ParsedGenre::named("Psybient")));
        assert_eq!(genre_from_id3v1_byte(200), Some(ParsedGenre::unknown_numeric(200)));
        assert_eq!(genre_from_id3v1_byte(254), Some(ParsedGenre::unknown_numeric(254)));
        assert_eq!(genre_from_id3v1_byte(255), None);
    }

    #[test]
    fn tcon_parsing_variants() {
        assert_eq!(
            parse_tcon(3, &["(17)".into()]),
            vec![ParsedGenre::named("Rock")]
        );
        assert_eq!(
            parse_tcon(3, &["(17)(RX)".into()]),
            vec![ParsedGenre::named("Rock"), ParsedGenre::named("Remix")]
        );
        assert_eq!(
            parse_tcon(3, &["(CR)".into()]),
            vec![ParsedGenre::named("Cover")]
        );
        assert_eq!(
            parse_tcon(3, &["(200)".into()]),
            vec![ParsedGenre::unknown_numeric(200)]
        );
        assert_eq!(
            parse_tcon(3, &["(17)Custom Refinement".into()]),
            vec![
                ParsedGenre::named("Rock"),
                ParsedGenre::named("Custom Refinement")
            ]
        );
        assert_eq!(
            parse_tcon(3, &["((Parenthesized))".into()]),
            vec![ParsedGenre::named("(Parenthesized))")]
        );
        assert_eq!(
            parse_tcon(4, &["147".into(), "191".into(), "200".into()]),
            vec![
                ParsedGenre::named("Synthpop"),
                ParsedGenre::named("Psybient"),
                ParsedGenre::unknown_numeric(200),
            ]
        );
    }
}
