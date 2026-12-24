//! What tells a decoder with several threads where to start.
//!
//! The encoder divides long inputs into *stripes*. No copy in a stripe goes
//! back to the data in front of it, so a thread can start to decode at any
//! of them. In front of every stripe but the first, the stream has a
//! meta-block of metadata, which decoders skip: a marker. One more marker
//! follows the last stripe, and then the empty meta-block that ends the
//! stream and takes one byte. So a decoder finds the last marker at once,
//! and each marker leads it to the one before.
//!
//! A stream of a single stripe has no markers. What they say is only a
//! hint: any other data can look like one.

/// The first bytes of a marker. They have no meaning, but are rare in other
/// data.
const SIGNATURE: [u8; 4] = [0x9b, 0x54, 0x50, 0xe6];

/// The length of the metadata.
pub(super) const MARKER_LEN: usize = 18;

/// The metadata between two stripes, or behind the last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Marker {
    /// The length of the output in front of it.
    pub(super) position: u64,
    /// How many bytes of the stream belong to the stripe in front of it, up
    /// to the end of the marker.
    pub(super) stripe: u32,
    /// The last two bytes of the output in front of it. The codes of the
    /// first two literals behind it can depend on them.
    pub(super) before: [u8; 2],
}

impl Marker {
    /// What a marker at the start of the stream would say.
    #[cfg(feature = "std")]
    pub(super) const START: Self = Self {
        position: 0,
        stripe: 0,
        before: [0; 2],
    };

    pub(super) fn to_bytes(self) -> [u8; MARKER_LEN] {
        let mut bytes = [0; MARKER_LEN];
        bytes[..4].copy_from_slice(&SIGNATURE);
        bytes[4..12].copy_from_slice(&self.position.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.stripe.to_le_bytes());
        bytes[16..].copy_from_slice(&self.before);
        bytes
    }

    /// Adds `by` to [`Marker::stripe`] of the marker at the end of `bytes`.
    pub(super) fn lengthen_stripe(bytes: &mut [u8], by: usize) {
        if let Some(marker) = bytes.last_chunk_mut::<MARKER_LEN>()
            && let Some((_, rest)) = marker.split_first_chunk_mut::<12>()
            && let Some(stripe) = rest.first_chunk_mut::<4>()
        {
            let sum = u32::from_le_bytes(*stripe) as usize + by;
            *stripe = u32::try_from(sum).unwrap_or(u32::MAX).to_le_bytes();
        }
    }

    /// The marker that ends at the end of `bytes`, if there is one.
    #[cfg(feature = "std")]
    pub(super) fn at_end(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; MARKER_LEN] = bytes.last_chunk()?;
        let (signature, rest) = bytes.split_first_chunk::<4>()?;
        let (position, rest) = rest.split_first_chunk::<8>()?;
        let (stripe, rest) = rest.split_first_chunk::<4>()?;
        (*signature == SIGNATURE).then_some(Self {
            position: u64::from_le_bytes(*position),
            stripe: u32::from_le_bytes(*stripe),
            before: *rest.first_chunk()?,
        })
    }
}
