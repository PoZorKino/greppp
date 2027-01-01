use anyhow::{bail, Result};
use memmap2::Mmap;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: &[u8; 8] = b"GPPSEG02";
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

pub struct Builder {
    pub docs: Vec<Doc>,
    pub pairs: Vec<Vec<u64>>,
    pub npairs: usize,
}

impl Default for Builder {
    fn default() -> Self {
        Builder { docs: Vec::new(), pairs: (0..BUCKETS).map(|_| Vec::new()).collect(), npairs: 0 }
    }
}

impl Builder {
    pub fn add(&mut self, doc: Doc, tris: &[u32]) {
        let id = self.docs.len() as u64;
        for &t in tris {
            self.pairs[(t >> 16) as usize].push(((t as u64 & 0xFFFF) << 32) | id);
        }
        self.npairs += tris.len();
        if doc.flag == SKIPPED {
            self.pairs[(SKIP_KEY >> 16) as usize].push(((SKIP_KEY as u64 & 0xFFFF) << 32) | id);
            self.npairs += 1;
        }
        self.docs.push(doc);
    }

    #[inline]
    pub fn next_id(&self) -> u64 {
        self.docs.len() as u64
    }

    #[inline]
    pub fn push_tri(&mut self, t: u32, id: u64) {
        self.pairs[(t >> 16) as usize].push(((t as u64 & 0xFFFF) << 32) | id);
        self.npairs += 1;
    }

    pub fn mem_bytes(&self) -> usize {
        self.npairs * 16 + self.docs.len() * 96
    }

    pub fn absorb(&mut self, mut other: Builder) {
        let off = self.docs.len() as u64;
        self.npairs += other.npairs;
        self.docs.append(&mut other.docs);
        for (mine, theirs) in self.pairs.iter_mut().zip(other.pairs) {
            if mine.is_empty() && off == 0 {
                *mine = theirs;
            } else {
                mine.extend(theirs.into_iter().map(|p| p + off));
            }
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

fn encode_bucket(bucket: usize, mut v: Vec<u64>) -> Encoded {
    v.sort_unstable();
    let mut dir = Vec::new();
    let mut blob = Vec::with_capacity(v.len() + v.len() / 2);
    let mut i = 0;
    while i < v.len() {
        let key = (v[i] >> 32) as u32;
        let start_off = blob.len() as u64;
        let mut prev = 0u32;
        let mut n = 0u32;
        while i < v.len() && (v[i] >> 32) as u32 == key {
            let id = v[i] as u32;
            put_varint(&mut blob, id - prev);
            prev = id;
            n += 1;
            i += 1;
        }
        dir.push((((bucket as u32) << 16) | key, n, start_off));
    }
    Encoded { dir, blob, postings: v.len() as u64 }
}

pub fn write_builders(path: &Path, parts: &mut [Builder]) -> Result<WriteStats> {
    use rayon::prelude::*;
    let mut offs = Vec::with_capacity(parts.len());
    let mut o = 0u64;
    for p in parts.iter() {
        offs.push(o);
        o += p.docs.len() as u64;
    }
    let mut by_bucket: Vec<Vec<(Vec<u64>, u64)>> = (0..BUCKETS).map(|_| Vec::new()).collect();
    for (p, &off) in parts.iter_mut().zip(&offs) {
        for (b, v) in p.pairs.iter_mut().enumerate() {
            if !v.is_empty() {
                by_bucket[b].push((std::mem::take(v), off));
            }
        }
    }
    let encoded: Vec<Encoded> = by_bucket
        .into_par_iter()
        .enumerate()
        .map(|(b, mut lists)| {
            if lists.len() == 1 && lists[0].1 == 0 {
                let (v, _) = lists.pop().unwrap();
                return encode_bucket(b, v);
            }
            let total = lists.iter().map(|l| l.0.len()).sum();
            let mut v: Vec<u64> = Vec::with_capacity(total);
            for (l, off) in lists {
                v.extend(l.into_iter().map(|p| p + off));
            }
            encode_bucket(b, v)
        })
        .collect();
    let docs: Vec<&Doc> = parts.iter().flat_map(|p| p.docs.iter()).collect();
    write_encoded(path, &docs, encoded)
}

pub fn encode_lists(items: impl Iterator<Item = (u32, Vec<u32>)>) -> Encoded {
    let mut dir = Vec::new();
    let mut blob = Vec::new();
    let mut total = 0u64;
    for (t, ids) in items {
        if ids.is_empty() {
            continue;
        }
        let off = blob.len() as u64;
        let mut prev = 0u32;
        for &id in &ids {
            put_varint(&mut blob, id - prev);
            prev = id;
        }
        dir.push((t, ids.len() as u32, off));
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
    for c in chunks {
        f.write_all(&c.blob)?;
        for (t, n, off) in c.dir {
            has_skip_list |= t == SKIP_KEY;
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
    hdr.extend_from_slice(MAGIC);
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
        if map.len() < HEADER_LEN || &map[..8] != MAGIC {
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

    fn find(&self, tri: u32) -> Option<(usize, usize)> {
        let (mut lo, mut hi) = (0usize, self.ntri);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let at = self.dir_off + mid * DIR_LEN;
            let t = self.u32_at(at);
            if t == tri {
                return Some((self.u32_at(at + 4) as usize, self.u64_at(at + 8) as usize));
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
        self.find(tri).map(|f| f.0).unwrap_or(0)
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

    pub fn postings_at(&self, i: usize, out: &mut Vec<u32>) {
        let at = self.dir_off + i * DIR_LEN;
        let n = self.u32_at(at + 4) as usize;
        let off = self.u64_at(at + 8) as usize;
        self.decode(n, off, out);
    }

    pub fn postings(&self, tri: u32) -> Vec<u32> {
        let Some((n, off)) = self.find(tri) else { return Vec::new() };
        let mut out = Vec::with_capacity(n);
        self.decode(n, off, &mut out);
        out
    }

    pub fn skipped(&self) -> Vec<u32> {
        if let Some((n, off)) = self.find(SKIP_KEY) {
            let mut ids = Vec::with_capacity(n);
            self.decode(n, off, &mut ids);
            return ids;
        }
        // Legacy segments have no list. Read just the flags, not the paths.
        (0..self.ndocs as u32)
            .filter(|&id| self.u32_at(self.docs_off + id as usize * DOC_LEN + 24) == SKIPPED)
            .collect()
    }

    pub fn intersect_into(&self, tri: u32, acc: &mut Vec<u32>) {
        if acc.is_empty() {
            return;
        }
        let Some((n, off)) = self.find(tri) else {
            acc.clear();
            return;
        };
        let last = *acc.last().unwrap();
        let data = &self.map[self.post_off + off..];
        let mut pos = 0;
        let mut prev = 0u32;
        let mut i = 0;
        let mut w = 0;
        for _ in 0..n {
            let mut v = 0u32;
            let mut shift = 0;
            loop {
                let b = data[pos];
                pos += 1;
                v |= ((b & 0x7f) as u32) << shift;
                if b < 0x80 {
                    break;
                }
                shift += 7;
            }
            prev += v;
            if prev > last {
                break;
            }
            while i < acc.len() && acc[i] < prev {
                i += 1;
            }
            if i < acc.len() && acc[i] == prev {
                acc[w] = prev;
                w += 1;
                i += 1;
                if i == acc.len() {
                    break;
                }
            }
        }
        acc.truncate(w);
    }

    fn decode(&self, n: usize, off: usize, out: &mut Vec<u32>) {
        out.reserve(n);
        let data = &self.map[self.post_off + off..];
        let mut pos = 0;
        let mut prev = 0u32;
        for _ in 0..n {
            let mut v = 0u32;
            let mut shift = 0;
            loop {
                let b = data[pos];
                pos += 1;
                v |= ((b & 0x7f) as u32) << shift;
                if b < 0x80 {
                    break;
                }
                shift += 7;
            }
            prev += v;
            out.push(prev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_legacy_skip_lists_are_distinct() {
        let path = std::env::temp_dir().join(format!("gpp-skip-{}.gpp", std::process::id()));
        let mut b = Builder::default();
        b.add(Doc { path: "text".into(), size: 5, mtime: 0, flag: LIVE }, &[123]);
        write_builders(&path, std::slice::from_mut(&mut b)).unwrap();
        let seg = Segment::open(&path).unwrap();
        assert_eq!(seg.find(SKIP_KEY).unwrap().0, 0);
        assert!(seg.skipped().is_empty());
        assert_eq!(seg.postings(123), vec![0]);
        drop(seg);

        b.add(Doc { path: "binary".into(), size: 7, mtime: 0, flag: SKIPPED }, &[]);
        write_builders(&path, std::slice::from_mut(&mut b)).unwrap();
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
