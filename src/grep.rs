use crate::engine::{Regex, SearchMode};
use std::io::Read;
use std::path::Path;

mod stream;
pub use stream::stream;

#[derive(Clone, Default)]
pub struct Opts {
    pub text: bool,
    pub encoding: Option<&'static encoding_rs::Encoding>,
    pub pre: Option<String>,
    pub quiet: bool,
    pub replace: Option<Vec<u8>>,
    pub color: bool,
    pub heading: bool,
    pub line_number: bool,
    pub files_only: bool,
    pub count: bool,
    pub json: bool,
    pub only_matching: bool,
    pub invert: bool,
    pub multiline: bool,
    pub before: usize,
    pub after: usize,
    pub max_count: Option<u64>,
}

const PATH: &str = "\x1b[0m\x1b[35m";
const LINE: &str = "\x1b[0m\x1b[32m";
const HIT: &str = "\x1b[0m\x1b[1m\x1b[31m";
const RESET: &str = "\x1b[0m";
const CHUNK: usize = 64 * 1024;

pub enum Data<'a> {
    Buffered(&'a [u8]),
    Owned(Vec<u8>),
    Mapped(memmap2::Mmap),
}

impl std::ops::Deref for Data<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Data::Buffered(b) => b,
            Data::Owned(v) => v,
            Data::Mapped(m) => m,
        }
    }
}

pub enum FileSize<'a> {
    Unknown,
    Indexed(u64),
    Limit(u64, Option<&'a memchr::memmem::Finder<'static>>),
}

fn contains_literal(mut reader: impl Read, buf: &mut [u8], finder: &memchr::memmem::Finder<'_>) -> std::io::Result<bool> {
    let keep = finder.needle().len() - 1;
    let mut used = buf.len();
    loop {
        if finder.find(&buf[..used]).is_some() { return Ok(true); }
        buf.copy_within(used - keep..used, 0);
        match reader.read(&mut buf[keep..]) {
            Ok(0) => return Ok(false),
            Ok(n) => used = keep + n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => used = keep,
            Err(e) => return Err(e),
        }
    }
}

pub fn load<'a>(o: &Opts, path: &Path, size: FileSize<'_>, scratch: &'a mut Vec<u8>) -> Option<Data<'a>> {
    let raw = if let Some(cmd) = &o.pre {
        if let FileSize::Limit(max, _) = size {
            if path.metadata().ok()?.len() > max { return None; }
        }
        Data::Owned(std::process::Command::new(cmd).arg(path).stdin(std::process::Stdio::null()).output().ok()?.stdout)
    } else {
        let mut f = std::fs::File::open(path).ok()?;
        let len = match size {
            FileSize::Limit(max, filter) => {
                scratch.resize(BLOCK, 0);
                let mut used = 0;
                while used < BLOCK {
                    match f.read(&mut scratch[used..]) {
                        Ok(0) => return Some(transcode(o, Data::Buffered(&scratch[..used]))),
                        Ok(n) => used += n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return None,
                    }
                    if used as u64 > max { return None; }
                }
                let raw = o.encoding.is_none() && !scratch.starts_with(&[0xff, 0xfe]) && !scratch.starts_with(&[0xfe, 0xff]);
                if !o.text && raw && memchr::memchr(0, &scratch[..CHUNK]).is_some() {
                    return None;
                }
                let n = f.metadata().ok()?.len();
                if n > max { return None; }
                if let Some(finder) = filter.filter(|_| raw && n >= 1 << 20) {
                    if !contains_literal((&f).take(max - BLOCK as u64), scratch, finder).ok()? { return None; }
                }
                n
            }
            FileSize::Indexed(n) if n < 1 << 20 => n,
            _ => f.metadata().ok()?.len(),
        };
        if len >= 1 << 20 {
            let m = unsafe { memmap2::Mmap::map(&f).ok()? };
            #[cfg(unix)]
            let _ = m.advise(memmap2::Advice::Sequential);
            Data::Mapped(m)
        } else {
            if !matches!(size, FileSize::Limit(..)) { scratch.clear(); }
            scratch.reserve((len as usize + 1).saturating_sub(scratch.len()));
            (&f).take(u64::MAX).read_to_end(scratch).ok()?;
            Data::Buffered(scratch)
        }
    };
    Some(transcode(o, raw))
}

fn transcode<'a>(o: &Opts, raw: Data<'a>) -> Data<'a> {
    if let Some(enc) = o.encoding {
        let (text, _, _) = enc.decode(&raw);
        return Data::Owned(text.into_owned().into_bytes());
    }
    if raw.starts_with(&[0xFF, 0xFE]) || raw.starts_with(&[0xFE, 0xFF]) {
        let enc = if raw[0] == 0xFF { encoding_rs::UTF_16LE } else { encoding_rs::UTF_16BE };
        let (text, _) = enc.decode_with_bom_removal(&raw);
        return Data::Owned(text.into_owned().into_bytes());
    }
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Data::Owned(raw[3..].to_vec());
    }
    raw
}

fn binary_cut(o: &Opts, d: &[u8]) -> usize {
    if o.text || d.len() <= CHUNK {
        return d.len();
    }
    match memchr::memchr(0, &d[CHUNK..]).map(|i| i + CHUNK) {
        Some(z) => memchr::memrchr(b'\n', &d[..z - z % CHUNK]).map(|i| i + 1).unwrap_or(0),
        None => d.len(),
    }
}

struct Hit {
    start: usize,
    end: usize,
}

fn next_char(h: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < h.len() && h[j] & 0xC0 == 0x80 {
        j += 1;
    }
    j
}

fn line_end(d: &[u8], at: usize) -> usize {
    memchr::memchr(b'\n', &d[at..]).map(|i| at + i).unwrap_or(d.len())
}

fn line_start(d: &[u8], at: usize) -> usize {
    memchr::memrchr(b'\n', &d[..at]).map(|i| i + 1).unwrap_or(0)
}

fn matched_lines(o: &Opts, re: &Regex, d: &[u8], scan: Option<crate::engine::LineScan>, first: Option<usize>) -> Vec<Hit> {
    let mut out = Vec::new();
    let limit = o.max_count.unwrap_or(u64::MAX);
    if limit == 0 {
        return out;
    }
    if o.multiline {
        let limit = if o.invert { u64::MAX } else { limit };
        let mut pos = 0;
        let mut nmatch = 0u64;
        let absolute = re.prog.starts_at_text() || o.invert && re.prog.has_text_start();
        while pos <= d.len() {
            let next = if absolute {
                re.find_at(&d[pos..], 0).map(|(s, e)| (s + pos, e + pos))
            } else {
                re.find_at(d, pos)
            };
            let Some((s, e)) = next else { break };
            if s == d.len() && (d.is_empty() || d.ends_with(b"\n")) {
                break;
            }
            let last = if e > s { e - 1 } else { s };
            let previous = out.last().map(|h: &Hit| h.end);
            let le = previous.filter(|&end| last <= end).unwrap_or_else(|| line_end(d, last));
            let ls = if previous.is_some_and(|end| s <= end + 1) { s } else { line_start(d, s) };
            match out.last_mut() {
                Some(Hit { end, .. }) if ls <= *end + 1 => *end = le,
                _ => out.push(Hit { start: ls, end: le }),
            }
            nmatch += 1;
            if nmatch >= limit {
                break;
            }
            pos = if o.invert && absolute {
                le + 1
            } else if e > s {
                e
            } else if absolute {
                e + 1
            } else {
                next_char(d, e)
            };
        }
        let limit = o.max_count.unwrap_or(u64::MAX);
        if o.invert {
            let mut inv = Vec::new();
            let mut at = 0;
            let mut k = 0;
            while at < d.len() {
                let le = line_end(d, at);
                while k < out.len() && out[k].end < at {
                    k += 1;
                }
                let covered = k < out.len() && out[k].start <= at;
                if !covered {
                    inv.push(Hit { start: at, end: le });
                    if inv.len() as u64 >= limit {
                        break;
                    }
                }
                at = le + 1;
            }
            return inv;
        }
        return out;
    }
    visit_lines(o, re, d, scan, first, |hit| out.push(hit));
    out
}

fn count_lines_in(s: &[u8]) -> u64 {
    if s.is_empty() {
        return 0;
    }
    memchr::memchr_iter(b'\n', s).count() as u64 + usize::from(*s.last().unwrap() != b'\n') as u64
}

fn emit_all_lines(d: &[u8], mut at: usize, end: usize, count: &mut u64, limit: u64, emit: &mut impl FnMut(Hit)) -> bool {
    while at < end {
        let le = match memchr::memchr(b'\n', &d[at..end]) {
            Some(i) => at + i,
            None => end,
        };
        emit(Hit { start: at, end: le });
        *count += 1;
        if *count >= limit {
            return true;
        }
        at = le + 1;
    }
    false
}

fn visit_lines(
    o: &Opts, re: &Regex, d: &[u8], mut scan: Option<crate::engine::LineScan>,
    first: Option<usize>, mut emit: impl FnMut(Hit),
) -> u64 {
    let limit = o.max_count.unwrap_or(u64::MAX);
    if limit == 0 { return 0; }
    let mut count = 0;
    if let Some(scan) = scan.as_mut() {
        if o.invert {
            let mut at = 0;
            let mut candidate = first;
            while let Some(i) = candidate.filter(|&i| i < d.len()) {
                let ls = line_start(d, i);
                let le = line_end(d, i);
                if emit_all_lines(d, at, ls, &mut count, limit, &mut emit) {
                    return count;
                }
                if !scan.matches_candidate(&d[ls..le]) {
                    emit(Hit { start: ls, end: le });
                    count += 1;
                    if count >= limit {
                        return count;
                    }
                }
                at = (le + 1).min(d.len());
                candidate = scan.next_at(d, le + 1);
            }
            emit_all_lines(d, at, d.len(), &mut count, limit, &mut emit);
            return count;
        }
        let mut candidate = first;
        while let Some(i) = candidate.filter(|&i| i < d.len()) {
            let ls = line_start(d, i);
            let le = line_end(d, i);
            if scan.matches_candidate(&d[ls..le]) {
                emit(Hit { start: ls, end: le });
                count += 1;
                if count >= limit {
                    break;
                }
            }
            candidate = scan.next_at(d, le + 1);
        }
        return count;
    }
    let mut at = 0;
    while at < d.len() {
        let le = line_end(d, at);
        let line = &d[at..le];
        let hit = if re.has_literal() && re.find_literal(line, 0) == Some(usize::MAX) {
            false
        } else {
            re.is_match(line)
        };
        if hit != o.invert {
            emit(Hit { start: at, end: le });
            count += 1;
            if count >= limit {
                break;
            }
        }
        at = le + 1;
    }
    count
}

pub fn matching_lines(re: &Regex, data: &[u8], mut emit: impl FnMut(usize, usize)) {
    let mut scan = re.line_scan(data);
    let first = scan.as_mut().and_then(|s| s.next_at(data, 0));
    visit_lines(&Opts::default(), re, data, scan, first, |h| emit(h.start, h.end));
}

fn count_block(o: &Opts, re: &Regex, data: &[u8]) -> Option<u64> {
    if !o.text && memchr::memchr(0, data).is_some() { return None; }
    if o.max_count.is_none() {
        if let Some((lines, _)) = re.fast_counts(data, o.invert) {
            return Some(lines);
        }
    }
    #[cfg(target_arch = "x86_64")]
    if !o.invert && o.max_count.is_none() && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("popcnt") {
        if let Some(lit) = re.required_bytes() {
            if let Some(n) = unsafe { literal_lines::<false>(re, data, lit, true, |_, _, _| {}) } {
                return Some(n);
            }
        }
    }
    let mut scan = re.line_scan(data);
    if o.invert && o.max_count.is_none() {
        if let Some(scan) = scan.as_mut() {
            let mut count = 0u64;
            let mut at = 0usize;
            let mut candidate = scan.next_at(data, 0);
            while let Some(i) = candidate.filter(|&i| i < data.len()) {
                let ls = line_start(data, i);
                let le = line_end(data, i);
                count += count_lines_in(&data[at..ls]);
                if !scan.matches_candidate(&data[ls..le]) {
                    count += 1;
                }
                at = (le + 1).min(data.len());
                candidate = scan.next_at(data, le + 1);
            }
            count += count_lines_in(&data[at..]);
            return Some(count);
        }
    }
    let first = scan.as_mut().and_then(|s| s.next_at(data, 0));
    Some(visit_lines(o, re, data, scan, first, |_| {}))
}

const BLOCK: usize = 256 * 1024;

fn count_large(o: &Opts, re: &Regex, data: &[u8]) -> Option<u64> {
    use rayon::prelude::*;

    let blocks = data.len().div_ceil(BLOCK);
    let count = |index| {
        let Some((start, end)) = block_range(data, index) else { return Some(0) };
        count_block(o, re, &data[start..end])
    };
    if crate::scan::threads() == 1 {
        (0..blocks).map(count).sum()
    } else {
        (0..blocks).into_par_iter().map(count).sum()
    }
}

#[inline]
fn push_u64(out: &mut Vec<u8>, mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

fn json_escape(out: &mut Vec<u8>, b: &[u8]) {
    for ch in String::from_utf8_lossy(b).chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes()),
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
}

fn json_str(out: &mut Vec<u8>, b: &[u8]) {
    out.push(b'"');
    json_escape(out, b);
    out.push(b'"');
}

struct Printer<'a> {
    o: &'a Opts,
    re: &'a Regex,
    path: Option<&'a [u8]>,
    out: Vec<u8>,
    header_done: bool,
}

impl Printer<'_> {
    fn header(&mut self) {
        if self.header_done {
            return;
        }
        self.header_done = true;
        if self.o.heading {
            if let Some(p) = self.path {
                if self.o.color {
                    self.out.extend_from_slice(PATH.as_bytes());
                }
                self.out.extend_from_slice(p);
                if self.o.color {
                    self.out.extend_from_slice(RESET.as_bytes());
                }
                self.out.push(b'\n');
            }
        }
    }

    fn prefix(&mut self, lineno: u64, sep: u8) {
        if !self.o.heading {
            if let Some(p) = self.path {
                if self.o.color {
                    self.out.extend_from_slice(PATH.as_bytes());
                }
                self.out.extend_from_slice(p);
                if self.o.color {
                    self.out.extend_from_slice(RESET.as_bytes());
                }
                self.out.push(sep);
            }
        }
        if self.o.line_number {
            if self.o.color {
                self.out.extend_from_slice(LINE.as_bytes());
            }
            push_u64(&mut self.out, lineno);
            if self.o.color {
                self.out.extend_from_slice(RESET.as_bytes());
            }
            self.out.push(sep);
        }
    }

    fn spans(&mut self, line: &[u8], terminated: bool, mut emit: impl FnMut(&mut Self, usize, usize, &[Option<usize>])) {
        if self.o.invert { return; }
        let mut pos = 0;
        let mut last_end: Option<usize> = None;
        let mut span = [None; 2];
        let mut groups;
        let caps = if self.o.replace.is_some() {
            groups = vec![None; self.re.slots()];
            &mut groups[..]
        } else {
            &mut span[..]
        };
        let limit = line.len() + usize::from(terminated);
        while pos < limit {
            for c in caps.iter_mut() {
                *c = None;
            }
            let found = if pos < line.len() && line[pos] & 0xc0 == 0x80 {
                self.re.captures_at_any(line, pos, caps)
            } else {
                self.re.captures_at(line, pos, caps)
            };
            if !found {
                break;
            }
            let (s, e) = (caps[0].unwrap(), caps[1].unwrap());
            if s >= limit { break; }
            pos = if e > s { e } else { e + 1 };
            if s == e && last_end == Some(s) {
                continue;
            }
            emit(self, s, e, caps);
            last_end = Some(e);
        }
    }

    fn piece(&mut self, line: &[u8], s: usize, e: usize, caps: &[Option<usize>]) {
        if s == e && self.o.replace.is_none() { return; }
        if self.o.color {
            self.out.extend_from_slice(HIT.as_bytes());
        }
        match &self.o.replace {
            Some(r) => self.re.interpolate(caps, line, r, &mut self.out),
            None => self.out.extend_from_slice(&line[s..e]),
        }
        if self.o.color {
            self.out.extend_from_slice(RESET.as_bytes());
        }
    }

    fn piece_raw(&self, hay: &[u8], s: usize, e: usize, caps: &[Option<usize>]) -> Vec<u8> {
        match &self.o.replace {
            Some(r) => {
                let mut buf = Vec::new();
                self.re.interpolate(caps, hay, r, &mut buf);
                buf
            }
            None => hay[s..e].to_vec(),
        }
    }

    fn render_region(&mut self, d: &[u8], start: usize, end: usize, continued: bool) -> (Vec<(u64, Vec<u8>)>, bool) {
        let mut rows: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut caps = vec![None; self.re.slots()];
        let mut text = Vec::new();
        let mut shown = start;
        let mut counted_to = start;
        let mut first = 0u64;
        let mut pos = start;
        let mut last_end = continued.then_some(start);
        let split = |buf: &[u8], first: u64, rows: &mut Vec<(u64, Vec<u8>)>| {
            let lines = buf.strip_suffix(b"\n").unwrap_or(buf);
            for (k, l) in lines.split(|&b| b == b'\n').enumerate() {
                rows.push((first + k as u64, l.to_vec()));
            }
        };
        let slice = &d[..(end + 1).min(d.len())];
        while pos <= end {
            for c in caps.iter_mut() {
                *c = None;
            }
            if !self.re.captures_at(d, pos, &mut caps) {
                break;
            }
            let (s, e) = (caps[0].unwrap(), caps[1].unwrap());
            if s > end || s == d.len() || e > slice.len() {
                break;
            }
            if s == e && last_end == Some(s) {
                pos = next_char(slice, s);
                continue;
            }
            let raw = self.piece_raw(d, s, e, &caps);
            if self.o.only_matching {
                first += memchr::memchr_iter(b'\n', &d[counted_to..s]).count() as u64;
                counted_to = s;
                for (k, part) in raw.split(|&b| b == b'\n').enumerate() {
                    if !part.is_empty() {
                        let mut row = Vec::with_capacity(part.len() + 16);
                        if self.o.color {
                            row.extend_from_slice(HIT.as_bytes());
                            row.extend_from_slice(part);
                            row.extend_from_slice(RESET.as_bytes());
                        } else {
                            row.extend_from_slice(part);
                        }
                        rows.push((first + k as u64, row));
                    }
                }
            } else {
                text.extend_from_slice(&d[shown..s]);
                if self.o.color {
                    for (k, part) in raw.split(|&b| b == b'\n').enumerate() {
                        if k > 0 {
                            text.push(b'\n');
                        }
                        if !part.is_empty() {
                            text.extend_from_slice(HIT.as_bytes());
                            text.extend_from_slice(part);
                            text.extend_from_slice(RESET.as_bytes());
                        }
                    }
                } else {
                    text.extend_from_slice(&raw);
                }
                shown = e;
            }
            last_end = Some(e);
            pos = if e > s { e } else { next_char(slice, e) };
        }
        if self.o.only_matching && last_end.is_none() && end == d.len() && self.re.find_at(d, end).is_some() {
            split(&d[start..end], 0, &mut rows);
        } else if !self.o.only_matching {
            text.extend_from_slice(&slice[shown..]);
            split(&text, 0, &mut rows);
        }
        let open = !self.o.only_matching && !text.ends_with(b"\n");
        (rows, open)
    }

    fn json_region(&mut self, d: &[u8], start: usize, end: usize, lineno: u64, offset: u64, continued: bool) -> usize {
        let slice_end = if end < d.len() && d[end] == b'\n' { end + 1 } else { end.min(d.len()) };
        let region = &d[start..slice_end];
        let mut caps = vec![None; self.re.slots()];
        let mut matches = Vec::new();
        let mut pos = start;
        let mut last_end = continued.then_some(start);
        while pos <= end {
            for c in caps.iter_mut() {
                *c = None;
            }
            if !self.re.captures_at(d, pos, &mut caps) {
                break;
            }
            let (s, e) = (caps[0].unwrap(), caps[1].unwrap());
            if s > end || s == d.len() || e > slice_end {
                break;
            }
            if s == e && last_end == Some(s) {
                pos = next_char(&d[..slice_end], s);
                continue;
            }
            matches.push((s - start, e - start));
            last_end = Some(e);
            pos = if e > s { e } else { next_char(&d[..slice_end], e) };
        }
        let o = &mut self.out;
        o.extend_from_slice(b"{\"type\":\"match\",\"data\":{");
        if let Some(p) = self.path {
            o.extend_from_slice(b"\"path\":{\"text\":");
            json_str(o, p);
            o.extend_from_slice(b"},");
        }
        o.extend_from_slice(b"\"lines\":{\"text\":");
        json_str(o, region);
        o.extend_from_slice(b"},\"line_number\":");
        push_u64(o, lineno);
        o.extend_from_slice(b",\"absolute_offset\":");
        push_u64(o, offset);
        o.extend_from_slice(b",\"submatches\":[");
        for (k, (s, e)) in matches.into_iter().enumerate() {
            if k > 0 {
                o.push(b',');
            }
            o.extend_from_slice(b"{\"match\":{\"text\":");
            json_str(o, &region[s..e]);
            o.extend_from_slice(b"},\"start\":");
            push_u64(o, s as u64);
            o.extend_from_slice(b",\"end\":");
            push_u64(o, e as u64);
            o.push(b'}');
        }
        o.extend_from_slice(b"]}}\n");
        let nls = memchr::memchr_iter(b'\n', &d[start..end.min(d.len())]).count();
        nls + 1
    }

    fn line(&mut self, d: &[u8], ls: usize, le: usize, lineno: u64, is_match: bool) {
        self.print_line(&d[ls..(le + 1).min(d.len())], ls as u64, lineno, is_match);
    }

    fn print_matches(&mut self, raw: &[u8], lineno: u64, fallback: bool) {
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        let mut found = false;
        self.spans(line, line.len() != raw.len(), |this, s, e, caps| {
            found = true;
            if s == e && this.re.mode == SearchMode::Anchored && this.o.replace.is_none() {
                return;
            }
            this.header();
            this.prefix(lineno, b':');
            this.piece(line, s, e, caps);
            this.out.push(b'\n');
        });
        if !found && fallback {
            self.header();
            self.prefix(lineno, b':');
            self.out.extend_from_slice(line);
            self.out.push(b'\n');
        }
    }

    fn print_line(&mut self, raw: &[u8], offset: u64, lineno: u64, is_match: bool) {
        if self.o.json {
            self.json_line(raw, offset, lineno, is_match);
            return;
        }
        if is_match && self.o.only_matching && !self.o.invert {
            self.print_matches(raw, lineno, true);
            return;
        }
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        let terminated = line.len() != raw.len();
        self.header();
        self.prefix(lineno, if is_match { b':' } else { b'-' });
        if is_match && (self.o.color || self.o.replace.is_some()) && !self.o.invert {
            let mut at = 0;
            self.spans(line, terminated, |this, s, e, caps| {
                this.out.extend_from_slice(&line[at..s]);
                this.piece(line, s, e, caps);
                at = e;
            });
            self.out.extend_from_slice(&line[at..]);
        } else {
            self.out.extend_from_slice(line);
        }
        self.out.push(b'\n');
    }

    fn json_begin(&mut self) {
        self.out.extend_from_slice(b"{\"type\":\"begin\",\"data\":{");
        if let Some(pth) = self.path {
            self.out.extend_from_slice(b"\"path\":{\"text\":");
            json_str(&mut self.out, pth);
            self.out.push(b'}');
        }
        self.out.extend_from_slice(b"}}\n");
    }

    fn json_end(&mut self, bytes: u64, matched_lines: u64) {
        self.out.extend_from_slice(b"{\"type\":\"end\",\"data\":{");
        if let Some(pth) = self.path {
            self.out.extend_from_slice(b"\"path\":{\"text\":");
            json_str(&mut self.out, pth);
            self.out.extend_from_slice(b"},");
        }
        self.out.extend_from_slice(format!("\"binary_offset\":null,\"stats\":{{\"searches\":1,\"searches_with_match\":1,\"bytes_searched\":{},\"matched_lines\":{}}}}}}}\n", bytes, matched_lines).as_bytes());
    }

    fn json_line(&mut self, raw: &[u8], off: u64, lineno: u64, is_match: bool) {
        self.out.extend_from_slice(if is_match { b"{\"type\":\"match\",\"data\":{" } else { b"{\"type\":\"context\",\"data\":{" });
        if let Some(p) = self.path {
            self.out.extend_from_slice(b"\"path\":{\"text\":");
            json_str(&mut self.out, p);
            self.out.extend_from_slice(b"},");
        }
        self.out.extend_from_slice(b"\"lines\":{\"text\":");
        json_str(&mut self.out, raw);
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        let terminated = line.len() != raw.len();
        self.out.extend_from_slice(b"},\"line_number\":");
        push_u64(&mut self.out, lineno);
        self.out.extend_from_slice(b",\"absolute_offset\":");
        push_u64(&mut self.out, off);
        self.out.extend_from_slice(b",\"submatches\":[");
        if is_match {
            let mut k = 0;
            self.spans(line, terminated, |this, s, e, _| {
                if k > 0 {
                    this.out.push(b',');
                }
                this.out.extend_from_slice(b"{\"match\":{\"text\":");
                json_str(&mut this.out, &line[s..e]);
                this.out.extend_from_slice(b"},\"start\":");
                push_u64(&mut this.out, s as u64);
                this.out.extend_from_slice(b",\"end\":");
                push_u64(&mut this.out, e as u64);
                this.out.push(b'}');
                k += 1;
            });
        }
        self.out.extend_from_slice(b"]}}\n");
    }
}

#[cfg(unix)]
pub fn count_file(o: &Opts, re: &Regex, path: &Path) -> Option<u64> {
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    if o.pre.is_some() || o.encoding.is_some() || o.max_count.is_some() || o.multiline {
        return None;
    }
    let f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len() as usize;
    if len < 8 << 20 {
        return None;
    }
    let mut bom = [0u8; 3];
    if f.read_at(&mut bom, 0).ok()? >= 2 {
        if bom.starts_with(&[0xFF, 0xFE]) || bom.starts_with(&[0xFE, 0xFF]) || bom == [0xEF, 0xBB, 0xBF] {
            return None;
        }
    }
    let workers = crate::scan::threads().min(len.div_ceil(2 << 20));
    if workers <= 1 {
        return None;
    }
    let chunk = BLOCK;
    let chunks = len.div_ceil(chunk);
    let workers = workers.min(chunks);
    let next = AtomicUsize::new(0);
    let aborted = AtomicBool::new(false);
    let mut totals = vec![0u64; workers];
    let read_exact_at = |buf: &mut [u8], mut off: usize| -> Option<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = f.read_at(&mut buf[done..], off as u64).ok()?;
            if n == 0 {
                return None;
            }
            done += n;
            off += n;
        }
        Some(())
    };
    std::thread::scope(|s| {
        for slot in &mut totals {
            s.spawn(|| {
                let mut sum = 0u64;
                let mut buf = Vec::with_capacity(chunk + 4096);
                loop {
                    if aborted.load(Ordering::Relaxed) {
                        return;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= chunks {
                        break;
                    }
                    let raw_start = index * chunk;
                    let raw_end = (raw_start + chunk).min(len);
                    let lead = usize::from(raw_start > 0);
                    let need = lead + (raw_end - raw_start);
                    buf.resize(need, 0);
                    if read_exact_at(&mut buf, raw_start - lead).is_none() {
                        aborted.store(true, Ordering::Relaxed);
                        return;
                    }
                    let mut start = lead;
                    if lead == 1 && buf[0] != b'\n' {
                        let Some(i) = memchr::memchr(b'\n', &buf[lead..]) else { continue };
                        start = lead + i + 1;
                        if start == buf.len() {
                            continue;
                        }
                    }
                    let mut file_end = raw_end;
                    if file_end < len && *buf.last().unwrap() != b'\n' {
                        let mut tail = [0u8; 4096];
                        while file_end < len {
                            let take = (len - file_end).min(tail.len());
                            if read_exact_at(&mut tail[..take], file_end).is_none() {
                                aborted.store(true, Ordering::Relaxed);
                                return;
                            }
                            if let Some(i) = memchr::memchr(b'\n', &tail[..take]) {
                                buf.extend_from_slice(&tail[..i + 1]);
                                break;
                            }
                            buf.extend_from_slice(&tail[..take]);
                            file_end += take;
                        }
                    }
                    match count_block(o, re, &buf[start..]) {
                        Some(n) => sum += n,
                        None => {
                            aborted.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                }
                *slot = sum;
            });
        }
    });
    if aborted.load(Ordering::Relaxed) {
        return None;
    }
    Some(totals.into_iter().sum())
}

fn file_output(o: &Opts, path: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(pth) = path {
        if o.color {
            out.extend_from_slice(PATH.as_bytes());
        }
        out.extend_from_slice(pth);
        if o.color {
            out.extend_from_slice(RESET.as_bytes());
        }
        out.push(b'\n');
    }
    out
}

pub fn count_output(o: &Opts, path: Option<&[u8]>, n: u64) -> (Vec<u8>, bool) {
    if n == 0 && !o.json { return (Vec::new(), false); }
    let mut out = Vec::new();
    if let Some(pth) = path {
        if o.color {
            out.extend_from_slice(PATH.as_bytes());
        }
        out.extend_from_slice(pth);
        if o.color {
            out.extend_from_slice(RESET.as_bytes());
        }
        out.push(b':');
    }
    push_u64(&mut out, n);
    out.push(b'\n');
    (out, n > 0)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,popcnt")]
unsafe fn literal_lines<const NUMBERED: bool>(
    re: &Regex, data: &[u8], lit: &[u8], text: bool, mut emit: impl FnMut(usize, usize, u64),
) -> Option<u64> {
    use std::arch::x86_64::*;

    let pair = memchr::arch::all::packedpair::Pair::new(lit)?;
    let (a, b) = (pair.index1() as usize, pair.index2() as usize);
    let (a, b) = (a.min(b), a.max(b));
    let left = _mm256_set1_epi8(lit[a] as i8);
    let right = _mm256_set1_epi8(lit[b] as i8);
    let lf = _mm256_set1_epi8(b'\n' as i8);
    let mut lineno = 1u64;
    let mut at = 0;
    let mut resume = 0;
    let mut count = 0;
    let mut candidate = |i: usize, number: u64, resume: &mut usize| {
        if i < *resume || i < a || !data[i-a..].starts_with(lit) { return; }
        let start = line_start(data, i);
        let end = line_end(data, i);
        *resume = end + 1;
        if re.matches_literal_line(&data[start..end]) {
            count += 1;
            emit(start, end, number);
        }
    };
    let mask = |x, y| {
        _mm256_movemask_epi8(x) as u32 as u64 | ((_mm256_movemask_epi8(y) as u64) << 32)
    };
    let check = |x, y| _mm256_and_si256(_mm256_cmpeq_epi8(x, left), _mm256_cmpeq_epi8(y, right));
    while data.len() - at >= 64 + b - a {
        if let Some(next) = data.get(at + 512) {
            _mm_prefetch((next as *const u8).cast(), _MM_HINT_T0);
        }
        let ptr = data.as_ptr().add(at);
        let x = _mm256_loadu_si256(ptr.cast());
        let y = _mm256_loadu_si256(ptr.add(32).cast());
        let first = check(x, _mm256_loadu_si256(ptr.add(b - a).cast()));
        let second = check(y, _mm256_loadu_si256(ptr.add(32 + b - a).cast()));
        if !text && _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_min_epu8(x, y), _mm256_setzero_si256())) != 0 {
            return None;
        }
        let lines = if NUMBERED { mask(_mm256_cmpeq_epi8(x, lf), _mm256_cmpeq_epi8(y, lf)) } else { 0 };
        if _mm256_movemask_epi8(_mm256_or_si256(first, second)) != 0 {
            let mut hits = mask(first, second);
            while hits != 0 && at + 64 > resume {
                let k = hits.trailing_zeros();
                candidate(at + k as usize, lineno + (lines & ((1 << k) - 1)).count_ones() as u64, &mut resume);
                hits &= hits - 1;
            }
            if !NUMBERED && text && resume > at + 64 {
                at = resume.min(data.len());
                continue;
            }
        }
        lineno += lines.count_ones() as u64;
        at += 64;
    }
    for i in at..data.len() {
        if !text && data[i] == 0 { return None; }
        if data[i] == lit[a] { candidate(i, lineno, &mut resume); }
        lineno += (data[i] == b'\n') as u64;
    }
    Some(count)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,popcnt")]
unsafe fn numbered_pair(p: &mut Printer<'_>, data: &[u8], pair: &crate::engine::RangePair) -> Option<()> {
    use std::arch::x86_64::*;

    let [a, aw] = pair.first;
    let [b, bw] = pair.second;
    let ascii = pair.ascii;
    let va = _mm256_set1_epi8(a as i8);
    let vaw = _mm256_set1_epi8(aw as i8);
    let vb = _mm256_set1_epi8(b as i8);
    let vbw = _mm256_set1_epi8(bw as i8);
    let lf = _mm256_set1_epi8(b'\n' as i8);
    let zero = _mm256_setzero_si256();
    let mut lineno = 1u64;
    let mut resume = 0;
    let mut at = 0;
    let text = p.o.text;
    let mut candidate = |i: usize, number: u64, resume: &mut usize| {
        if i < *resume || !pair.accepts(data, i) { return; }
        let start = line_start(data, i);
        let end = line_end(data, i);
        *resume = end + 1;
        if pair.exact() || p.re.is_match(&data[start..end]) {
            p.line(data, start, end, number, true);
        }
    };
    while data.len().saturating_sub(at) >= 33 {
        let x = _mm256_loadu_si256(data[at..].as_ptr().cast());
        let y = _mm256_loadu_si256(data[at + 1..].as_ptr().cast());
        let ox = _mm256_sub_epi8(x, va);
        let oy = _mm256_sub_epi8(y, vb);
        let mx = _mm256_cmpeq_epi8(ox, _mm256_min_epu8(ox, vaw));
        let my = _mm256_cmpeq_epi8(oy, _mm256_min_epu8(oy, vbw));
        let both = _mm256_and_si256(mx, my);
        let mut hits = _mm256_movemask_epi8(if ascii { both } else { _mm256_or_si256(x, both) }) as u32;
        let lines = _mm256_movemask_epi8(_mm256_cmpeq_epi8(x, lf)) as u32;
        if !text && _mm256_movemask_epi8(_mm256_cmpeq_epi8(x, zero)) != 0 {
            return None;
        }
        while hits != 0 && at + 32 > resume {
            let k = hits.trailing_zeros();
            candidate(at + k as usize, lineno + (lines & ((1 << k) - 1)).count_ones() as u64, &mut resume);
            hits &= hits - 1;
        }
        lineno += lines.count_ones() as u64;
        at += 32;
    }
    for i in at..data.len() {
        if !text && data[i] == 0 { return None; }
        if (!ascii && data[i] >= 128) || (i + 1 < data.len() && data[i].wrapping_sub(a) <= aw && data[i + 1].wrapping_sub(b) <= bw) {
            candidate(i, lineno, &mut resume);
        }
        lineno += (data[i] == b'\n') as u64;
    }
    Some(())
}

fn print_blocks(o: &Opts, re: &Regex, data: &[u8], path: Option<&[u8]>) -> Option<(Vec<u8>, bool)> {
    if !o.invert && re.has_literal() && re.line_scan(data).is_some_and(|mut s| s.next_at(data, 0).is_none()) {
        return Some((Vec::new(), false));
    }
    let mut p = Printer { o, re, path, out: Vec::new(), header_done: false };
    #[cfg(target_arch = "x86_64")]
    if o.line_number && !o.invert && is_x86_feature_detected!("avx2") && is_x86_feature_detected!("popcnt") {
        if let Some(lit) = re.required_bytes() {
            unsafe {
                literal_lines::<true>(re, data, lit, o.text, |start, end, n| p.line(data, start, end, n, true))?;
            }
            return Some((p.out, p.header_done));
        }
        if let Some(pair) = re.required_pair() {
            unsafe { numbered_pair(&mut p, data, pair)?; }
            return Some((p.out, p.header_done));
        }
    }
    let mut start = 0;
    let mut lineno = 1;
    while start < data.len() {
        let mut end = (start + BLOCK).min(data.len());
        if end < data.len() && data[end - 1] != b'\n' {
            end = (line_end(data, end) + 1).min(data.len());
        }
        let block = &data[start..end];
        if !o.text && memchr::memchr(0, block).is_some() { return None; }
        let mut scan = if o.invert { None } else { re.line_scan(block) };
        let first = scan.as_mut().and_then(|s| s.next_at(block, 0));
        let mut counted = 0;
        visit_lines(o, re, block, scan, first, |h| {
            if o.line_number {
                lineno += memchr::memchr_iter(b'\n', &block[counted..h.start]).count() as u64;
                counted = h.end + 1;
            }
            p.line(block, h.start, h.end, lineno, true);
            lineno += 1;
        });
        if o.line_number && end < data.len() {
            lineno += memchr::memchr_iter(b'\n', &block[counted..]).count() as u64;
        }
        start = end;
    }
    Some((p.out, p.header_done))
}

fn block_range(data: &[u8], index: usize) -> Option<(usize, usize)> {
    let mut start = index * BLOCK;
    let mut end = (start + BLOCK).min(data.len());
    if start != 0 && data[start - 1] != b'\n' {
        let i = memchr::memchr(b'\n', &data[start..end])?;
        start += i + 1;
        if start == end { return None; }
    }
    if end < data.len() && data[end - 1] != b'\n' {
        end = (line_end(data, end) + 1).min(data.len());
    }
    Some((start, end))
}

fn print_large(o: &Opts, re: &Regex, data: &[u8], path: Option<&[u8]>) -> Option<(Vec<u8>, bool)> {
    use rayon::prelude::*;

    let blocks = data.len().div_ceil(BLOCK);
    let workers = crate::scan::threads().max(1).min(blocks);
    if workers <= 1 {
        return None;
    }
    if !o.line_number {
        let chunks: Option<Vec<Vec<u8>>> = (0..blocks).into_par_iter().map(|index| {
            let Some((start, end)) = block_range(data, index) else { return Some(Vec::new()) };
            let block = &data[start..end];
            if !o.text && memchr::memchr(0, block).is_some() { return None; }
            let mut scan = re.line_scan(block);
            let first = scan.as_mut().and_then(|s| s.next_at(block, 0));
            if !o.invert && scan.is_some() && first.is_none() {
                return Some(Vec::new());
            }
            let mut p = Printer { o, re, path, out: Vec::new(), header_done: true };
            visit_lines(o, re, block, scan, first, |h| {
                p.line(block, h.start, h.end, 1, true);
            });
            Some(p.out)
        }).collect();
        let chunks = chunks?;
        let total: usize = chunks.iter().map(Vec::len).sum();
        if total == 0 {
            return Some((Vec::new(), false));
        }
        let mut p = Printer { o, re, path, out: Vec::with_capacity(total + 64), header_done: false };
        p.header();
        for c in chunks {
            p.out.extend_from_slice(&c);
        }
        return Some((p.out, true));
    }

    let scanned: Option<Vec<(usize, usize, u64, Vec<Hit>)>> = (0..blocks).into_par_iter().map(|index| {
        let Some((start, end)) = block_range(data, index) else { return Some((0, 0, 0, Vec::new())) };
        let block = &data[start..end];
        if !o.text && memchr::memchr(0, block).is_some() { return None; }
        let mut scan = re.line_scan(block);
        let first = scan.as_mut().and_then(|s| s.next_at(block, 0));
        let mut hits = Vec::new();
        if o.invert || scan.is_none() || first.is_some() {
            visit_lines(o, re, block, scan, first, |h| hits.push(h));
        }
        let nls = memchr::memchr_iter(b'\n', block).count() as u64;
        Some((start, end, nls, hits))
    }).collect();
    let scanned = scanned?;
    let mut bases = Vec::with_capacity(scanned.len());
    let mut lineno = 1u64;
    let mut any = false;
    for (_, _, nls, hits) in &scanned {
        bases.push(lineno);
        lineno += *nls;
        any |= !hits.is_empty();
    }
    if !any {
        return Some((Vec::new(), false));
    }
    let chunks: Vec<Vec<u8>> = scanned.into_par_iter().zip(bases.into_par_iter()).map(|((start, end, _, hits), base)| {
        if hits.is_empty() {
            return Vec::new();
        }
        let block = &data[start..end];
        let mut p = Printer { o, re, path, out: Vec::with_capacity(hits.len() * 64), header_done: true };
        let mut cur = base;
        let mut counted = 0usize;
        for h in hits {
            cur += memchr::memchr_iter(b'\n', &block[counted..h.start]).count() as u64;
            counted = h.end + 1;
            p.line(block, h.start, h.end, cur, true);
            cur += 1;
        }
        p.out
    }).collect();
    let total: usize = chunks.iter().map(Vec::len).sum();
    let mut p = Printer { o, re, path, out: Vec::with_capacity(total + 64), header_done: false };
    p.header();
    for c in chunks {
        p.out.extend_from_slice(&c);
    }
    Some((p.out, true))
}

fn early_match(o: &Opts, re: &Regex, data: &[u8]) -> Option<bool> {
    let mut scan = re.line_scan(data)?;
    let mut checked = 0usize;
    let mut candidate = scan.next_at(data, 0);
    while let Some(i) = candidate.filter(|&i| i < data.len()) {
        let ls = line_start(data, i);
        let le = line_end(data, i);
        if !o.text && checked < le {
            if memchr::memchr(0, &data[checked..le]).is_some() {
                return Some(false);
            }
            checked = le;
        }
        if scan.matches_candidate(&data[ls..le]) {
            return Some(true);
        }
        candidate = scan.next_at(data, le + 1);
    }
    Some(false)
}

#[cfg(test)]
fn search(o: &Opts, re: &Regex, data: &[u8], path: Option<&[u8]>) -> (Vec<u8>, bool) {
    search_file(o, re, data, || path)
}

pub fn search_file<'a>(o: &Opts, re: &Regex, data: &[u8], name: impl Fn() -> Option<&'a [u8]>) -> (Vec<u8>, bool) {
    if o.multiline && re.mode == SearchMode::Line {
        let mut lo = o.clone();
        lo.multiline = false;
        return search_file(&lo, re, data, name);
    }
    let defer_probe = data.len() < BLOCK && !o.multiline && !o.files_only && !o.quiet && re.mode == SearchMode::Line;
    let binary = || !o.text && memchr::memchr(0, &data[..data.len().min(CHUNK)]).is_some();
    if !defer_probe && binary() {
        return (Vec::new(), false);
    }
    if re.mode == SearchMode::Anchored {
        return stream::search_anchored(o, re, &data[..binary_cut(o, data)], name());
    }
    if (o.quiet || o.files_only) && !o.multiline && !o.invert && !o.json {
        if let Some(hit) = early_match(o, re, data) {
            if !hit || o.quiet {
                return (Vec::new(), hit);
            }
            return (file_output(o, name()), true);
        }
    }
    let count_only = o.count && !o.multiline && !o.quiet && !o.files_only && !o.json;
    if count_only && o.max_count.is_none() && data.len() >= 8 * 1024 * 1024 {
        if let Some(n) = count_large(o, re, data) {
            return count_output(o, name(), n);
        }
    }
    if data.len() >= 8 * 1024 * 1024 && !o.count && !o.multiline && !o.quiet && !o.files_only
        && !o.json && o.max_count.is_none() && o.before == 0 && o.after == 0 {
        if let Some(result) = print_large(o, re, data, name()) {
            return result;
        }
    }
    if data.len() >= BLOCK && !o.count && !o.multiline && !o.quiet && !o.files_only
        && !o.json && !o.only_matching && o.max_count.is_none() && o.before == 0 && o.after == 0
        && !o.color && o.replace.is_none() {
        if let Some(result) = print_blocks(o, re, data, name()) {
            return result;
        }
    }
    if o.multiline && o.count && !o.invert && !o.quiet && !o.files_only && !o.json && o.max_count.is_none() {
        if let Some(n) = re.multiline_count(&data[..binary_cut(o, data)], &mut false) {
            return count_output(o, name(), n);
        }
    }
    let mut scan = if o.multiline { None } else { re.line_scan(data) };
    let first = match &mut scan {
        Some(s) => match s.next_at(data, 0) {
            Some(i) => Some(i),
            None if !o.invert => return (Vec::new(), false),
            None => None,
        },
        None => None,
    };
    if defer_probe && binary() { return (Vec::new(), false); }
    let d = &data[..binary_cut(o, data)];
    if count_only {
        if o.max_count.is_none() {
            if let Some((lines, _)) = re.fast_counts(d, o.invert) {
                return count_output(o, name(), lines);
            }
        }
        return count_output(o, name(), visit_lines(o, re, d, scan, first, |_| {}));
    }
    let quiet;
    let options = if o.quiet || o.files_only {
        quiet = Opts { max_count: Some(1), ..o.clone() };
        &quiet
    } else {
        o
    };
    let mut hits = matched_lines(options, re, d, scan, first);
    let hit = !hits.is_empty();
    if o.multiline && !o.invert && o.before > 0 && !o.count && !o.quiet && !o.files_only && !o.json
        && d.ends_with(b"\n") && (o.max_count.is_none() || !hit && o.max_count != Some(0)) && re.find_at(d, d.len()).is_some()
    {
        hits.push(Hit { start: d.len(), end: d.len() });
    }
    if o.quiet || hits.is_empty() && !o.json {
        return (Vec::new(), hit);
    }
    let path = name();
    let mut p = Printer { o, re, path, out: Vec::new(), header_done: false };
    if o.files_only {
        return (file_output(o, path), hit);
    }
    if o.count {
        let n = if o.multiline && !o.invert {
            let mut n = 0u64;
            let mut pos = 0;
            let mut last_end = None;
            while pos <= d.len() {
                let Some((s, e)) = re.find_at(d, pos) else { break };
                if s == d.len() && (s == e || d.is_empty() || d[d.len() - 1] == b'\n') {
                    break;
                }
                if s != e || last_end != Some(s) {
                    n += 1;
                }
                last_end = Some(e);
                if o.max_count.map(|m| n >= m).unwrap_or(false) {
                    break;
                }
                pos = if e > s { e } else { next_char(d, e) };
            }
            n.max(u64::from(hit))
        } else {
            hits.len() as u64
        };
        return count_output(o, path, n);
    }
    if o.json {
        if !hit {
            return (Vec::new(), false);
        }
        p.json_begin();
    }
    let mut lineno = 1u64;
    let mut counted_to = 0usize;
    let mut printed_to: Option<usize> = None;
    let mut matched_lines = 0usize;
    let count = |upto: usize, lineno: &mut u64, counted_to: &mut usize| {
        *lineno += memchr::memchr_iter(b'\n', &d[*counted_to..upto]).count() as u64;
        *counted_to = upto;
    };
    for (k, h) in hits.iter().enumerate() {
        let mut first = h.start;
        for _ in 0..o.before {
            if first == 0 {
                break;
            }
            let prev = line_start(d, first - 1);
            if printed_to.map(|t| prev < t).unwrap_or(false) {
                break;
            }
            first = prev;
        }
        if let Some(t) = printed_to {
            if first > t && (o.before + o.after) > 0 && !o.json {
                p.out.extend_from_slice(b"--\n");
            }
        }
        let mut at = first;
        while at < h.start {
            let le = line_end(d, at);
            count(at, &mut lineno, &mut counted_to);
            p.line(d, at, le, lineno, false);
            at = le + 1;
        }
        if h.start == d.len() { break; }
        let mut at = h.start;
        if o.multiline && !o.invert && o.json {
            count(h.start, &mut lineno, &mut counted_to);
            matched_lines += p.json_region(d, h.start, h.end, lineno, h.start as u64, false);
            at = h.end + 1;
        } else if o.multiline && !o.invert && (o.only_matching || o.color || o.replace.is_some()) {
            count(h.start, &mut lineno, &mut counted_to);
            p.header();
            for (k, text) in p.render_region(d, h.start, h.end, false).0 {
                p.prefix(lineno + k, b':');
                p.out.extend_from_slice(&text);
                p.out.push(b'\n');
            }
            at = h.end + 1;
        } else {
            loop {
                let le = line_end(d, at);
                count(at, &mut lineno, &mut counted_to);
                p.line(d, at, le, lineno, true);
                matched_lines += 1;
                if le >= h.end || le >= d.len() {
                    at = le + 1;
                    break;
                }
                at = le + 1;
            }
        }
        let next_start = hits.get(k + 1).map(|n| n.start).unwrap_or(usize::MAX);
        let mut n = 0;
        while n < o.after && at < d.len() && at < next_start {
            let le = line_end(d, at);
            count(at, &mut lineno, &mut counted_to);
            p.line(d, at, le, lineno, false);
            at = le + 1;
            n += 1;
        }
        printed_to = Some(at);
    }
    if o.json {
        p.json_end(d.len() as u64, matched_lines as u64);
    }
    (p.out, hit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Flags;

    #[test]
    fn count_complete_lines_across_blocks() {
        let mut data = vec![b'x'; 256 * 1024 - 2];
        data.extend_from_slice(b"needle needle\n\n");
        data.extend(std::iter::repeat_n(b'z', 1024 * 1024));
        data.extend_from_slice(b"\n");
        data.extend_from_slice("ſpin\nKey\n".as_bytes());
        data.extend(b"123\n".repeat(2 * 1024 * 1024));
        data.extend_from_slice(b"needle");
        for (pat, n) in [
            ("needle", 2),
            ("needle|123", 2 + 2 * 1024 * 1024),
            ("(?i)spin", 1),
            ("(?i)key", 1),
            ("^$", 1),
            ("[0-9]{3}", 2 * 1024 * 1024),
            ("never", 0),
        ] {
            let re = Regex::new(pat, Flags::default()).unwrap();
            let o = Opts { count: true, ..Opts::default() };
            assert_eq!(search(&o, &re, &data, Some(b"file")), count_output(&o, Some(b"file"), n), "{pat}");
        }
        let re = Regex::new("needle", Flags::default()).unwrap();
        let o = Opts { count: true, invert: true, ..Opts::default() };
        assert_eq!(search(&o, &re, &data, None), (b"2097156\n".to_vec(), true));
        let o = Opts { invert: false, max_count: Some(1), ..o };
        assert_eq!(search(&o, &re, &data, None), (b"1\n".to_vec(), true));
    }

    #[test]
    fn numbered_blocks_match_line_by_line() {
        let mut data = b"skip\n".repeat(BLOCK / 5 - 1);
        data.extend_from_slice("xlock\nspin_lock\nstruct T {\nÄbc é\nAé b\nABC_1\n".as_bytes());
        data.extend(std::iter::repeat_n(b'x', BLOCK * 2));
        data.extend_from_slice(b"\nunion z {\nspin_unlock\nmutex_lock\nfor (x;y;z)\nABC_123");
        for pattern in [
            "spin_lock|spin_unlock|mutex_lock", r"(struct|union)\s+\w+\s*\{",
            r"\p{Lu}\p{Ll}+ \p{Ll}+", r"[A-Z]{3,}_[0-9]+", r"for \(.*;.*;.*\)", "^skip$",
        ] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            let mut expected = Vec::new();
            for (i, line) in data.split(|&b| b == b'\n').enumerate() {
                if re.find_at(line, 0).is_some() {
                    expected.extend_from_slice(format!("{}:", i + 1).as_bytes());
                    expected.extend_from_slice(line);
                    expected.push(b'\n');
                }
            }
            let o = Opts { line_number: true, ..Opts::default() };
            assert_eq!(search(&o, &re, &data, None), (expected, true), "{pattern}");
        }
    }

    #[test]
    fn runs_around_a_separator_agree_with_vm() {
        let mut data = vec![b'-'; BLOCK];
        for offset in 0..64 {
            data.extend(std::iter::repeat_n(b' ', offset));
            data.extend_from_slice(b"\nAB_7 A_1 ABC_123\nAB\nC_123\n1:x 23:xyz\nAB_\n1\n");
            data.extend_from_slice("ÉÉÉ_3\nX_Z X_A\n_7\n".as_bytes());
        }
        data.extend_from_slice(b"ABCDE_8");
        for pattern in [
            "[A-Z]{3,}_[0-9]+", "[0-9]{2,3}:[a-z]{3}", "[A-Z]_[A-Z]",
            "[A-Z]{2,4}_[0-9]{2,}", r"\p{Lu}+_[0-9]+", "^[A-Z]{3,}_[0-9]+",
        ] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            let mut expected = Vec::new();
            let mut n = 0;
            for (i, line) in data.split(|&b| b == b'\n').enumerate() {
                if re.find_at(line, 0).is_some() {
                    n += 1;
                    expected.extend_from_slice(format!("{}:", i + 1).as_bytes());
                    expected.extend_from_slice(line);
                    expected.push(b'\n');
                }
            }
            let o = Opts { line_number: true, ..Opts::default() };
            assert_eq!(count_block(&o, &re, &data), Some(n), "{pattern}");
            assert!(print_blocks(&o, &re, &data, None) == Some((expected, n > 0)), "{pattern}");
        }
    }

    #[test]
    fn numbered_literals_in_every_lane() {
        let mut data = vec![b'x'; BLOCK];
        data.push(b'\n');
        for n in 0..64 {
            data.extend(std::iter::repeat_n(b' ', n));
            data.extend_from_slice(b"needle needle7\n\nneedle3\nneedle\n");
        }
        data.extend_from_slice("éééé\nneedle8".as_bytes());
        for pattern in ["needle", "needle[0-9]", "éé", "xxxx", "absent"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            let mut o = Opts { line_number: true, ..Opts::default() };
            let got = search(&o, &re, &data, Some(b"file"));
            o.max_count = Some(u64::MAX);
            let expected = search(&o, &re, &data, Some(b"file"));
            assert!(got == expected, "{pattern}");
        }
        let re = Regex::new("needle", Flags::default()).unwrap();
        let o = Opts { line_number: true, ..Opts::default() };
        for i in [BLOCK, BLOCK + 31, data.len() - 1] {
            let old = data[i];
            data[i] = 0;
            assert_eq!(search(&o, &re, &data, None), (Vec::new(), false));
            data[i] = old;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn literal_scan_agrees_with_vm_across_lanes_and_tails() {
        if !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("popcnt") { return; }
        for pattern in ["aaaa", "éé", "needle[0-9]", "0123456789abcdef0123456789abcdef"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            let lit = re.required_bytes().unwrap();
            for offset in 0..64 {
                let mut data = vec![b'\n'; offset];
                data.extend_from_slice(lit);
                data.extend_from_slice(b"\xff\n");
                data.extend_from_slice(lit);
                data.extend_from_slice(lit);
                data.extend_from_slice(b"7\n\n");
                data.extend(std::iter::repeat_n(b'a', 129));
                data.extend_from_slice(b"\nneedle\nneedle needle8\n");
                data.extend_from_slice(lit);
                data.push(b'9');
                data.extend_from_slice(&lit[..lit.len() - 1]);
                let mut expected = Vec::new();
                let mut start = 0;
                for (i, line) in data.split(|&b| b == b'\n').enumerate() {
                    if re.find_at(line, 0).is_some() {
                        expected.push((start, start + line.len(), i as u64 + 1));
                    }
                    start += line.len() + 1;
                }
                let mut got = Vec::new();
                let printed = unsafe {
                    literal_lines::<true>(&re, &data, lit, false, |s, e, n| got.push((s, e, n)))
                };
                let counted = unsafe { literal_lines::<false>(&re, &data, lit, true, |_, _, _| {}) };
                assert_eq!(got, expected, "{pattern} at {offset}");
                assert_eq!(printed, Some(expected.len() as u64));
                assert_eq!(counted, printed);
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn literal_scan_detects_nul_in_each_half_and_tail() {
        if !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("popcnt") { return; }
        let re = Regex::new("needle", Flags::default()).unwrap();
        let lit = re.required_bytes().unwrap();
        let mut data = [b'x'; 159];
        data[..7].copy_from_slice(b"needle\n");
        for i in 0..data.len() {
            let old = data[i];
            data[i] = 0;
            let binary = unsafe { literal_lines::<true>(&re, &data, lit, false, |_, _, _| {}) };
            let text = unsafe { literal_lines::<false>(&re, &data, lit, true, |_, _, _| {}) };
            assert_eq!(binary, None, "NUL at {i}");
            assert_eq!(text, Some(u64::from(i >= lit.len())), "NUL at {i}");
            data[i] = old;
        }
    }

    #[test]
    fn count_retains_zero_output_for_json_without_candidates() {
        let re = Regex::new(r"^\d", Flags::default()).unwrap();
        let o = Opts { count: true, json: true, ..Opts::default() };
        assert_eq!(search(&o, &re, b"abc\n", None), (b"0\n".to_vec(), false));
    }

    #[test]
    fn count_preserves_file_relative_binary_cut() {
        let mut data = b"abc\n".repeat(2 * 1024 * 1024);
        let re = Regex::new("abc", Flags::default()).unwrap();
        let mut o = Opts { count: true, ..Opts::default() };
        data[9 * CHUNK + 101] = 0;
        assert_eq!(search(&o, &re, &data, None), (b"147456\n".to_vec(), true));
        o.text = true;
        assert_eq!(search(&o, &re, &data, None), (b"2097151\n".to_vec(), true));
        o.text = false;
        data[0] = 0;
        assert_eq!(search(&o, &re, &data, None), (Vec::new(), false));
    }
}
