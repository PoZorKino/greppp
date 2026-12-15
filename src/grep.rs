use crate::engine::Regex;
use std::io::Read;
use std::path::Path;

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

pub enum Data {
    Owned(Vec<u8>),
    Mapped(memmap2::Mmap),
}

impl std::ops::Deref for Data {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Data::Owned(v) => v,
            Data::Mapped(m) => m,
        }
    }
}

pub fn load(o: &Opts, path: Option<&Path>) -> Option<Data> {
    let raw = match (path, &o.pre) {
        (Some(p), Some(cmd)) => Data::Owned(std::process::Command::new(cmd).arg(p).stdin(std::process::Stdio::null()).output().ok()?.stdout),
        (Some(p), None) => {
            let f = std::fs::File::open(p).ok()?;
            let len = f.metadata().ok()?.len() as usize;
            if len >= 1 << 20 {
                Data::Mapped(unsafe { memmap2::Mmap::map(&f).ok()? })
            } else {
                let mut v = vec![0u8; len];
                let mut got = 0;
                while got < len {
                    match (&f).read(&mut v[got..]) {
                        Ok(0) => break,
                        Ok(n) => got += n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => return None,
                    }
                }
                v.truncate(got);
                Data::Owned(v)
            }
        }
        (None, _) => {
            let mut v = Vec::new();
            std::io::stdin().lock().read_to_end(&mut v).ok()?;
            Data::Owned(v)
        }
    };
    Some(transcode(o, raw))
}

fn transcode(o: &Opts, raw: Data) -> Data {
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

fn matched_lines(o: &Opts, re: &Regex, d: &[u8], mut scan: Option<crate::engine::LineScan>, first: Option<usize>) -> Vec<Hit> {
    let mut out = Vec::new();
    let limit = o.max_count.unwrap_or(u64::MAX);
    if limit == 0 {
        return out;
    }
    if o.multiline {
        let limit = if o.invert { u64::MAX } else { limit };
        let mut pos = 0;
        let mut prev_e = usize::MAX;
        let mut nmatch = 0u64;
        while pos <= d.len() {
            let Some((s, e)) = re.find_at(d, pos) else { break };
            if s == d.len() && (s == e || d.is_empty() || d[d.len() - 1] == b'\n') {
                break;
            }
            let ls = line_start(d, s);
            let last = if e > s { e - 1 } else { s };
            let le = line_end(d, last.min(d.len()));
            match out.last_mut() {
                Some(Hit { end, .. }) if ls <= *end + 1 || s == prev_e => *end = (*end).max(le),
                _ => out.push(Hit { start: ls, end: le }),
            }
            prev_e = e;
            nmatch += 1;
            if nmatch >= limit {
                break;
            }
            pos = if e > s { e } else { next_char(d, e) };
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
    if let Some(scan) = scan.as_mut() {
        let mut candidate = first;
        while let Some(i) = candidate.filter(|&i| i < d.len()) {
            let ls = line_start(d, i);
            let le = line_end(d, i);
            if scan.matches_candidate(&d[ls..le]) {
                out.push(Hit { start: ls, end: le });
                if out.len() as u64 >= limit {
                    break;
                }
            }
            candidate = scan.next_at(d, le + 1);
        }
        return out;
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
            out.push(Hit { start: at, end: le });
            if out.len() as u64 >= limit {
                break;
            }
        }
        at = le + 1;
    }
    out
}

fn json_str(out: &mut Vec<u8>, b: &[u8]) {
    out.push(b'"');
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
            self.out.extend_from_slice(lineno.to_string().as_bytes());
            if self.o.color {
                self.out.extend_from_slice(RESET.as_bytes());
            }
            self.out.push(sep);
        }
    }

    fn spans(&mut self, line: &[u8], eof: bool, mut emit: impl FnMut(&mut Self, usize, usize, &[Option<usize>])) {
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
        while pos <= line.len() {
            for c in caps.iter_mut() {
                *c = None;
            }
            if !self.re.captures_at_any(line, pos, caps) {
                break;
            }
            let (s, e) = (caps[0].unwrap(), caps[1].unwrap());
            if s == e && eof && s == line.len() && !line.is_empty() {
                break;
            }
            if s == e && last_end == Some(s) {
                pos = s + 1;
                continue;
            }
            emit(self, s, e, caps);
            last_end = Some(e);
            pos = if e > s { e } else { e + 1 };
        }
    }

    fn piece(&mut self, line: &[u8], s: usize, e: usize, caps: &[Option<usize>]) {
        if self.o.color {
            self.out.extend_from_slice(HIT.as_bytes());
        }
        match &self.o.replace {
            Some(r) => {
                let mut buf = Vec::new();
                self.re.interpolate(caps, line, r, &mut buf);
                self.out.extend_from_slice(&buf);
            }
            None => self.out.extend_from_slice(&line[s..e]),
        }
        if self.o.color {
            self.out.extend_from_slice(RESET.as_bytes());
        }
    }

    fn piece_bytes(&mut self, hay: &[u8], s: usize, e: usize, caps: &[Option<usize>]) -> Vec<u8> {
        let save = std::mem::take(&mut self.out);
        self.piece(hay, s, e, caps);
        std::mem::replace(&mut self.out, save)
    }

    fn render_region(&mut self, d: &[u8], start: usize, end: usize) -> Vec<(u64, Vec<u8>)> {
        let mut rows: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut caps = vec![None; self.re.slots()];
        let mut text = Vec::new();
        let mut shown = start;
        let mut pos = start;
        let mut last_end: Option<usize> = None;
        let split = |buf: &[u8], first: u64, rows: &mut Vec<(u64, Vec<u8>)>| {
            let mut parts: Vec<&[u8]> = buf.split(|&b| b == b'\n').collect();
            if parts.len() > 1 && parts.last().map(|l| l.is_empty()).unwrap_or(false) {
                parts.pop();
            }
            for (k, l) in parts.into_iter().enumerate() {
                rows.push((first + k as u64, l.to_vec()));
            }
        };
        while pos <= end {
            for c in caps.iter_mut() {
                *c = None;
            }
            if !self.re.captures_at_any(&d[..(end + 1).min(d.len())], pos, &mut caps) {
                break;
            }
            let (s, e) = (caps[0].unwrap(), caps[1].unwrap());
            if s > end || (s == e && s == d.len() && d.last() == Some(&b'\n')) {
                break;
            }
            if s == e && last_end == Some(s) {
                pos = s + 1;
                continue;
            }
            let piece = self.piece_bytes(d, s, e, &caps);
            if self.o.only_matching {
                let first = memchr::memchr_iter(b'\n', &d[start..s]).count() as u64;
                for (k, part) in piece.split(|&b| b == b'\n').enumerate() {
                    if !part.is_empty() {
                        rows.push((first + k as u64, part.to_vec()));
                    }
                }
            } else {
                text.extend_from_slice(&d[shown..s]);
                text.extend_from_slice(&piece);
                shown = e;
            }
            last_end = Some(e);
            pos = if e > s { e } else { e + 1 };
        }
        if !self.o.only_matching {
            if shown < end {
                text.extend_from_slice(&d[shown..end]);
            }
            split(&text, 0, &mut rows);
        }
        rows
    }

    fn line(&mut self, d: &[u8], ls: usize, le: usize, lineno: u64, is_match: bool) {
        let line = &d[ls..le];
        let eof = le == d.len();
        if self.o.json {
            self.json_line(line, ls, lineno, is_match);
            return;
        }
        self.header();
        if is_match && self.o.only_matching && !self.o.invert {
            self.spans(line, eof, |this, s, e, caps| {
                this.prefix(lineno, b':');
                this.piece(line, s, e, caps);
                this.out.push(b'\n');
            });
            return;
        }
        self.prefix(lineno, if is_match { b':' } else { b'-' });
        if is_match && (self.o.color || self.o.replace.is_some()) && !self.o.invert {
            let mut at = 0;
            self.spans(line, eof, |this, s, e, caps| {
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

    fn json_line(&mut self, line: &[u8], off: usize, lineno: u64, is_match: bool) {
        let o = &mut Vec::new();
        o.extend_from_slice(if is_match { b"{\"type\":\"match\",\"data\":{" } else { b"{\"type\":\"context\",\"data\":{" });
        if let Some(p) = self.path {
            o.extend_from_slice(b"\"path\":{\"text\":");
            json_str(o, p);
            o.extend_from_slice(b"},");
        }
        o.extend_from_slice(b"\"lines\":{\"text\":");
        let mut l = line.to_vec();
        l.push(b'\n');
        json_str(o, &l);
        o.extend_from_slice(format!("}},\"line_number\":{lineno},\"absolute_offset\":{off},\"submatches\":[").as_bytes());
        if is_match {
            let mut k = 0;
            self.spans(line, false, |_, s, e, _| {
                if k > 0 {
                    o.push(b',');
                }
                o.extend_from_slice(b"{\"match\":{\"text\":");
                json_str(o, &line[s..e]);
                o.extend_from_slice(format!("}},\"start\":{s},\"end\":{e}}}").as_bytes());
                k += 1;
            });
        }
        o.extend_from_slice(b"]}}\n");
        self.out.extend_from_slice(o);
    }
}

pub fn search(o: &Opts, re: &Regex, data: &[u8], path: Option<&[u8]>) -> (Vec<u8>, bool) {
    if o.multiline && !re.multiline {
        let mut lo = clone_opts(o);
        lo.multiline = false;
        return search(&lo, re, data, path);
    }
    if !o.text && memchr::memchr(0, &data[..data.len().min(CHUNK)]).is_some() {
        return (Vec::new(), false);
    }
    let mut scan = if o.multiline || o.invert { None } else { re.line_scan(data) };
    let first = match &mut scan {
        Some(s) => match s.next_at(data, 0) {
            Some(i) => Some(i),
            None => return (Vec::new(), false),
        },
        None => None,
    };
    let d = &data[..binary_cut(o, data)];
    let quiet;
    let options = if o.quiet {
        quiet = Opts { max_count: Some(1), ..clone_opts(o) };
        &quiet
    } else {
        o
    };
    let hits = matched_lines(options, re, d, scan, first);
    let hit = !hits.is_empty();
    if o.quiet || !hit && !o.json {
        return (Vec::new(), hit);
    }
    let mut p = Printer { o, re, path, out: Vec::new(), header_done: false };
    if o.files_only {
        if let Some(pth) = path {
            if o.color {
                p.out.extend_from_slice(PATH.as_bytes());
            }
            p.out.extend_from_slice(pth);
            if o.color {
                p.out.extend_from_slice(RESET.as_bytes());
            }
            p.out.push(b'\n');
        }
        return (p.out, hit);
    }
    if o.count {
        let n = if o.multiline && !o.invert {
            let mut n = 0u64;
            let mut pos = 0;
            while pos <= d.len() {
                let Some((s, e)) = re.find_at(d, pos) else { break };
                if s == d.len() && (s == e || d.is_empty() || d[d.len() - 1] == b'\n') {
                    break;
                }
                n += 1;
                if o.max_count.map(|m| n >= m).unwrap_or(false) {
                    break;
                }
                pos = if e > s { e } else { next_char(d, e) };
            }
            n
        } else {
            hits.len() as u64
        };
        if let Some(pth) = path {
            if o.color {
                p.out.extend_from_slice(PATH.as_bytes());
            }
            p.out.extend_from_slice(pth);
            if o.color {
                p.out.extend_from_slice(RESET.as_bytes());
            }
            p.out.push(b':');
        }
        p.out.extend_from_slice(format!("{n}\n").as_bytes());
        return (p.out, hit);
    }
    if o.json {
        if !hit {
            return (Vec::new(), false);
        }
        p.out.extend_from_slice(b"{\"type\":\"begin\",\"data\":{");
        if let Some(pth) = path {
            p.out.extend_from_slice(b"\"path\":{\"text\":");
            json_str(&mut p.out, pth);
            p.out.push(b'}');
        }
        p.out.extend_from_slice(b"}}\n");
    }
    let mut lineno = 1u64;
    let mut counted_to = 0usize;
    let mut printed_to: Option<usize> = None;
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
        let mut at = h.start;
        if o.multiline && !o.invert && !o.json && (o.only_matching || o.color || o.replace.is_some()) {
            count(h.start, &mut lineno, &mut counted_to);
            p.header();
            for (k, text) in p.render_region(d, h.start, h.end) {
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
        p.out.extend_from_slice(b"{\"type\":\"end\",\"data\":{");
        if let Some(pth) = path {
            p.out.extend_from_slice(b"\"path\":{\"text\":");
            json_str(&mut p.out, pth);
            p.out.extend_from_slice(b"},");
        }
        p.out.extend_from_slice(format!("\"binary_offset\":null,\"stats\":{{\"searches\":1,\"searches_with_match\":1,\"bytes_searched\":{},\"matched_lines\":{}}}}}}}\n", d.len(), hits.len()).as_bytes());
    }
    (p.out, hit)
}

fn clone_opts(o: &Opts) -> Opts {
    Opts {
        text: o.text,
        encoding: o.encoding,
        pre: o.pre.clone(),
        quiet: o.quiet,
        replace: o.replace.clone(),
        color: o.color,
        heading: o.heading,
        line_number: o.line_number,
        files_only: o.files_only,
        count: o.count,
        json: o.json,
        only_matching: o.only_matching,
        invert: o.invert,
        multiline: o.multiline,
        before: o.before,
        after: o.after,
        max_count: o.max_count,
    }
}
