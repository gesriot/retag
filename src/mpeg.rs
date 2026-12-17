//! MP3 audio verification and technical metadata extraction (duration, bitrate,
//! sample rate, channels) via streaming scan of the preserved region.

use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};

/// Technical audio information extracted from MPEG Layer III frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioInfo {
    pub mpeg_version: String,
    pub layer: String,
    pub sample_rate_hz: u32,
    pub bitrate_kbps: u32,
    pub is_vbr: bool,
    pub channels: u8,
    pub channel_mode: String,
    pub duration_secs: f64,
    pub first_frame_offset_in_preserved: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MpegVersion {
    Mpeg1,
    Mpeg2,
    Mpeg25,
}

#[derive(Debug, Clone, Copy)]
struct FrameHeader {
    version: MpegVersion,
    sample_rate: u32,
    bitrate_kbps: u32,
    channels: u8,
    channel_mode_index: u8,
    frame_len: usize,
    samples_per_frame: u32,
    side_info_len: usize,
}

const BITRATES_V1_L3: [u32; 16] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
];
const BITRATES_V2_L3: [u32; 16] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
];

const SAMPLE_RATES_V1: [u32; 4] = [44100, 48000, 32000, 0];
const SAMPLE_RATES_V2: [u32; 4] = [22050, 24000, 16000, 0];
const SAMPLE_RATES_V25: [u32; 4] = [11025, 12000, 8000, 0];

fn parse_mp3_frame_header(b: &[u8]) -> Option<FrameHeader> {
    if b.len() < 4 {
        return None;
    }
    // 11-bit frame sync: 11111111 111xxxxx
    if b[0] != 0xFF || (b[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version = match (b[1] >> 3) & 0x03 {
        0 => MpegVersion::Mpeg25,
        2 => MpegVersion::Mpeg2,
        3 => MpegVersion::Mpeg1,
        _ => return None, // 1 is reserved
    };
    let layer_bits = (b[1] >> 1) & 0x03;
    if layer_bits != 1 {
        // Must be Layer III (01) for MP3.
        return None;
    }
    let bitrate_idx = ((b[2] >> 4) & 0x0F) as usize;
    let sr_idx = ((b[2] >> 2) & 0x03) as usize;
    if bitrate_idx == 0 || bitrate_idx == 15 || sr_idx == 3 {
        // Reject free-format (0) or bad (15) bitrate, and reserved sample rate (3)
        return None;
    }
    let padding = ((b[2] >> 1) & 0x01) != 0;
    let channel_mode_index = (b[3] >> 6) & 0x03;
    let channels = if channel_mode_index == 3 { 1 } else { 2 };

    let (bitrate_kbps, sample_rate, samples_per_frame, coef, side_info_len) = match version {
        MpegVersion::Mpeg1 => (
            BITRATES_V1_L3[bitrate_idx],
            SAMPLE_RATES_V1[sr_idx],
            1152u32,
            144u64,
            if channels == 1 { 17usize } else { 32usize },
        ),
        MpegVersion::Mpeg2 => (
            BITRATES_V2_L3[bitrate_idx],
            SAMPLE_RATES_V2[sr_idx],
            576u32,
            72u64,
            if channels == 1 { 9usize } else { 17usize },
        ),
        MpegVersion::Mpeg25 => (
            BITRATES_V2_L3[bitrate_idx],
            SAMPLE_RATES_V25[sr_idx],
            576u32,
            72u64,
            if channels == 1 { 9usize } else { 17usize },
        ),
    };

    let frame_len = ((coef * (bitrate_kbps as u64) * 1000) / (sample_rate as u64)
        + if padding { 1 } else { 0 }) as usize;
    if frame_len < 21 {
        return None;
    }
    Some(FrameHeader {
        version,
        sample_rate,
        bitrate_kbps,
        channels,
        channel_mode_index,
        frame_len,
        samples_per_frame,
        side_info_len,
    })
}

fn channel_mode_label(idx: u8) -> &'static str {
    match idx {
        0 => "Stereo",
        1 => "Joint Stereo",
        2 => "Dual Channel",
        3 => "Mono",
        _ => "Unknown",
    }
}

fn version_label(v: MpegVersion) -> &'static str {
    match v {
        MpegVersion::Mpeg1 => "MPEG-1",
        MpegVersion::Mpeg2 => "MPEG-2",
        MpegVersion::Mpeg25 => "MPEG-2.5",
    }
}

/// Inspect Xing/Info or VBRI header inside the first valid frame.
/// Returns `(is_vbr, total_frames, total_bytes)`.
fn parse_vbr_header(frame: &[u8], hdr: &FrameHeader) -> Option<(bool, Option<u32>, Option<u32>)> {
    let xing_off = 4 + hdr.side_info_len;
    if frame.len() >= xing_off + 8 {
        let tag = &frame[xing_off..xing_off + 4];
        if tag == b"Xing" || tag == b"Info" {
            let is_vbr = tag == b"Xing";
            let flags = u32::from_be_bytes([
                frame[xing_off + 4],
                frame[xing_off + 5],
                frame[xing_off + 6],
                frame[xing_off + 7],
            ]);
            let mut pos = xing_off + 8;
            let frames = if (flags & 0x01) != 0 && frame.len() >= pos + 4 {
                let v = u32::from_be_bytes([frame[pos], frame[pos + 1], frame[pos + 2], frame[pos + 3]]);
                pos += 4;
                Some(v)
            } else {
                None
            };
            let bytes = if (flags & 0x02) != 0 && frame.len() >= pos + 4 {
                let v = u32::from_be_bytes([frame[pos], frame[pos + 1], frame[pos + 2], frame[pos + 3]]);
                Some(v)
            } else {
                None
            };
            return Some((is_vbr, frames, bytes));
        }
    }
    // VBRI header is always at offset 4 + 32 = 36 bytes into the frame
    let vbri_off = 36;
    if frame.len() >= vbri_off + 18 && &frame[vbri_off..vbri_off + 4] == b"VBRI" {
        let bytes = u32::from_be_bytes([
            frame[vbri_off + 10],
            frame[vbri_off + 11],
            frame[vbri_off + 12],
            frame[vbri_off + 13],
        ]);
        let frames = u32::from_be_bytes([
            frame[vbri_off + 14],
            frame[vbri_off + 15],
            frame[vbri_off + 16],
            frame[vbri_off + 17],
        ]);
        return Some((true, Some(frames), Some(bytes)));
    }
    None
}

/// Probe up to `SCAN_LIMIT` bytes of the preserved region `[preserved_start .. preserved_end]`
/// to confirm valid MP3 (MPEG Layer III) audio frames and compute duration/bitrate/sample rate/channels.
/// Does not read the whole file into memory.
pub fn probe_mp3_audio<R: Read + Seek>(
    reader: &mut R,
    preserved_start: u64,
    preserved_end: u64,
) -> Result<Option<AudioInfo>, std::io::Error> {
    if preserved_end <= preserved_start {
        return Ok(None);
    }
    let preserved_len = preserved_end - preserved_start;
    // Scan up to 128 KiB from start of preserved region (covers unusual prefixes/zero padding before audio).
    const SCAN_LIMIT: usize = 131_072;
    let to_read = (preserved_len as usize).min(SCAN_LIMIT);
    reader.seek(SeekFrom::Start(preserved_start))?;
    let mut buf = vec![0u8; to_read];
    let mut filled = 0;
    while filled < to_read {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);

    // Search for valid MPEG Layer III frame sequence
    let mut best_single: Option<(usize, FrameHeader)> = None;
    for i in 0..buf.len().saturating_sub(4) {
        if buf[i] != 0xFF || (buf[i + 1] & 0xE0) != 0xE0 {
            continue;
        }
        let Some(h1) = parse_mp3_frame_header(&buf[i..]) else {
            continue;
        };
        let next1 = i + h1.frame_len;
        // Prefer 3 consecutive consistent frames (same version & sample_rate), or 2 frames if short
        if next1 + 4 <= buf.len() {
            if let Some(h2) = parse_mp3_frame_header(&buf[next1..]) {
                if h2.version == h1.version && h2.sample_rate == h1.sample_rate {
                    let next2 = next1 + h2.frame_len;
                    let confirmed = if next2 + 4 <= buf.len() {
                        parse_mp3_frame_header(&buf[next2..])
                            .map(|h3| h3.version == h1.version && h3.sample_rate == h1.sample_rate)
                            .unwrap_or(false)
                    } else {
                        // File is short enough that 2 full frames reach near end
                        next1 + h2.frame_len <= buf.len() + 64
                    };
                    if confirmed {
                        return Ok(Some(build_audio_info(&buf, i, h1, preserved_len)));
                    }
                }
            }
        } else if next1 <= preserved_len as usize && best_single.is_none() {
            // Very tiny valid 1-frame MP3 file (e.g., unit test fixtures).
            if (next1 as u64) <= preserved_len && i == 0 || best_single.is_none() {
                best_single = Some((i, h1));
            }
        }
    }

    // Fallback: if file itself is very small (<= 8 KiB) and has at least 1 complete valid MP3 frame
    if preserved_len <= 8192 {
        if let Some((i, h1)) = best_single {
            if (i + h1.frame_len) as u64 <= preserved_len {
                return Ok(Some(build_audio_info(&buf, i, h1, preserved_len)));
            }
        }
    }

    Ok(None)
}

fn build_audio_info(buf: &[u8], first_off: usize, h1: FrameHeader, preserved_len: u64) -> AudioInfo {
    let frame_end = (first_off + h1.frame_len).min(buf.len());
    let first_frame = &buf[first_off..frame_end];
    let audio_bytes = preserved_len.saturating_sub(first_off as u64);

    let mut is_vbr = false;
    let mut duration_secs = 0.0f64;
    let mut bitrate_kbps = h1.bitrate_kbps;

    if let Some((vbr_flag, frames_opt, bytes_opt)) = parse_vbr_header(first_frame, &h1) {
        is_vbr = vbr_flag;
        if let Some(frames) = frames_opt {
            if frames > 0 {
                duration_secs = (frames as f64) * (h1.samples_per_frame as f64) / (h1.sample_rate as f64);
                let total_bytes = bytes_opt.map(|b| b as u64).unwrap_or(audio_bytes);
                if duration_secs > 0.0 {
                    bitrate_kbps = ((total_bytes as f64 * 8.0) / (duration_secs * 1000.0)).round() as u32;
                }
            }
        }
    }

    if duration_secs <= 0.0 {
        // Check first few frames in buffer to detect VBR without Xing header
        let mut pos = first_off;
        let mut sum_br = 0u64;
        let mut count = 0u64;
        let mut saw_diff = false;
        while pos + 4 <= buf.len() && count < 64 {
            let Some(h) = parse_mp3_frame_header(&buf[pos..]) else {
                break;
            };
            if h.version != h1.version || h.sample_rate != h1.sample_rate {
                break;
            }
            if h.bitrate_kbps != h1.bitrate_kbps {
                saw_diff = true;
            }
            sum_br += h.bitrate_kbps as u64;
            count += 1;
            pos += h.frame_len;
        }
        if saw_diff && count > 0 {
            is_vbr = true;
            bitrate_kbps = (sum_br / count) as u32;
        }
        if bitrate_kbps > 0 {
            duration_secs = (audio_bytes as f64 * 8.0) / (bitrate_kbps as f64 * 1000.0);
        }
    }

    AudioInfo {
        mpeg_version: version_label(h1.version).into(),
        layer: "Layer III".into(),
        sample_rate_hz: h1.sample_rate,
        bitrate_kbps,
        is_vbr,
        channels: h1.channels,
        channel_mode: channel_mode_label(h1.channel_mode_index).into(),
        duration_secs,
        first_frame_offset_in_preserved: first_off as u64,
    }
}

/// Helper to generate minimal valid MPEG-1 Layer III (44100 Hz, 128 kbps, 417 bytes/frame)
/// frames for tests & benchmarks.
pub fn make_valid_mp3_frames(num_frames: usize) -> Vec<u8> {
    // Header: 0xFF 0xFB (MPEG1, Layer III, no CRC), 0x90 (128 kbps, 44100 Hz, no pad), 0x00 (Stereo)
    // Frame size = 144 * 128000 / 44100 = 417 bytes
    let mut out = Vec::with_capacity(num_frames * 417);
    for i in 0..num_frames {
        let mut frame = vec![0u8; 417];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0x90;
        frame[3] = 0x00;
        // Put deterministic non-zero payload so frames are distinguishable
        frame[4] = (i & 0xFF) as u8;
        frame[5] = ((i >> 8) & 0xFF) as u8;
        out.extend_from_slice(&frame);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn probes_valid_mp3_frames() {
        let data = make_valid_mp3_frames(10);
        let mut cur = Cursor::new(&data);
        let info = probe_mp3_audio(&mut cur, 0, data.len() as u64)
            .unwrap()
            .expect("should detect MP3");
        assert_eq!(info.mpeg_version, "MPEG-1");
        assert_eq!(info.sample_rate_hz, 44100);
        assert_eq!(info.bitrate_kbps, 128);
        assert_eq!(info.channels, 2);
        assert!(info.duration_secs > 0.2 && info.duration_secs < 0.3);
    }

    #[test]
    fn probes_mp3_with_leading_junk_and_zeros() {
        let mut data = vec![0x00u8; 512];
        data.extend_from_slice(b"RANDOM_JUNK_PREFIX");
        data.extend_from_slice(&make_valid_mp3_frames(5));
        let mut cur = Cursor::new(&data);
        let info = probe_mp3_audio(&mut cur, 0, data.len() as u64)
            .unwrap()
            .expect("should detect MP3 after prefix");
        assert_eq!(info.first_frame_offset_in_preserved, (512 + 18) as u64);
    }

    #[test]
    fn rejects_non_mp3_and_empty() {
        let mut cur = Cursor::new(b"not an mp3 file at all, just text".to_vec());
        assert!(probe_mp3_audio(&mut cur, 0, 33).unwrap().is_none());
        let mut empty = Cursor::new(Vec::<u8>::new());
        assert!(probe_mp3_audio(&mut empty, 0, 0).unwrap().is_none());
    }
}
