//! All rotations in order, from the order of the stars.
//!
//! The rows of the rotations with the same first byte form a *bucket*. In
//! a bucket the large rotations come before the small ones, because a
//! smaller byte follows the run of the first byte in them and a larger one
//! in the others.
//!
//! Two rotations with the same first byte sort like those that start a byte
//! later. So if the rows are read in order, and for each of them the
//! rotation that starts a byte *before* it is put in the next free row of
//! its bucket, then the rows of a bucket get filled in the right order, as
//! far as the rows that are read are there:
//!
//! - The first pass goes from the first row to the last and puts the large
//!   rotations. A large one sorts after the one that starts a byte later,
//!   so it is put before the pass comes to it. Among the small ones only
//!   the stars come after a large one, and these are read from the list.
//! - The second pass goes from the last row to the first and puts the small
//!   rotations, each bucket from its end. All large ones are there, and
//!   a small one sorts before the one that starts a byte later.
//!
//! Which kind the rotation before a row is follows from the bytes: large if
//! its first byte is larger, small if it is smaller, and the same kind as
//! the row if the bytes are equal.
//!
//! # Speed
//!
//! The kinds change like the text does, so a branch on them would often be
//! predicted wrong. Instead, every rotation is written, those of the other
//! kind to a spare row. What limits the speed then is the chain through the
//! ends of the buckets, each of which is read right after it was written.
//! Two rows at a time make this chain half as long.

/// The state of a pass.
struct Pass<'a> {
    /// The text with two bytes before it.
    text: &'a [u8],
    /// The place of a rotation in the high 24 bits and the byte before it in
    /// the low eight, so that this byte is at hand when the row is read.
    rows: &'a mut [u32],
    /// The end of the rows that are filled in each bucket: the next free row
    /// in the first pass, the last filled one in the second.
    ends: [u32; 256],
}

/// Fills `rows` with the rotations: their places in the high 24 bits, the
/// bytes before them in the low eight. The last one of `rows` is the spare
/// one.
///
/// `text` begins at a star, with two bytes of its end before that and two
/// bytes of its start after the end. `stars` are the places of the stars in
/// order; the first star of the text is the one after the end.
pub(super) fn induce(text: &[u8], counts: &[u32; 256], stars: &[u64], rows: &mut [u32]) {
    let mut starts = [0; 256];
    let mut ends = [0; 256];
    let mut end = 0;
    for byte in 0..256 {
        starts[byte] = end;
        end += counts[byte];
        ends[byte] = end;
    }

    let mut pass = Pass {
        text,
        rows,
        ends: starts,
    };
    let mut stars = stars.iter().map(|&star| star as u32).peekable();
    for byte in 0..256 {
        let mut row = starts[byte];
        while row < pass.ends[byte] {
            if row + 1 < pass.ends[byte] {
                pass.put_two_large(row as usize, byte);
                row += 2;
            } else {
                pass.put_large(pass.rows[row as usize], byte);
                row += 1;
            }
        }
        while let Some(place) = stars.next_if(|&star| usize::from(text[star as usize + 2]) == byte)
        {
            pass.put_large(place << 8 | u32::from(text[place as usize + 1]), byte);
        }
    }

    // The large rows of a bucket end where the first pass left off.
    let large = core::mem::replace(&mut pass.ends, ends);
    for byte in (0..256).rev() {
        let mut row = ends[byte];
        while row > large[byte] {
            if row >= pass.ends[byte] + 2 {
                pass.put_two_small(row as usize, byte + 1);
                row -= 2;
            } else {
                row -= 1;
                pass.put_small(pass.rows[row as usize], byte + 1);
            }
        }
        while row >= starts[byte] + 2 {
            pass.put_two_small(row as usize, byte);
            row -= 2;
        }
        if row > starts[byte] {
            pass.put_small(pass.rows[row as usize - 1], byte);
        }
    }
}

impl Pass<'_> {
    /// The row of the rotation that starts a byte before the one in `row`.
    #[inline(always)]
    fn before(&self, row: u32) -> u32 {
        (row & !0xff).wrapping_sub(0x100) | u32::from(self.text[(row >> 8) as usize])
    }

    /// Writes the rotation before `row` to its place, or to the spare row.
    #[inline(always)]
    fn write(&mut self, row: u32, keep: bool, place: u32) {
        let place = if keep {
            place as usize
        } else {
            self.rows.len() - 1
        };
        self.rows[place] = self.before(row);
    }

    /// Puts the rotation before `row` if its first byte is at least `least`.
    #[inline(always)]
    fn put_large(&mut self, row: u32, least: usize) {
        let byte = (row & 0xff) as usize;
        let keep = byte >= least;
        let place = self.ends[byte];
        self.ends[byte] = place + u32::from(keep);
        self.write(row, keep, place);
    }

    /// The same for the rows `at` and `at` + 1.
    #[inline(always)]
    fn put_two_large(&mut self, at: usize, least: usize) {
        let [x, y] = [self.rows[at], self.rows[at + 1]];
        let [a, b] = [x, y].map(|row| (row & 0xff) as usize);
        let [keep_x, keep_y] = [a, b].map(|byte| byte >= least);
        let to_x = self.ends[a];
        // The first one may have just taken a row of the same bucket.
        let to_y = self.ends[b] + u32::from(a == b && keep_x);
        self.ends[a] = to_x + u32::from(keep_x);
        self.ends[b] = to_y + u32::from(keep_y);
        self.write(x, keep_x, to_x);
        self.write(y, keep_y, to_y);
    }

    /// Puts the rotation before `row` if its first byte is below `limit`.
    #[inline(always)]
    fn put_small(&mut self, row: u32, limit: usize) {
        let byte = (row & 0xff) as usize;
        let keep = byte < limit;
        let place = self.ends[byte] - u32::from(keep);
        self.ends[byte] = place;
        self.write(row, keep, place);
    }

    /// The same for the rows `at` - 1 and `at` - 2.
    #[inline(always)]
    fn put_two_small(&mut self, at: usize, limit: usize) {
        let [x, y] = [self.rows[at - 1], self.rows[at - 2]];
        let [a, b] = [x, y].map(|row| (row & 0xff) as usize);
        let [keep_x, keep_y] = [a, b].map(|byte| byte < limit);
        let to_x = self.ends[a] - u32::from(keep_x);
        let to_y = self.ends[b] - u32::from(a == b && keep_x) - u32::from(keep_y);
        self.ends[a] = to_x;
        self.ends[b] = to_y;
        self.write(x, keep_x, to_x);
        self.write(y, keep_y, to_y);
    }
}
