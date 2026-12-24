//! The Delta filter: each byte is the difference from an earlier one.

use alloc::boxed::Box;

#[derive(Clone, Debug)]
pub(in crate::xz) struct Delta {
    /// The distance to the earlier byte; 0 stands for 256.
    distance: u8,
    /// The last 256 bytes of the output, the latest behind `next`.
    history: Box<[u8; 256]>,
    /// Where the next byte goes. It moves down.
    next: u8,
}

impl Delta {
    /// The filter with its property byte: the distance less one.
    pub(super) fn new(property: u8) -> Self {
        Self {
            distance: property.wrapping_add(1),
            history: Box::new([0; 256]),
            next: 0,
        }
    }

    pub(super) fn undo(&mut self, data: &mut [u8]) {
        for byte in data {
            let earlier = self.history[usize::from(self.next.wrapping_add(self.distance))];
            *byte = byte.wrapping_add(earlier);
            self.history[usize::from(self.next)] = *byte;
            self.next = self.next.wrapping_sub(1);
        }
    }
}
