//! Victoria 3 binary "flavor": how floats and text are decoded.
//!
//! Established Vic3 encoding (same lineage as CK3/Imperator):
//!   * f32 tokens are raw little-endian IEEE-754.
//!   * f64 tokens are 64-bit fixed-point integers with 5 fractional digits
//!     (i.e. the stored i64 divided by 100_000). Money/GDP/most rationals use
//!     this encoding.
//! Text is UTF-8 in modern Vic3 saves (older PDS titles used Windows-1252).

use std::borrow::Cow;

use jomini::binary::BinaryFlavor;
use jomini::{Encoding, Utf8Encoding};

#[derive(Debug, Default, Clone, Copy)]
pub struct Vic3Flavor;

impl Encoding for Vic3Flavor {
    fn decode<'a>(&self, data: &'a [u8]) -> Cow<'a, str> {
        Utf8Encoding::decode(data)
    }
}

impl BinaryFlavor for Vic3Flavor {
    fn visit_f32(&self, data: [u8; 4]) -> f32 {
        f32::from_le_bytes(data)
    }

    fn visit_f64(&self, data: [u8; 8]) -> f64 {
        i64::from_le_bytes(data) as f64 / 100_000.0
    }
}
