//! Reads big-endian bit fields from a slice.

/// Reading past the end gives zeros instead of an error, so that hot loops don't have to check.
/// Callers must check [`Bits::overrun`] before trusting what they decoded.
#[derive(Clone)]
pub struct Bits<'a> {
    data: &'a [u8],
    /// Index of the next byte to load. Goes past the end of `data` on an overrun.
    pos: usize,
    /// Unread bits, starting at the top. Only the first `count` are valid, but any bits set below
    /// those already agree with the data that will be loaded there.
    acc: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            acc: 0,
            count: 0,
        }
    }

    /// Whether more bits were read than there are.
    pub fn overrun(&self) -> bool {
        self.position() > self.data.len() as u64 * 8
    }

    /// The number of bits read so far.
    pub fn position(&self) -> u64 {
        self.pos as u64 * 8 - u64::from(self.count)
    }

    /// The bytes read so far, including one that was only partly read.
    pub fn consumed(&self) -> &'a [u8] {
        let len = self.position().div_ceil(8) as usize;
        &self.data[..len.min(self.data.len())]
    }

    /// Makes at least 56 bits valid.
    #[inline(always)]
    pub fn refill(&mut self) {
        if let Some(next) = self.data.get(self.pos..).and_then(|d| d.first_chunk()) {
            self.acc |= u64::from_be_bytes(*next) >> self.count;
            let bytes = (63 - self.count) / 8;
            self.pos += bytes as usize;
            self.count += bytes * 8;
        } else {
            self.refill_near_end();
        }
    }

    #[cold]
    fn refill_near_end(&mut self) {
        while self.count < 56 {
            let byte = self.data.get(self.pos).copied().unwrap_or(0);
            self.acc |= u64::from(byte) << (56 - self.count);
            self.pos += 1;
            self.count += 8;
        }
    }

    /// Takes `n` bits, which must be valid already.
    #[inline(always)]
    fn take(&mut self, n: u32) -> u64 {
        debug_assert!(n <= self.count);
        // Two shifts, because shifting by 64 when n is 0 would overflow.
        let value = self.acc >> 1 >> (63 - n);
        self.acc <<= n;
        self.count -= n;
        value
    }

    /// Reads up to 56 bits.
    #[inline(always)]
    pub fn bits(&mut self, n: u32) -> u64 {
        self.refill();
        self.take(n)
    }

    /// Reads a two's complement number of up to 56 bits.
    #[inline(always)]
    pub fn signed(&mut self, n: u32) -> i64 {
        let unused = 64 - n.max(1);
        (self.bits(n) << unused) as i64 >> unused
    }

    /// Counts zero bits up to the next one bit, reads past it, and then reads `n` more bits, up to
    /// 32. The count is cut short on an overrun.
    pub fn unary_then_bits(&mut self, n: u32) -> (u64, u64) {
        self.refill();
        self.unary_then_bits_buffered(n)
    }

    /// Like [`Self::unary_then_bits`], but faster if few enough bits were read since `refill`.
    #[inline(always)]
    pub fn unary_then_bits_buffered(&mut self, n: u32) -> (u64, u64) {
        let zeros = self.acc.leading_zeros();
        if zeros + 1 + n <= self.count {
            self.take(zeros + 1);
            (zeros.into(), self.take(n))
        } else {
            (self.long_unary(), self.bits(n))
        }
    }

    #[cold]
    fn long_unary(&mut self) -> u64 {
        let mut total = 0;
        loop {
            self.refill();
            let zeros = self.acc.leading_zeros();
            if zeros < self.count {
                self.take(zeros + 1);
                return total + u64::from(zeros);
            }
            total += u64::from(self.count);
            self.take(self.count);
            if self.overrun() {
                return total;
            }
        }
    }

    /// Reads one bits up to and including the next zero bit, but at most `max` bits (up to 56).
    /// Returns the number of ones.
    #[inline(always)]
    pub fn ones(&mut self, max: u32) -> u32 {
        self.refill();
        let ones = self.acc.leading_ones().min(max);
        self.take((ones + 1).min(max));
        ones
    }

    /// Reads the remainder of a division by 2^`n` - 1, where `n` is 2 to 32. 0 is stored in `n` - 1
    /// zero bits, and other values are stored in `n` bits as one more than they are.
    #[inline(always)]
    pub fn remainder(&mut self, n: u32) -> u32 {
        self.refill();
        let value = (self.acc >> (64 - n)) as u32;
        self.take(n - u32::from(value < 2));
        value.saturating_sub(1)
    }

    pub fn skip(&mut self, n: u64) {
        let position = self.position() + n;
        self.pos = usize::try_from(position / 8).unwrap_or(usize::MAX / 16);
        self.acc = 0;
        self.count = 0;
        self.bits((position % 8) as u32);
    }

    /// Skips to the next byte boundary.
    pub fn align(&mut self) {
        self.take(self.count % 8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fields_across_refills() {
        let data: Vec<u8> = (0..40u8).map(|i| i.wrapping_mul(37) ^ 11).collect();
        let bit = |i: usize| u64::from(data[i / 8] >> (7 - i % 8) & 1);
        for width in 1..=56 {
            let mut bits = Bits::new(&data);
            let mut at = 0;
            while at + width <= data.len() * 8 {
                let expected = (at..at + width).fold(0, |n, i| n << 1 | bit(i));
                assert_eq!(bits.bits(width as u32), expected, "{width} bits at {at}");
                at += width;
                assert_eq!(bits.position(), at as u64);
            }
            assert!(!bits.overrun());
            bits.bits(56);
            assert!(bits.overrun());
        }
    }

    #[test]
    fn counts_runs_of_any_length() {
        for zeros in 0..300 {
            let mut data = vec![0; 50];
            data[zeros / 8] = 0x80 >> (zeros % 8);
            data[zeros / 8 + 1] = 0xa5;
            let mut bits = Bits::new(&data);
            let mut rest = Bits::new(&data);
            rest.skip(zeros as u64 + 1);
            assert_eq!(bits.unary_then_bits(20), (zeros as u64, rest.bits(20)));
            assert_eq!(bits.position(), rest.position());
        }
        let mut bits = Bits::new(&[0; 100]);
        bits.unary_then_bits(0);
        assert!(bits.overrun());
    }

    #[test]
    fn reads_remainders() {
        let mut bits = Bits::new(&[0b0000_0011, 0b1100_0000]);
        assert_eq!((bits.remainder(4), bits.position()), (0, 3));
        assert_eq!((bits.remainder(4), bits.position()), (0, 6));
        assert_eq!((bits.remainder(4), bits.position()), (14, 10));
        assert!(!bits.overrun());
    }

    #[test]
    fn caps_ones() {
        let mut bits = Bits::new(&[0b1110_1111, 0b1111_1000]);
        assert_eq!((bits.ones(9), bits.position()), (3, 4));
        assert_eq!((bits.ones(9), bits.position()), (9, 13));
        assert_eq!((bits.ones(9), bits.position()), (0, 14));
    }
}
