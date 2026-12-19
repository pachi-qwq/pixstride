//! Pure Rust H.265 / HEVC video decoder.
//!
//! Decodes Main and Main 10 profile HEVC bitstreams, and 4:2:0 and 4:4:4
//! range-extensions streams up to 12 bits with every range-extension coding
//! tool (cross-component prediction, RDPCM, transform-skip rotation and
//! context, extended precision, persistent Rice adaptation, CABAC bypass
//! alignment, chroma QP offset lists, ...). 4:4:4 covers HEIF/HEIC images.
//! Streams the decoder cannot decode correctly are rejected with
//! [`DecodeError::Unsupported`] instead of being decoded wrongly: 4:2:2,
//! monochrome, bit depths above 12, and screen content coding. Input can be
//! Annex B (start-code delimited,
//! `.h265` files) via [`parse_annex_b`], length-prefixed NAL units from
//! MP4/MKV containers via [`parse_hvcc`], or single NAL units via
//! [`parse_nal`].
//!
//! The decoder passes all 147 vectors of the JCT-VC HEVC_v1 conformance
//! suite and the 34 JCT-VC-RExt vectors in its formats (4:2:0 and 4:4:4, up
//! to 12 bits), and is byte-exact against FFmpeg on its test fixtures,
//! including real 1080p Big Buck Bunny encodes in 8-bit and 10-bit.
//!
//! # Quick start
//!
//! [`Decoder::with_display_order`] returns frames in display order, as the
//! spec's output process does. It is the recommended mode; decoding order
//! remains the default only for compatibility (see below). Take frames with
//! [`next_output`](Decoder::next_output) after each NAL unit, and call
//! [`flush`](Decoder::flush) until it returns `None` at the end of the
//! stream:
//!
//! ```no_run
//! use rust_h265::{Decoder, PixelData, parse_annex_b};
//!
//! let data = std::fs::read("input.h265")?;
//! let mut decoder = Decoder::new().with_display_order();
//! let mut frames = Vec::new();
//!
//! for nal in parse_annex_b(&data) {
//!     decoder.decode_nal(&nal)?;
//!     while let Some(frame) = decoder.next_output() {
//!         frames.push(frame);
//!     }
//! }
//! while let Some(frame) = decoder.flush() {
//!     frames.push(frame);
//! }
//!
//! for frame in &frames {
//!     match &frame.y {
//!         PixelData::U8(luma) => { /* 8-bit samples */ }
//!         PixelData::U16(luma) => { /* 10-bit samples */ }
//!     }
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Decoding order
//!
//! Prefer display order. A decoder made with [`Decoder::new`] alone
//! returns each picture from [`decode_nal`](Decoder::decode_nal) once it
//! has ended (when the next picture starts, at an access unit delimiter,
//! end of sequence or end of bitstream NAL unit, or at
//! [`flush`](Decoder::flush)), in decoding order, and returns every decoded
//! picture, including those the spec does not output. This suits callers
//! that pair each frame with the container packet it came from. To display
//! such frames, sort them by
//! [`pic_order_cnt`](Frame::pic_order_cnt) within each coded video
//! sequence: POC restarts at every IDR or BLA picture, and at a CRA
//! picture that follows an end-of-sequence NAL unit.
//!
//! # Frames
//!
//! A [`Frame`] holds cropped `y`, `u` and `v` planes as [`PixelData`]:
//! `U8` for 8-bit streams, `U16` for deeper ones. `chroma_format_idc` is 1
//! for 4:2:0, where `u` and `v` have half the width and height, and 3 for
//! 4:4:4, where they are full size.
//!
//! # Threads
//!
//! [`Decoder::with_threads`] decodes on several threads with output
//! identical to single-threaded decoding: each picture on its own thread,
//! overlapping with the pictures it references (it waits only for the
//! reference rows it reads). Frames, and errors in slice data, come out of
//! later calls than with one thread; [`Decoder::next_error`] returns the
//! errors still waiting after the last NAL unit. The default is one
//! thread.
//!
//! # Resource limits
//!
//! [`Decoder::new`] rejects any SPS whose picture exceeds the Level 6.2
//! maximum of 35,651,584 luma samples or an estimated 512 MB of
//! per-picture state, with [`DecodeError::ResourceLimit`]. Use
//! [`Decoder::with_limits`] to change either bound.

// --- Internal modules (not part of the public API) ---
// allow(dead_code): internal modules contain utility functions, struct fields,
// and table constants kept for spec completeness / future use.
#[allow(dead_code)]
mod bitstream;
#[allow(dead_code)]
mod cabac;
#[allow(dead_code)]
mod cabac_tables;
#[allow(dead_code)]
mod cu_tree;
#[allow(dead_code)]
mod deblock;
#[allow(dead_code)]
mod inter_pred;
#[allow(dead_code)]
mod intra_pred;
#[allow(dead_code)]
mod inverse_transform;
mod output;
mod parallel;
#[allow(dead_code)]
pub(crate) mod pixel;
#[allow(dead_code)]
mod pps;
#[allow(dead_code)]
mod profile_tier_level;
#[allow(dead_code)]
mod residual_coding;
mod rowfilter;
#[allow(dead_code)]
mod sao;
#[allow(dead_code)]
mod scaling_list;
#[allow(dead_code)]
mod shared;
#[allow(dead_code)]
mod slice;
#[allow(dead_code)]
mod sps;
#[allow(dead_code)]
mod vps;
mod wavefront;

// --- Internal but needs pub(crate) access from decoder ---
#[allow(dead_code)]
pub(crate) mod dpb;

// --- Public modules ---
pub mod decoder;
pub mod error;
pub mod nal;

// --- Top-level re-exports for convenience ---
pub use decoder::{DecodeLimits, Decoder, Frame};
pub use error::DecodeError;
pub use nal::{NalUnit, NalUnitType, parse_annex_b, parse_hvcc, parse_nal};
pub use pixel::{Pixel, PixelData};
