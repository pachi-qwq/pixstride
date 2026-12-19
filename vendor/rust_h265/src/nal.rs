//! HEVC NAL unit parsing — Annex B and HVCC (length-prefixed) formats.
//!
//! HEVC NAL header is 2 bytes (vs. 1 byte in H.264):
//!
//! ```text
//!   bit  0       1               7 8           13 14                  15
//!       +-+-------------------------+-------------+----------------------+
//!       |F|     nal_unit_type       | nuh_layer_id| nuh_temporal_id_plus1|
//!       +-+-------------------------+-------------+----------------------+
//!         (6 bits)                   (6 bits)      (3 bits)
//! ```
//!
//! - `forbidden_zero_bit` (F): must be 0.
//! - `nal_unit_type`: 6 bits, values 0..63 (HEVC spec table 7-1).
//! - `nuh_layer_id`: 6 bits. 0 for base layer; non-zero only for SHVC/MV-HEVC.
//! - `nuh_temporal_id_plus1`: 3 bits, must be > 0. `temporal_id = value - 1`.

use std::borrow::Cow;

/// HEVC NAL unit type (HEVC spec table 7-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalUnitType {
    // VCL (slice) NAL units.
    /// TRAIL_N: trailing picture, sub-layer non-reference. Type 0.
    TrailN,
    /// TRAIL_R: trailing picture, sub-layer reference. Type 1.
    TrailR,
    /// TSA_N: temporal sub-layer access picture, sub-layer non-reference. Type 2.
    TsaN,
    /// TSA_R: temporal sub-layer access picture, sub-layer reference. Type 3.
    TsaR,
    /// STSA_N: step-wise temporal sub-layer access picture, sub-layer non-reference. Type 4.
    StsaN,
    /// STSA_R: step-wise temporal sub-layer access picture, sub-layer reference. Type 5.
    StsaR,
    /// RADL_N: random access decodable leading picture, sub-layer non-reference. Type 6.
    RadlN,
    /// RADL_R: random access decodable leading picture, sub-layer reference. Type 7.
    RadlR,
    /// RASL_N: random access skipped leading picture, sub-layer non-reference. Type 8.
    RaslN,
    /// RASL_R: random access skipped leading picture, sub-layer reference. Type 9.
    RaslR,
    /// BLA_W_LP: broken link access picture, may have leading pictures. Type 16.
    BlaWLp,
    /// BLA_W_RADL: broken link access picture, may have RADL leading pictures. Type 17.
    BlaWRadl,
    /// BLA_N_LP: broken link access picture without leading pictures. Type 18.
    BlaNLp,
    /// IDR_W_RADL: instantaneous decoding refresh picture, may have RADL leading pictures. Type 19.
    IdrWRadl,
    /// IDR_N_LP: instantaneous decoding refresh picture without leading pictures. Type 20.
    IdrNLp,
    /// CRA_NUT: clean random access picture. Type 21.
    Cra,
    // Non-VCL NAL units.
    /// VPS_NUT: video parameter set. Type 32.
    Vps,
    /// SPS_NUT: sequence parameter set. Type 33.
    Sps,
    /// PPS_NUT: picture parameter set. Type 34.
    Pps,
    /// AUD_NUT: access unit delimiter. Type 35.
    Aud,
    /// EOS_NUT: end of sequence. Type 36.
    Eos,
    /// EOB_NUT: end of bitstream. Type 37.
    Eob,
    /// FD_NUT: filler data. Type 38.
    Fd,
    /// PREFIX_SEI_NUT: supplemental enhancement information, prefix. Type 39.
    PrefixSei,
    /// SUFFIX_SEI_NUT: supplemental enhancement information, suffix. Type 40.
    SuffixSei,
    /// Any other type: reserved or unspecified values, which the decoder
    /// ignores. Holds the raw `nal_unit_type`.
    Other(u8),
}

impl NalUnitType {
    /// True for slice NAL types (VCL: 0..31). The values 22..23 (RSV_IRAP_VCL)
    /// and 24..31 (RSV_VCL) are also slice types but reserved.
    pub fn is_vcl(self) -> bool {
        match self {
            NalUnitType::TrailN
            | NalUnitType::TrailR
            | NalUnitType::TsaN
            | NalUnitType::TsaR
            | NalUnitType::StsaN
            | NalUnitType::StsaR
            | NalUnitType::RadlN
            | NalUnitType::RadlR
            | NalUnitType::RaslN
            | NalUnitType::RaslR
            | NalUnitType::BlaWLp
            | NalUnitType::BlaWRadl
            | NalUnitType::BlaNLp
            | NalUnitType::IdrWRadl
            | NalUnitType::IdrNLp
            | NalUnitType::Cra => true,
            // Reserved VCL types (RSV_VCL_N10..RSV_VCL31) are not decodable;
            // decoders shall ignore them (spec 7.4.2.2).
            NalUnitType::Other(_) => false,
            _ => false,
        }
    }

    /// True for IDR pictures (types 19, 20).
    pub fn is_idr(self) -> bool {
        matches!(self, NalUnitType::IdrWRadl | NalUnitType::IdrNLp)
    }

    /// True for CRA (Clean Random Access) pictures.
    pub fn is_cra(self) -> bool {
        matches!(self, NalUnitType::Cra)
    }

    /// True for IRAP (Intra Random Access Point) pictures: BLA, IDR, CRA.
    /// These are the only NAL types where decoding can start cleanly.
    pub fn is_irap(self) -> bool {
        matches!(
            self,
            NalUnitType::BlaWLp
                | NalUnitType::BlaWRadl
                | NalUnitType::BlaNLp
                | NalUnitType::IdrWRadl
                | NalUnitType::IdrNLp
                | NalUnitType::Cra
        )
    }
}

impl From<u8> for NalUnitType {
    fn from(val: u8) -> Self {
        match val {
            0 => NalUnitType::TrailN,
            1 => NalUnitType::TrailR,
            2 => NalUnitType::TsaN,
            3 => NalUnitType::TsaR,
            4 => NalUnitType::StsaN,
            5 => NalUnitType::StsaR,
            6 => NalUnitType::RadlN,
            7 => NalUnitType::RadlR,
            8 => NalUnitType::RaslN,
            9 => NalUnitType::RaslR,
            16 => NalUnitType::BlaWLp,
            17 => NalUnitType::BlaWRadl,
            18 => NalUnitType::BlaNLp,
            19 => NalUnitType::IdrWRadl,
            20 => NalUnitType::IdrNLp,
            21 => NalUnitType::Cra,
            32 => NalUnitType::Vps,
            33 => NalUnitType::Sps,
            34 => NalUnitType::Pps,
            35 => NalUnitType::Aud,
            36 => NalUnitType::Eos,
            37 => NalUnitType::Eob,
            38 => NalUnitType::Fd,
            39 => NalUnitType::PrefixSei,
            40 => NalUnitType::SuffixSei,
            v => NalUnitType::Other(v),
        }
    }
}

/// One NAL unit, as produced by [`parse_annex_b`], [`parse_hvcc`] or
/// [`parse_nal`] and consumed by
/// [`Decoder::decode_nal`](crate::Decoder::decode_nal).
#[derive(Debug)]
pub struct NalUnit<'a> {
    /// `nal_unit_type` from the NAL unit header.
    pub nal_unit_type: NalUnitType,
    /// `nuh_layer_id` from the NAL unit header: 0 for the base layer, the
    /// only layer this decoder decodes.
    pub nuh_layer_id: u8,
    /// `temporal_id` derived as `nuh_temporal_id_plus1 - 1`. Always 0..6.
    pub temporal_id: u8,
    /// RBSP payload (the bytes after the 2-byte NAL header, with emulation
    /// prevention bytes removed). Borrowed from the input when no EPB are
    /// present, owned otherwise.
    pub rbsp: Cow<'a, [u8]>,
    /// NAL-space byte positions (relative to the NAL payload start — i.e.
    /// after the 2-byte NAL header) at which an emulation prevention byte
    /// (0x03) was removed. Empty when no EPBs were present. HEVC spec
    /// 7.4.7.1 `entry_point_offset_minus1[]` is defined in NAL-space units
    /// (it counts EPBs); consumers that index into `rbsp` using those
    /// offsets must subtract the count of EPBs whose position is ≤ the
    /// target NAL offset to convert NAL → RBSP addresses.
    pub epb_positions: Vec<u32>,
}

/// Split an Annex B bytestream into NAL units.
/// Handles both 3-byte (`00 00 01`) and 4-byte (`00 00 00 01`) start codes.
pub fn parse_annex_b(data: &[u8]) -> Vec<NalUnit<'_>> {
    let mut nals = Vec::new();
    // Find first start code
    let mut i = match find_start_code(data, 0) {
        Some((pos, _)) => pos,
        None => return nals,
    };

    loop {
        // i points to first byte after start code (the NAL header byte 0)
        if i >= data.len() {
            break;
        }

        // Find the next start code to determine where this NAL ends
        let nal_end = match find_start_code(data, i) {
            Some((pos, sc_start)) => {
                let end = sc_start;
                // Strip trailing zeros before the start code
                let mut e = end;
                while e > i && data[e - 1] == 0 {
                    e -= 1;
                }
                (e, Some(pos))
            }
            None => (data.len(), None),
        };

        let nal_data = &data[i..nal_end.0];
        // HEVC NAL header is 2 bytes; need at least that.
        if nal_data.len() >= 2 {
            let b0 = nal_data[0];
            let b1 = nal_data[1];
            // forbidden_zero_bit (MSB of byte 0) must be 0
            if b0 & 0x80 == 0 {
                let nal_unit_type = NalUnitType::from((b0 >> 1) & 0x3F);
                // nuh_layer_id is 6 bits split across the two header bytes:
                // 1 LSB of byte 0 (= MSB of layer_id) + top 5 bits of byte 1
                let nuh_layer_id = ((b0 & 0x01) << 5) | (b1 >> 3);
                let temporal_id_plus1 = b1 & 0x07;
                // nuh_temporal_id_plus1 must be > 0 (spec 7.4.2.2). Skip
                // malformed headers rather than panicking.
                if temporal_id_plus1 > 0 {
                    let temporal_id = temporal_id_plus1 - 1;
                    let (rbsp, epb_positions) = remove_emulation_prevention(&nal_data[2..]);
                    nals.push(NalUnit {
                        nal_unit_type,
                        nuh_layer_id,
                        temporal_id,
                        epb_positions,
                        rbsp,
                    });
                }
            }
        }

        match nal_end.1 {
            Some(pos) => i = pos,
            None => break,
        }
    }

    nals
}

/// Find the next start code starting from `offset`.
/// Returns (position after start code, position of start code beginning).
fn find_start_code(data: &[u8], offset: usize) -> Option<(usize, usize)> {
    let mut i = offset;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some((i + 3, i));
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some((i + 4, i));
            }
        }
        i += 1;
    }
    None
}

/// Remove emulation prevention bytes (0x03 in `00 00 03` sequences).
/// Returns a borrowed slice when no emulation prevention bytes are found
/// (the common case), avoiding allocation entirely. Also returns the
/// NAL-space byte positions where each EPB was located (empty on the
/// fast path).
fn remove_emulation_prevention(data: &[u8]) -> (Cow<'_, [u8]>, Vec<u32>) {
    // Fast path: scan for 00 00 03. If none found, return borrowed slice.
    let has_epb = data.windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] == 3);
    if !has_epb {
        return (Cow::Borrowed(data), Vec::new());
    }

    // Slow path: copy with emulation prevention removal.
    let mut rbsp = Vec::with_capacity(data.len());
    let mut epb_positions = Vec::new();
    let mut i = 0;
    while i < data.len() {
        if i + 2 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 3 {
            rbsp.push(0);
            rbsp.push(0);
            // Record the NAL-space position of the removed 0x03 byte.
            epb_positions.push((i + 2) as u32);
            i += 3; // skip the 0x03 byte
        } else {
            rbsp.push(data[i]);
            i += 1;
        }
    }
    (Cow::Owned(rbsp), epb_positions)
}

/// Parse a single raw NAL unit (no start code, no length prefix).
///
/// `nal_data` should start with the 2-byte NAL header. Returns `None` if
/// the data is too short or the header is malformed (forbidden bit set,
/// `nuh_temporal_id_plus1 == 0`).
pub fn parse_nal(nal_data: &[u8]) -> Option<NalUnit<'_>> {
    if nal_data.len() < 2 {
        return None;
    }
    let b0 = nal_data[0];
    let b1 = nal_data[1];
    if b0 & 0x80 != 0 {
        return None; // forbidden_zero_bit set
    }
    let nal_unit_type = NalUnitType::from((b0 >> 1) & 0x3F);
    let nuh_layer_id = ((b0 & 0x01) << 5) | (b1 >> 3);
    let temporal_id_plus1 = b1 & 0x07;
    if temporal_id_plus1 == 0 {
        return None;
    }
    let temporal_id = temporal_id_plus1 - 1;
    let (rbsp, epb_positions) = remove_emulation_prevention(&nal_data[2..]);
    Some(NalUnit {
        nal_unit_type,
        nuh_layer_id,
        temporal_id,
        rbsp,
        epb_positions,
    })
}

/// Split length-prefixed NAL units (HVCC / hvcC format from MP4/MKV containers).
///
/// Each NAL unit in `data` is preceded by a big-endian length field of
/// `length_size` bytes (typically 4, from `HEVCDecoderConfigurationRecord.
/// lengthSizeMinusOne + 1`). This is the format produced by MP4/MKV demuxers
/// for each video packet.
///
/// Unlike Annex B, HVCC data does NOT contain start codes and does NOT
/// require emulation-prevention-byte handling within the length field itself
/// (EPBs still exist within the NAL payload and are removed as usual).
///
/// Returns an empty vec if `length_size` is 0 or > 4.
///
/// # Example
///
/// ```
/// use rust_h265::parse_hvcc;
///
/// // Minimal VPS NAL: 4-byte length (6) + 2-byte header + 4 bytes payload
/// let data = [
///     0x00, 0x00, 0x00, 0x06,  // length = 6
///     0x40, 0x01,              // NAL header: VPS, layer 0, tid 0
///     0x00, 0x00, 0x00, 0x00,  // payload
/// ];
/// let nals = parse_hvcc(&data, 4);
/// assert_eq!(nals.len(), 1);
/// assert_eq!(nals[0].nal_unit_type, rust_h265::NalUnitType::Vps);
/// ```
pub fn parse_hvcc(data: &[u8], length_size: u8) -> Vec<NalUnit<'_>> {
    if length_size == 0 || length_size > 4 {
        return Vec::new();
    }
    let ls = length_size as usize;
    let mut nals = Vec::new();
    let mut i = 0;

    while i + ls <= data.len() {
        // Read big-endian length.
        let mut nal_len: usize = 0;
        for j in 0..ls {
            nal_len = (nal_len << 8) | data[i + j] as usize;
        }
        i += ls;

        if nal_len == 0 || i + nal_len > data.len() {
            break;
        }

        let nal_data = &data[i..i + nal_len];
        if let Some(nal) = parse_nal(nal_data) {
            nals.push(nal);
        }
        i += nal_len;
    }

    nals
}
