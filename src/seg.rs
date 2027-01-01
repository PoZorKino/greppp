use anyhow::{bail, Result};
use memmap2::Mmap;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"GPPSEG02";
const COMPACT: &[u8; 8] = b"GPPSEG03";
const BITMAP: u32 = 1 << 31;
const PACKED: &[u8; 8] = b"GPPSEG04";
const GAMMA: u64 = 1 << 63;
const HEADER_LEN: usize = 64;
const DOC_LEN: usize = 32;
const DIR_LEN: usize = 16;

pub const LIVE: u32 = 0;
pub const DELETED: u32 = 1;
pub const SKIPPED: u32 = 2;
pub const SKIP_KEY: u32 = 0xFF_FFFF;

#[derive(Clone, Debug)]
pub struct Doc {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    pub flag: u32,
}

impl Doc {
    pub fn tombstone(path: String) -> Doc {
        Doc { path, size: 0, mtime: 0, flag: DELETED }
    }
}

pub const BUCKETS: usize = 256;

struct Page {
    base: usize,
    buckets: Vec<Vec<u32>>,
}

#[derive(Default)]
pub struct Builder {
    pub docs: Vec<Doc>,
    pages: Vec<Page>,
    npairs: usize,
}

impl Builder {
    pub fn add(&mut self, doc: Doc, tris: &[u32]) {
        if !tris.is_empty() || doc.flag == SKIPPED {
            let mut push = self.trigram_writer();
            for &t in tris { push(t); }
            if doc.flag == SKIPPED { push(SKIP_KEY); }
        }
        self.docs.push(doc);
    }

    pub fn trigram_writer(&mut self) -> impl FnMut(u32) + '_ {
        let id = self.docs.len();
        if self.pages.last().is_none_or(|p| id - p.base > u16::MAX as usize) {
            self.pages.push(Page { base: id, buckets: (0..BUCKETS).map(|_| Vec::new()).collect() });
        }
        let page = self.pages.last_mut().unwrap();
        let local = (id - page.base) as u32;
        let count = &mut self.npairs;
        move |t| {
            page.buckets[(t >> 16) as usize].push((t << 16) | local);
            *count += 1;
        }
    }

    pub fn mem_bytes(&self) -> usize {
        self.npairs * 12 + self.docs.len() * 96
    }

    pub fn absorb(&mut self, mut other: Builder) {
        let off = self.docs.len();
        self.npairs += other.npairs;
        self.docs.append(&mut other.docs);
        for mut page in other.pages {
            page.base += off;
            self.pages.push(page);
        }
    }
}

pub struct WriteStats {
    pub bytes: u64,
    pub trigrams: usize,
    pub postings: u64,
}

pub struct Encoded {
    dir: Vec<(u32, u32, u64)>,
    blob: Vec<u8>,
    postings: u64,
}

fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn pack_gaps(blob: &mut Vec<u8>, ids: impl Iterator<Item = u32>, limit: usize) -> bool {
    let start = blob.len();
    let mut previous = u32::MAX;
    let mut bits = 0u64;
    let mut used = 0;
    for id in ids {
        let gap = id.wrapping_sub(previous);
        previous = id;
        if gap == 0 || gap >= 1 << 28 {
            blob.truncate(start);
            return false;
        }
        let width = gap.ilog2();
        let code = ((((gap ^ (1 << width)) as u64) << 1) | 1) << width;
        bits |= code << used;
        used += 2 * width + 1;
        if used >= 64 {
            blob.extend_from_slice(&bits.to_le_bytes());
            if blob.len() - start >= limit {
                blob.truncate(start);
                return false;
            }
            used -= 64;
            bits = code >> (2 * width + 1 - used);
        }
    }
    blob.extend_from_slice(&bits.to_le_bytes()[..used.div_ceil(8) as usize]);
    if blob.len() - start < limit { true } else {
        blob.truncate(start);
        false
    }
}

#[derive(Clone, Copy)]
struct Encoding {
    docs: usize,
    pack: bool,
}

fn encode_ids(blob: &mut Vec<u8>, ids: impl ExactSizeIterator<Item = u32> + Clone, docs: Option<Encoding>) -> (u32, u64) {
    let count = ids.len() as u32;
    let off = blob.len() as u64;
    if let Some(Encoding { docs: n, pack }) = docs {
        let size = n.div_ceil(64) * 8;
        if pack && count >= 32 && ids.len().saturating_mul(256) >= n && ids.len() < n / 3
            && pack_gaps(blob, ids.clone(), size.min(ids.len()))
        {
            return (count, off | GAMMA);
        }
        if size < ids.len() {
            let at = blob.len();
            blob.resize(at + size, 0);
            for id in ids {
                blob[at + id as usize / 8] |= 1 << (id % 8);
            }
            return (count | BITMAP, off);
        }
    }
    let mut prev = 0;
    for id in ids {
        put_varint(blob, id - prev);
        prev = id;
    }
    (count, off)
}

type Bucket = Vec<(Vec<u32>, u32)>;

fn group_postings(bucket: usize, lists: Bucket, total: usize, docs: Option<Encoding>) -> Encoded {
    let mut offsets = vec![0u32; 1 << 16];
    let mut keys = Vec::new();
    for (pairs, _) in &lists {
        for &pair in pairs {
            let key = (pair >> 16) as usize;
            if offsets[key] == 0 { keys.push(key); }
            offsets[key] += 1;
        }
    }
    keys.sort_unstable();
    let mut end = 0;
    for &key in &keys {
        let count = offsets[key];
        offsets[key] = end;
        end += count;
    }
    let mut ids = vec![0u32; total];
    for (pairs, base) in lists {
        for pair in pairs {
            let next = &mut offsets[(pair >> 16) as usize];
            ids[*next as usize] = base + (pair & 0xffff);
            *next += 1;
        }
    }
    let mut dir = Vec::with_capacity(keys.len());
    let mut blob = Vec::with_capacity(total);
    let mut start = 0;
    for key in keys {
        let end = offsets[key] as usize;
        let (n, off) = encode_ids(&mut blob, ids[start..end].iter().copied(), docs);
        dir.push((((bucket as u32) << 16) | key as u32, n, off));
        start = end;
    }
    Encoded { dir, blob, postings: total as u64 }
}

fn encode_bucket(bucket: usize, lists: Bucket, docs: Option<Encoding>) -> Encoded {
    let total = lists.iter().map(|(v, _)| v.len()).sum();
    if (32768..=u32::MAX as usize).contains(&total) {
        return group_postings(bucket, lists, total, docs);
    }
    let mut v = Vec::with_capacity(total);
    for (pairs, base) in lists {
        v.extend(pairs.into_iter().map(|p| ((p >> 16) as u64) << 32 | (base + (p & 0xffff)) as u64));
    }
    v.sort_unstable();
    let mut dir = Vec::new();
    let mut blob = Vec::with_capacity(v.len() + v.len() / 2);
    let mut i = 0;
    while i < v.len() {
        let key = (v[i] >> 32) as u32;
        let start = i;
        while i < v.len() && (v[i] >> 32) as u32 == key { i += 1; }
        let (n, start_off) = encode_ids(&mut blob, v[start..i].iter().map(|&x| x as u32), docs);
        dir.push((((bucket as u32) << 16) | key, n, start_off));
    }
    Encoded { dir, blob, postings: v.len() as u64 }
}

pub fn write_builders(path: &Path, parts: &mut [Builder], compact: bool) -> Result<WriteStats> {
    write_part(path, parts, compact, true)
}

pub fn write_part(path: &Path, parts: &mut [Builder], compact: bool, pack: bool) -> Result<WriteStats> {
    use rayon::prelude::*;
    let mut offs = Vec::with_capacity(parts.len());
    let mut o = 0u64;
    for p in parts.iter() {
        offs.push(o);
        o += p.docs.len() as u64;
    }
    if o >= BITMAP as u64 { bail!("too many files in one index segment"); }
    let docs = compact.then_some(Encoding { docs: o as usize, pack });
    let mut by_bucket: Vec<Bucket> = (0..BUCKETS).map(|_| Vec::new()).collect();
    for (part, off) in parts.iter_mut().zip(offs) {
        for page in part.pages.drain(..) {
            let base = off as u32 + page.base as u32;
            for (b, v) in page.buckets.into_iter().enumerate() {
                if !v.is_empty() { by_bucket[b].push((v, base)); }
            }
        }
    }
    let encoded: Vec<Encoded> = by_bucket.into_par_iter().enumerate()
        .map(|(b, lists)| encode_bucket(b, lists, docs)).collect();
    let docs: Vec<&Doc> = parts.iter().flat_map(|p| p.docs.iter()).collect();
    write_encoded(path, &docs, encoded)
}

pub fn encode_lists(keys: &[u32], docs: Option<usize>, mut fill: impl FnMut(u32, &mut Vec<u32>)) -> Encoded {
    let mut dir = Vec::new();
    let mut blob = Vec::new();
    let mut total = 0u64;
    let mut ids = Vec::new();
    for &t in keys {
        ids.clear();
        fill(t, &mut ids);
        if ids.is_empty() {
            continue;
        }
        let (n, off) = encode_ids(&mut blob, ids.iter().copied(), docs.map(|docs| Encoding { docs, pack: true }));
        dir.push((t, n, off));
        total += ids.len() as u64;
    }
    Encoded { dir, blob, postings: total }
}

pub fn write_encoded(path: &Path, docs: &[&Doc], chunks: impl IntoIterator<Item = Encoded>) -> Result<WriteStats> {
    let mut doc_tab = Vec::with_capacity(docs.len() * DOC_LEN);
    let mut strs = Vec::new();
    for d in docs {
        doc_tab.extend_from_slice(&(strs.len() as u64).to_le_bytes());
        doc_tab.extend_from_slice(&d.size.to_le_bytes());
        doc_tab.extend_from_slice(&d.mtime.to_le_bytes());
        doc_tab.extend_from_slice(&d.flag.to_le_bytes());
        doc_tab.extend_from_slice(&0u32.to_le_bytes());
        strs.extend_from_slice(&(d.path.len() as u32).to_le_bytes());
        strs.extend_from_slice(d.path.as_bytes());
    }

    let tmp = path.with_extension("tmp");
    let mut f = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
    f.write_all(&[0u8; HEADER_LEN])?;
    f.write_all(&doc_tab)?;
    f.write_all(&strs)?;
    let docs_off = HEADER_LEN as u64;
    let strs_off = docs_off + doc_tab.len() as u64;
    let post_off = strs_off + strs.len() as u64;

    let mut dir = Vec::new();
    let mut pos = 0u64;
    let mut total = 0u64;
    let mut has_skip_list = false;
    let mut compact = false;
    let mut packed = false;
    for c in chunks {
        f.write_all(&c.blob)?;
        for (t, n, off) in c.dir {
            has_skip_list |= t == SKIP_KEY;
            compact |= n & BITMAP != 0;
            packed |= off & GAMMA != 0;
            dir.extend_from_slice(&t.to_le_bytes());
            dir.extend_from_slice(&n.to_le_bytes());
            dir.extend_from_slice(&(pos + off).to_le_bytes());
        }
        pos += c.blob.len() as u64;
        total += c.postings;
    }
    // SKIP_KEY sorts last. An explicit empty list distinguishes an all-text
    // segment from older GPPSEG02 writers that didn't index skipped documents.
    if !has_skip_list {
        dir.extend_from_slice(&SKIP_KEY.to_le_bytes());
        dir.extend_from_slice(&0u32.to_le_bytes());
        dir.extend_from_slice(&pos.to_le_bytes());
    }
    let dir_off = post_off + pos;
    f.write_all(&dir)?;
    let end = dir_off + dir.len() as u64;

    let mut file = f.into_inner()?;
    file.seek(SeekFrom::Start(0))?;
    let mut hdr = Vec::with_capacity(HEADER_LEN);
    hdr.extend_from_slice(if packed { PACKED } else if compact { COMPACT } else { MAGIC });
    for v in [docs.len() as u64, (dir.len() / DIR_LEN) as u64, docs_off, strs_off, post_off, dir_off, end] {
        hdr.extend_from_slice(&v.to_le_bytes());
    }
    file.write_all(&hdr)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(WriteStats { bytes: end, trigrams: dir.len() / DIR_LEN, postings: total })
}

pub struct DocRef<'a> {
    pub path: &'a str,
    pub size: u64,
    pub mtime: i64,
    pub flag: u32,
}

pub struct Segment {
    map: Mmap,
    pub ndocs: usize,
    pub ntri: usize,
    docs_off: usize,
    strs_off: usize,
    post_off: usize,
    dir_off: usize,
}

impl Segment {
    pub fn open(path: &Path) -> Result<Segment> {
        let f = File::open(path)?;
        let map = unsafe { Mmap::map(&f)? };
        if map.len() < HEADER_LEN || (&map[..8] != MAGIC && &map[..8] != COMPACT && &map[..8] != PACKED) {
            bail!("{} is not a gpp segment", path.display());
        }
        let h = |i: usize| u64::from_le_bytes(map[8 + i * 8..16 + i * 8].try_into().unwrap()) as usize;
        if h(6) != map.len() {
            bail!("{} is truncated", path.display());
        }
        Ok(Segment { ndocs: h(0), ntri: h(1), docs_off: h(2), strs_off: h(3), post_off: h(4), dir_off: h(5), map })
    }

    fn u32_at(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.map[off..off + 4].try_into().unwrap())
    }

    fn u64_at(&self, off: usize) -> u64 {
        u64::from_le_bytes(self.map[off..off + 8].try_into().unwrap())
    }

    pub fn doc(&self, id: u32) -> DocRef<'_> {
        let at = self.docs_off + id as usize * DOC_LEN;
        let off = self.strs_off + self.u64_at(at) as usize;
        let len = self.u32_at(off) as usize;
        DocRef {
            path: std::str::from_utf8(&self.map[off + 4..off + 4 + len]).unwrap_or(""),
            size: self.u64_at(at + 8),
            mtime: self.u64_at(at + 16) as i64,
            flag: self.u32_at(at + 24),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn trigram_at(&self, i: usize) -> u32 {
        self.u32_at(self.dir_off + i * DIR_LEN)
    }

    fn find(&self, tri: u32) -> Option<(usize, u64)> {
        let (mut lo, mut hi) = (0usize, self.ntri);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let at = self.dir_off + mid * DIR_LEN;
            let t = self.u32_at(at);
            if t == tri {
                return Some((self.u32_at(at + 4) as usize, self.u64_at(at + 8)));
            }
            if t < tri {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    pub fn count(&self, tri: u32) -> usize {
        self.find(tri).map(|f| f.0 & !(BITMAP as usize)).unwrap_or(0)
    }

    pub fn lower_bound(&self, tri: u32) -> usize {
        let (mut lo, mut hi) = (0usize, self.ntri);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.trigram_at(mid) < tri {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    pub fn postings_at(&self, i: usize, base: u32, out: &mut Vec<u32>) {
        let at = self.dir_off + i * DIR_LEN;
        let n = self.u32_at(at + 4) as usize;
        let off = self.u64_at(at + 8);
        self.decode(n, off, base, out);
    }

    pub fn postings(&self, tri: u32) -> Vec<u32> {
        let Some((n, off)) = self.find(tri) else { return Vec::new() };
        let mut out = Vec::with_capacity(n & !(BITMAP as usize));
        self.decode(n, off, 0, &mut out);
        out
    }

    pub fn skipped(&self) -> Vec<u32> {
        if let Some((n, off)) = self.find(SKIP_KEY) {
            let mut ids = Vec::with_capacity(n & !(BITMAP as usize));
            self.decode(n, off, 0, &mut ids);
            return ids;
        }
        // Legacy segments have no list. Read just the flags, not the paths.
        (0..self.ndocs as u32)
            .filter(|&id| self.u32_at(self.docs_off + id as usize * DOC_LEN + 24) == SKIPPED)
            .collect()
    }

    fn bitmap(&self, off: u64) -> &[u8] {
        let start = self.post_off + off as usize;
        &self.map[start..start + self.ndocs.div_ceil(64) * 8]
    }

    pub fn union_into(&self, tri: u32, bits: &mut [u64]) {
        let Some((n, off)) = self.find(tri) else { return };
        if n & BITMAP as usize != 0 {
            for (dst, word) in bits.iter_mut().zip(self.bitmap(off).chunks_exact(8)) {
                *dst |= u64::from_le_bytes(word.try_into().unwrap());
            }
        } else {
            for id in self.deltas(n, off) {
                bits[id as usize / 64] |= 1 << (id % 64);
            }
        }
    }

    pub fn intersect_into(&self, tri: u32, acc: &mut Vec<u32>) {
        if acc.is_empty() { return; }
        let Some((n, off)) = self.find(tri) else {
            acc.clear();
            return;
        };
        if n & BITMAP as usize != 0 {
            let bits = self.bitmap(off);
            acc.retain(|&id| bits[id as usize / 8] & (1 << (id % 8)) != 0);
            return;
        }
        let mut i = 0;
        let mut w = 0;
        for id in self.deltas(n, off) {
            while i < acc.len() && acc[i] < id { i += 1; }
            if i == acc.len() { break; }
            if acc[i] == id {
                acc[w] = id;
                w += 1;
                i += 1;
                if i == acc.len() { break; }
            }
        }
        acc.truncate(w);
    }

    fn deltas(&self, n: usize, off: u64) -> impl Iterator<Item = u32> + '_ {
        let data = &self.map[self.post_off + (off & !GAMMA) as usize..];
        let mut pos = 0;
        let mut prev = 0u32;
        (0..n).map(move |i| {
            if off & GAMMA != 0 {
                let byte = pos / 8;
                let word = u64::from_le_bytes(data[byte..byte + 8].try_into().unwrap()) >> (pos % 8);
                let width = word.trailing_zeros();
                let high = 1u32 << width;
                let value = high | ((word >> (width + 1)) as u32 & (high - 1));
                pos += (2 * width + 1) as usize;
                prev += value - u32::from(i == 0);
                return prev;
            }
            let mut v = 0u32;
            let mut shift = 0;
            loop {
                let b = data[pos];
                pos += 1;
                v |= ((b & 0x7f) as u32) << shift;
                if b < 0x80 { break; }
                shift += 7;
            }
            prev += v;
            prev
        })
    }

    fn decode(&self, n: usize, off: u64, base: u32, out: &mut Vec<u32>) {
        if n & BITMAP as usize == 0 {
            out.extend(self.deltas(n, off).map(|id| base + id));
            return;
        }
        out.reserve(n & !(BITMAP as usize));
        for (i, bytes) in self.bitmap(off).chunks_exact(8).enumerate() {
            let mut word = u64::from_le_bytes(bytes.try_into().unwrap());
            while word != 0 {
                out.push(base + i as u32 * 64 + word.trailing_zeros());
                word &= word - 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_gaps_cover_cross_word_reads_and_merges() {
        let path = std::env::temp_dir().join(format!("gpp-gaps-{}.gpp", std::process::id()));
        let mut builder = Builder::default();
        let mut expected = Vec::new();
        for id in 0..8193u32 {
            let mut keys = vec![3];
            if id % 128 < 7 || id == 8192 {
                expected.push(id);
                keys.push(17);
            }
            if id % 64 == 0 { keys.push(42); }
            builder.add(Doc { path: id.to_string(), size: 0, flag: LIVE, mtime: 0 }, &keys);
        }
        write_builders(&path, &mut [builder], true).unwrap();
        let seg = Segment::open(&path).unwrap();
        assert_eq!(&seg.map[..8], PACKED);
        assert_ne!(seg.find(17).unwrap().1 & GAMMA, 0);
        assert_eq!(seg.count(17), expected.len());
        assert_eq!(seg.postings(17), expected);
        let mut shifted = Vec::new();
        seg.postings_at(seg.lower_bound(17), 37, &mut shifted);
        assert!(shifted.iter().zip(&expected).all(|(a, b)| a == &(b + 37)));
        let mut acc = seg.postings(42);
        seg.intersect_into(17, &mut acc);
        assert_eq!(acc, (0..8193).step_by(128).collect::<Vec<_>>());
        let mut bits = vec![0; seg.ndocs.div_ceil(64)];
        seg.union_into(17, &mut bits);
        assert_eq!(bits.iter().map(|b| b.count_ones() as usize).sum::<usize>(), expected.len());
        drop(seg);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn large_or_irregular_gaps_fall_back_without_partial_data() {
        for ids in [vec![1, 1, 2], vec![1, 1 << 29], vec![256, 512, 1024, 2048]] {
            let mut buf = vec![11, 22];
            assert!(!pack_gaps(&mut buf, ids.into_iter(), 4));
            assert_eq!(buf, [11, 22]);
        }
    }

    #[test]
    fn builders_rebase_pages_past_u16() {
        let path = std::env::temp_dir().join(format!("gpp-pages-{}.gpp", std::process::id()));
        for compact in [false, true] {
            let mut a = Builder::default();
            let mut b = Builder::default();
            let mut c = Builder::default();
            let doc = || Doc { path: String::new(), size: 3, mtime: 0, flag: LIVE };
            for id in 0..65539 {
                a.add(doc(), if id % 65535 == 0 || id == 65536 { &[0xff0011, 42] } else { &[42] });
            }
            b.add(doc(), &[0xff0011, 42]);
            a.absorb(b);
            a.add(doc(), &[42]);
            c.add(doc(), &[0xff0011, 42]);
            write_builders(&path, &mut [a, c], compact).unwrap();
            let seg = Segment::open(&path).unwrap();
            assert_eq!(seg.postings(0xff0011), [0, 65535, 65536, 65539, 65541]);
            assert_eq!(seg.postings(42), (0..65542).collect::<Vec<_>>());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn grouped_postings_preserve_order_and_offsets() {
        let mut pairs = Vec::new();
        let mut expected = std::collections::BTreeMap::new();
        for id in 0..4097u32 {
            for k in 0..19 {
                let key = if k == 0 { 65535 } else { ((id * 37 + k * 13) % 2047) as u64 };
                pairs.push(((key as u32) << 16) | id);
                expected.entry(0x420000 | key as u32).or_insert_with(Vec::new).push(id);
            }
        }
        for compact in [None, Some(4097)] {
            let got = encode_bucket(0x42, vec![(pairs.clone(), 0)], compact.map(|docs| Encoding { docs, pack: true }));
            let keys = expected.keys().copied().collect::<Vec<_>>();
            let want = encode_lists(&keys, compact, |k, ids| ids.extend_from_slice(&expected[&k]));
            assert_eq!(got.dir, want.dir);
            assert_eq!(got.blob, want.blob);
            assert_eq!(got.postings, want.postings);
        }
    }

    #[test]
    fn mixed_dense_and_sparse_lists() {
        let dir = std::env::temp_dir().join(format!("gpp-bitmap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut parts = [Builder::default(), Builder::default()];
        for id in 0..513 {
            let mut keys = vec![100];
            if id % 2 == 0 { keys.push(200); }
            if id % 191 == 0 { keys.push(300); }
            let doc = Doc { path: id.to_string(), size: 1, mtime: 0, flag: LIVE };
            parts[usize::from(id >= 253)].add(doc, &keys);
        }
        let path = dir.join("test.gpp");
        write_builders(&path, &mut parts, true).unwrap();
        let seg = Segment::open(&path).unwrap();
        assert_eq!(&seg.map[..8], COMPACT);
        assert_eq!(seg.count(100), 513);
        assert_eq!(seg.count(200), 257);
        assert_eq!(seg.postings(200), (0..513).step_by(2).collect::<Vec<_>>());
        assert_eq!(seg.postings(300), [0, 191, 382]);
        let mut acc = seg.postings(100);
        seg.intersect_into(200, &mut acc);
        seg.intersect_into(300, &mut acc);
        assert_eq!(acc, [0, 382]);
        let mut bits = vec![0; 9];
        seg.union_into(200, &mut bits);
        seg.union_into(300, &mut bits);
        for id in 0..576 {
            assert_eq!(bits[id / 64] & (1 << (id % 64)) != 0, id < 513 && (id % 2 == 0 || id % 191 == 0));
        }
        drop(seg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn empty_and_legacy_skip_lists_are_distinct() {
        let path = std::env::temp_dir().join(format!("gpp-skip-{}.gpp", std::process::id()));
        let mut b = Builder::default();
        b.add(Doc { path: "text".into(), size: 5, mtime: 0, flag: LIVE }, &[123]);
        write_builders(&path, std::slice::from_mut(&mut b), false).unwrap();
        let seg = Segment::open(&path).unwrap();
        assert_eq!(seg.find(SKIP_KEY).unwrap().0, 0);
        assert!(seg.skipped().is_empty());
        assert_eq!(seg.postings(123), vec![0]);
        drop(seg);

        b.add(Doc { path: "binary".into(), size: 7, mtime: 0, flag: SKIPPED }, &[]);
        write_builders(&path, std::slice::from_mut(&mut b), false).unwrap();
        let mut seg = Segment::open(&path).unwrap();
        assert_eq!(seg.skipped(), vec![1]);
        // Hide the final directory entry to simulate a pre-skip-list index.
        seg.ntri -= 1;
        assert!(seg.find(SKIP_KEY).is_none());
        assert_eq!(seg.skipped(), vec![1]);
        drop(seg);
        std::fs::remove_file(path).unwrap();
    }
}
