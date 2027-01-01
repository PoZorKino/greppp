use super::AsciiRun;
use std::arch::x86_64::*;

#[inline]
fn consecutive(mut mask: u64, len: usize) -> u64 {
    debug_assert!((1..=16).contains(&len));
    if len == 1 { return mask; }
    mask &= mask >> 1;
    if len < 4 { return mask & (mask >> (len - 2)); }
    mask &= mask >> 2;
    if len < 8 { return mask & (mask >> (len - 4)); }
    mask &= mask >> 4;
    mask & (mask >> (len - 8))
}

#[target_feature(enable = "avx2,popcnt")]
pub(super) unsafe fn count_class<const LINES: bool>(
    ascii: [u64; 2], data: &[u8], runs: bool, previous: &mut bool,
) -> u64 {
    let mut columns = [0u8; 16];
    for (i, column) in columns.iter_mut().enumerate() {
        for row in 0..8 {
            *column |= (((ascii[row / 4] >> ((row % 4) * 16 + i)) & 1) as u8) << row;
        }
    }
    let rows = [1u8, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];
    let low = _mm256_broadcastsi128_si256(_mm_loadu_si128(columns.as_ptr().cast()));
    let high = _mm256_broadcastsi128_si256(_mm_loadu_si128(rows.as_ptr().cast()));
    let mask = _mm256_set1_epi8(15);
    let classify = |v| {
        let x = _mm256_shuffle_epi8(low, _mm256_and_si256(v, mask));
        let y = _mm256_shuffle_epi8(high, _mm256_and_si256(_mm256_srli_epi16(v, 4), mask));
        !_mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_and_si256(x, y), _mm256_setzero_si256())) as u32
    };
    let newline = _mm256_set1_epi8(b'\n' as i8);
    let join = |a: u32, b: u32| a as u64 | ((b as u64) << 32);
    let mut total = 0;
    let mut carry = *previous as u8;
    let mut chunks = data.chunks_exact(64);
    for bytes in &mut chunks {
        let a = _mm256_loadu_si256(bytes.as_ptr().cast());
        let b = _mm256_loadu_si256(bytes.as_ptr().add(32).cast());
        let hits = join(classify(a), classify(b));
        if LINES {
            let lines = join(_mm256_movemask_epi8(_mm256_cmpeq_epi8(a, newline)) as u32,
                             _mm256_movemask_epi8(_mm256_cmpeq_epi8(b, newline)) as u32);
            let mut sum = 0;
            carry = _addcarry_u64(carry, !lines, hits, &mut sum);
            total += (sum & lines).count_ones() as u64;
        } else if runs {
            total += (hits & !((hits << 1) | carry as u64)).count_ones() as u64;
            carry = (hits >> 63) as u8;
        } else {
            total += hits.count_ones() as u64;
        }
    }
    for &c in chunks.remainder() {
        let hit = (ascii[(c / 64) as usize] >> (c % 64)) & 1;
        if LINES {
            if c == b'\n' {
                total += carry as u64;
                carry = 0;
            } else {
                carry |= hit as u8;
            }
        } else {
            total += hit & !u64::from(runs && carry != 0);
            carry = hit as u8;
        }
    }
    *previous = carry != 0;
    if LINES { total += carry as u64; }
    total
}

#[target_feature(enable = "avx2")]
unsafe fn join(x: __m256i, y: __m256i) -> u64 {
    _mm256_movemask_epi8(x) as u32 as u64 | ((_mm256_movemask_epi8(y) as u64) << 32)
}

#[target_feature(enable = "avx2,popcnt")]
unsafe fn matching_lines(h: &[u8], len: usize, mask: impl Fn(__m256i, __m256i) -> u64) -> u64 {
    debug_assert!((1..=16).contains(&len));
    let newline = _mm256_set1_epi8(b'\n' as i8);
    let valid = u64::MAX >> (len - 1);
    let step = 65 - len;
    let mut total = 0;
    let mut open = 0;
    let mut at = 0;
    let mut tail = [b'\n'; 64];
    while at < h.len() {
        let bytes = if h.len() - at >= 64 {
            h.as_ptr().add(at)
        } else {
            tail[..h.len() - at].copy_from_slice(&h[at..]);
            tail.as_ptr()
        };
        let x = _mm256_loadu_si256(bytes.cast());
        let y = _mm256_loadu_si256(bytes.add(32).cast());
        let hits = mask(x, y);
        if hits != 0 || open != 0 {
            let lines = join(_mm256_cmpeq_epi8(x, newline), _mm256_cmpeq_epi8(y, newline)) & valid;
            let mut sum = 0;
            open = _addcarry_u64(open, !lines, hits, &mut sum);
            total += (sum & lines).count_ones() as u64;
        }
        if h.len() - at <= 64 { break; }
        at += step;
    }
    total + open as u64
}

#[target_feature(enable = "avx2,popcnt")]
pub(super) unsafe fn count_literal(h: &[u8], needle: &[u8]) -> u64 {
    let last = needle.len() - 1;
    matching_lines(h, needle.len(), |x, y| {
        let equal = |c| {
            let v = _mm256_set1_epi8(c as i8);
            join(_mm256_cmpeq_epi8(x, v), _mm256_cmpeq_epi8(y, v))
        };
        let mut hits = equal(needle[0]);
        if last != 0 {
            hits &= equal(needle[last]) >> last;
            for i in 1..last {
                if hits == 0 { break; }
                hits &= equal(needle[i]) >> i;
            }
        }
        hits
    })
}

impl AsciiRun {
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn avx2(&self, h: &[u8], start: &mut usize) -> Option<usize> {
        let lo = _mm256_set1_epi8(self.low as i8);
        let width = _mm256_set1_epi8(self.width as i8);
        while h.len() - *start >= 32 {
            let bytes = _mm256_loadu_si256(h.as_ptr().add(*start).cast());
            let offset = _mm256_sub_epi8(bytes, lo);
            let accepts = _mm256_cmpeq_epi8(offset, _mm256_min_epu8(offset, width));
            let bits = _mm256_movemask_epi8(accepts) as u32;
            let hits = consecutive(bits as u64, self.len);
            if hits != 0 { return Some(*start + hits.trailing_zeros() as usize); }
            *start += if bits == 0 { 32 } else { 33 - self.len };
        }
        None
    }

    #[target_feature(enable = "avx2,popcnt")]
    pub(super) unsafe fn count_avx2(&self, h: &[u8]) -> u64 {
        let lo = _mm256_set1_epi8(self.low as i8);
        let width = _mm256_set1_epi8(self.width as i8);
        let mask = |v| {
            let offset = _mm256_sub_epi8(v, lo);
            _mm256_cmpeq_epi8(offset, _mm256_min_epu8(offset, width))
        };
        matching_lines(h, self.len, |x, y| consecutive(join(mask(x), mask(y)), self.len))
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    pub(super) unsafe fn avx512(&self, h: &[u8], start: &mut usize) -> Option<usize> {
        let lo = _mm512_set1_epi8(self.low as i8);
        let width = _mm512_set1_epi8(self.width as i8);
        while h.len() - *start >= 64 {
            let bytes = _mm512_loadu_si512(h.as_ptr().add(*start).cast());
            let bits = _mm512_cmple_epu8_mask(_mm512_sub_epi8(bytes, lo), width);
            let hits = consecutive(bits, self.len);
            if hits != 0 { return Some(*start + hits.trailing_zeros() as usize); }
            *start += if bits == 0 { 64 } else { 65 - self.len };
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_counts_cover_dense_hits_carries_and_tails() {
        if !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("popcnt") { return; }
        for len in 1..=12 {
            let mut needle = vec![b'a'; len];
            for end in [b'a', b'b'] {
                needle[len - 1] = end;
                for i in 0..=128 {
                    let mut h = vec![b'x'; i];
                    h.extend_from_slice(&needle);
                    h.extend_from_slice(&[b'a'; 150]);
                    h.extend_from_slice(&needle);
                    h.extend_from_slice(b"\n\nx\n");
                    h.extend_from_slice(&needle);
                    h.push(b'\n');
                    h.extend_from_slice(&needle[..len - 1]);
                    assert_eq!(unsafe { count_literal(&h, &needle) }, 2, "len {len} pad {i}");
                }
            }
        }
    }

    #[test]
    fn class_counts_match_scalar_boundaries() {
        if !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("popcnt") { return; }
        let ascii = [0xa55a00bb1ca0000f & !(1 << 10), 0xff0aa55a43521789];
        let bytes: Vec<u8> = (0..4096).map(|i| if i % 13 == 0 { 10 } else { (i * 37 % 128) as u8 }).collect();
        let yes = |&b: &u8| ascii[b as usize / 64] & (1 << (b % 64)) != 0;
        for len in [0, 1, 32, 63, 64, 65, 127, 128, 129, 250, 512, 1024, 4096] {
            let data = &bytes[..len];
            let lines = data.split(|&b| b == b'\n').filter(|l| l.iter().any(yes)).count();
            assert_eq!(unsafe { count_class::<true>(ascii, data, false, &mut false) }, lines as u64);
            for previous in [false, true] {
                for runs in [false, true] {
                    let mut in_run = previous;
                    let mut n = 0u64;
                    for b in data {
                        n += u64::from(yes(b) && !(runs && in_run));
                        in_run = yes(b);
                    }
                    let mut last = previous;
                    let got = unsafe { count_class::<false>(ascii, data, runs, &mut last) };
                    assert_eq!(got, n);
                    if runs { assert_eq!(last, in_run); }
                }
            }
        }
    }

    #[test]
    fn count_runs_across_lanes_and_lines() {
        if !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("popcnt") { return; }
        for len in 1..=16 {
            let run = AsciiRun { low: b'0', width: 9, len };
            for pad in 0..=64 {
                let mut data = vec![b'!'; pad];
                data.extend_from_slice(b"1234567890123456789\n12\n3456\n\n777777777777777777777777777777777777777\n");
                data.extend_from_slice(b"3x234 456789\n1234567890123456");
                for trim in 0..=16 {
                    let h = &data[..data.len() - trim];
                    let expected = h.split(|&b| b == b'\n')
                        .filter(|line| line.windows(len).any(|w| w.iter().all(u8::is_ascii_digit))).count();
                    assert_eq!(unsafe { run.count_avx2(h) }, expected as u64, "len {len} pad {pad} trim {trim}");
                }
            }
        }
    }

    #[test]
    fn masks_and_overlapping_windows() {
        for len in 1..=16 {
            let run = AsciiRun { low: b'0', width: 9, len };
            for at in 0..=192 {
                let mut bytes = [b'!'; 208];
                bytes[at..at + len].fill(b'9');
                assert_eq!(run.find(&bytes, 0), Some(at));
                if at + len <= 64 {
                    let mask = ((1u64 << len) - 1) << at;
                    assert_eq!(consecutive(mask, len), 1u64 << at);
                }
                bytes[at] = b':';
                assert_eq!(run.find(&bytes, 0), None);
            }
        }
    }
}
