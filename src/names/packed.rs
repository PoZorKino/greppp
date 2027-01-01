use super::{EntryRef, RelPath, CHUNK, HEADER};
use anyhow::{bail, Result};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

pub(super) const OFFSET_MASK: u64 = (1 << 48) - 1;
pub(super) const MAGIC: &[u8; 8] = b"GPPNAME3";
const DIRECTORY: u8 = 4;
const MEDIUM: u8 = 8;
const WIDE: u8 = 16;
const LONG: u8 = 32;

#[derive(Default)]
pub(super) struct Writer {
    chunks: Vec<Vec<u8>>,
    buf: Vec<u8>,
    previous: Vec<u8>,
    count: usize,
}

impl Writer {
    pub(super) fn push(&mut self, e: EntryRef) {
        let dir = e.path.dir;
        let name = e.path.name;
        let mut flags = e.kind;
        if self.previous != dir { flags |= DIRECTORY; }
        if name.len() > 255 { flags |= LONG; }
        if e.ino != 0 || e.size > u32::MAX as u64 || e.mtime as u64 > u32::MAX as u64
            || e.alloc > 512 * u16::MAX as u64 || e.alloc % 512 != 0
        {
            flags |= WIDE;
        } else if e.size > u16::MAX as u64 || e.alloc != e.size.next_multiple_of(4096) {
            flags |= MEDIUM;
        }
        let buf = &mut self.buf;
        if self.count == 0 {
            buf.reserve(CHUNK * 32);
            buf.extend_from_slice(&[0; 4]);
        }
        buf.push(flags);
        buf.push(name.len() as u8);
        if flags & DIRECTORY != 0 {
            buf.extend_from_slice(&(dir.len() as u32).to_le_bytes());
            buf.extend_from_slice(dir);
            self.previous.clear();
            self.previous.extend_from_slice(dir);
        }
        if flags & LONG != 0 { buf.extend_from_slice(&(name.len() as u32).to_le_bytes()); }
        if flags & WIDE != 0 {
            buf.extend_from_slice(&e.size.to_le_bytes());
            buf.extend_from_slice(&e.mtime.to_le_bytes());
            buf.extend_from_slice(&e.alloc.to_le_bytes());
            buf.extend_from_slice(&e.ino.to_le_bytes());
        } else {
            buf.extend_from_slice(&(e.mtime as u32).to_le_bytes());
            if flags & MEDIUM != 0 {
                buf.extend_from_slice(&(e.size as u32).to_le_bytes());
                buf.extend_from_slice(&((e.alloc / 512) as u16).to_le_bytes());
            } else {
                buf.extend_from_slice(&(e.size as u16).to_le_bytes());
            }
        }
        buf.extend_from_slice(name);
        self.count += 1;
        if self.count == CHUNK { self.flush(); }
    }

    fn flush(&mut self) {
        if self.count == 0 { return; }
        self.buf[..4].copy_from_slice(&(self.count as u32).to_le_bytes());
        self.chunks.push(std::mem::take(&mut self.buf));
        self.count = 0;
        self.previous.clear();
    }

    pub(super) fn finish(mut self) -> Vec<Vec<u8>> {
        self.flush();
        self.chunks
    }
}

pub(super) fn write(dir: &Path, gen: u64, chunks: Vec<Vec<u8>>) -> Result<usize> {
    let count: usize = chunks.iter().map(|b| u32::from_le_bytes(b[..4].try_into().unwrap()) as usize).sum();
    let mut f = BufWriter::new(File::create(dir.join("base.tmp"))?);
    f.write_all(MAGIC)?;
    f.write_all(&gen.to_le_bytes())?;
    f.write_all(&(count as u64).to_le_bytes())?;
    f.write_all(&(chunks.len() as u64).to_le_bytes())?;
    let mut offset = (HEADER + 8 * chunks.len()) as u64;
    for b in &chunks {
        if offset > OFFSET_MASK { bail!("filename cache exceeds format limits"); }
        let n = u32::from_le_bytes(b[..4].try_into().unwrap()) as u64;
        f.write_all(&(offset | n << 48).to_le_bytes())?;
        offset += b.len() as u64 - 4;
    }
    for b in chunks { f.write_all(&b[4..])?; }
    f.flush()?;
    Ok(count)
}

#[inline]
fn word(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

#[inline]
pub(super) fn next<'a>(b: &'a [u8], at: &mut usize, dir: &mut &'a [u8]) -> Option<EntryRef<'a>> {
    let mut pos = *at;
    let flags = *b.get(pos)?;
    let mut len = *b.get(pos + 1)? as usize;
    pos += 2;
    if flags & DIRECTORY != 0 {
        let n = word(b, pos)?;
        pos += 4;
        *dir = b.get(pos..pos.checked_add(n)?)?;
        if !dir.is_empty() && !dir.ends_with(b"/") { return None; }
        pos += n;
    }
    if flags & LONG != 0 {
        len = word(b, pos)?;
        pos += 4;
    }
    let (size, mtime, alloc, ino) = if flags & WIDE != 0 {
        let bytes = b.get(pos..pos + 32)?;
        let wide = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        pos += 32;
        (wide(0), wide(8) as i64, wide(16), wide(24))
    } else {
        let mtime = word(b, pos)? as i64;
        pos += 4;
        if flags & MEDIUM != 0 {
            let size = word(b, pos)? as u64;
            let blocks = u16::from_le_bytes(b.get(pos + 4..pos + 6)?.try_into().ok()?);
            pos += 6;
            (size, mtime, blocks as u64 * 512, 0)
        } else {
            let size = u16::from_le_bytes(b.get(pos..pos + 2)?.try_into().ok()?) as u64;
            pos += 2;
            (size, mtime, size.next_multiple_of(4096), 0)
        }
    };
    let name = b.get(pos..pos.checked_add(len)?)?;
    *at = pos + len;
    Some(EntryRef { kind: flags & 3, size, mtime, alloc, ino, path: RelPath { dir: *dir, name } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_widths_and_directory_transitions_roundtrip() {
        let mut writer = Writer::default();
        let long = vec![b'x'; 320];
        let entries = [
            (b"".as_slice(), b"a".as_slice(), 0, 0, 0, 0),
            (b"a/b/", b"abc", 46, 4096, 42, 0),
            (b"a/b/", b"def", 65535, 65536, i64::from(u32::MAX), 0),
            (b"a/b/", b"ghi", 65536, 0, 1700000000, 0),
            (b"c/", b"jkl", u32::MAX as u64, 1024, 1, 0),
            (b"c/", &long, u64::MAX, u64::MAX, i64::MIN, u64::MAX),
            (b"c/", b"sparse", 4096, 511, -1, 75),
            (b"", b"root", 1, 4096, 88, 0),
        ];
        let expected: Vec<_> = entries.into_iter().enumerate().map(|(i, (dir, name, size, alloc, mtime, ino))| {
            EntryRef { path: RelPath { dir, name }, size, alloc, mtime, ino, kind: (i % 3) as u8 }
        }).collect();
        for &e in &expected { writer.push(e); }
        let blocks = writer.finish();
        let mut at = 4;
        let mut dir = &[][..];
        for &e in &expected { assert_eq!(next(&blocks[0], &mut at, &mut dir), Some(e)); }
        assert_eq!(at, blocks[0].len());
        for &a in &expected {
            for &b in &expected { assert_eq!(a.path.cmp(&b.path), a.path.to_vec().cmp(&b.path.to_vec())); }
        }
    }

    #[test]
    fn each_chunk_can_be_read_on_its_own() {
        let mut writer = Writer::default();
        let entry = EntryRef { kind: 0, size: 1, alloc: 4096, ino: 0, mtime: 31, path: RelPath::split(b"parent/sub/file") };
        for _ in 0..=CHUNK { writer.push(entry); }
        let blocks = writer.finish();
        assert_eq!(blocks.len(), 2);
        let b = &blocks[1][4..];
        assert_eq!(next(b, &mut 0, &mut &[][..]), Some(entry));
        for end in 0..b.len() { assert!(next(&b[..end], &mut 0, &mut &[][..]).is_none()); }
    }
}
