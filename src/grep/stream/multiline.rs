use super::super::{line_end, line_start, next_char};
use super::{Hit, Opts, Regex, Stream};
use crate::engine::stream::{Cursor, Step};

pub(super) struct Multiline {
    cursor: Cursor,
    data: Vec<u8>,
    sent: usize,
    history: usize,
    region: Option<Hit>,
    last_end: Option<usize>,
    exhausted: bool,
    in_run: bool,
    has_text_start: bool,
}

fn complete_prefix(data: &[u8]) -> &[u8] {
    for i in (data.len().saturating_sub(3)..data.len()).rev() {
        if data[i].is_ascii() { break; }
        if data[i] & 0xc0 == 0xc0 {
            if std::str::from_utf8(&data[i..]).is_err_and(|e| e.error_len().is_none()) {
                return &data[..i];
            }
            break;
        }
    }
    data
}

impl Multiline {
    #[cfg(test)]
    pub(super) fn buffered(&self) -> usize {
        self.data.len()
    }

    pub fn new(re: &Regex) -> Self {
        Self {
            cursor: Cursor::new(re),
            data: Vec::new(),
            sent: 0,
            history: re.prog.history().saturating_add(4),
            region: None,
            last_end: None,
            exhausted: false,
            in_run: false,
            has_text_start: re.prog.has_text_start(),
        }
    }

    pub fn feed(&mut self, state: &mut Stream<'_>, opts: &mut Opts, block: &[u8], eof: bool) -> bool {
        if opts.count && !opts.invert && !opts.quiet && !opts.files_only && !opts.json && opts.max_count.is_none() {
            if let Some(n) = state.printer.re.multiline_count(block, &mut self.in_run) {
                state.hits += n;
                state.matches += n;
                return eof;
            }
        }
        self.data.extend_from_slice(block);
        let re = state.printer.re;
        let absolute = re.prog.starts_at_text();
        let any = (opts.quiet || opts.files_only) && !opts.invert;
        let d = if any && !eof { complete_prefix(&self.data) } else { &self.data };
        let mut end_context = false;
        let mut safe = loop {
            if self.exhausted || opts.max_count == Some(0) {
                break d.len();
            }
            let (s, e) = match self.cursor.advance(re, d, eof, any, opts.invert) {
                Step::Pending(pos) => break line_start(d, pos),
                Step::Done => {
                    self.exhausted = true;
                    break d.len();
                }
                Step::Match(s, e) => (s, e),
            };
            if s == d.len() && (d.is_empty() || d.ends_with(b"\n")) {
                end_context = eof && !opts.invert;
                break d.len();
            }
            if any {
                state.hits = 1;
                return true;
            }
            let last = if e > s { e - 1 } else { s };
            if self.region.as_ref().is_some_and(|r| s > r.end) {
                let region = self.region.take().unwrap();
                state.region(opts, d, &mut self.sent, region);
                if opts.max_count == Some(0) { break d.len(); }
            }
            let repeated = s == e && self.last_end == Some(s);
            self.last_end = Some(e);
            if self.region.is_none() {
                state.continued = repeated;
            }
            let region = self.region.get_or_insert_with(|| Hit {
                start: line_start(d, s),
                end: line_end(d, last),
            });
            if last > region.end {
                region.end = line_end(d, last);
            }
            if !opts.invert {
                if !repeated && s < d.len() && (!absolute || s == 0 && state.bytes == 0) {
                    state.matches += 1;
                }
                if let Some(left) = &mut opts.max_count { *left -= 1; }
            }
            let next = if opts.invert && self.has_text_start {
                region.end + 1
            } else if e > s {
                e
            } else if absolute {
                e + 1
            } else {
                next_char(d, e)
            };
            self.cursor.restart(next);
            if next > region.end || opts.max_count == Some(0) {
                state.region(opts, d, &mut self.sent, self.region.take().unwrap());
            }
        };
        let plain = !opts.invert && !opts.count && !opts.json && !opts.only_matching
            && !opts.color && opts.replace.is_none();
        if self.region.as_ref().is_some_and(|h| h.end < safe || eof || plain) {
            state.region(opts, d, &mut self.sent, self.region.take().unwrap());
        }
        if let Some(h) = &self.region {
            safe = h.start;
        }
        if safe > self.sent {
            state.between(opts, &d[self.sent..safe]);
            self.sent = safe;
        }
        if end_context && !opts.json && !state.before.is_empty() {
            state.print_before();
        }
        if eof || opts.max_count == Some(0) && state.after == 0 {
            return true;
        }
        let mut retain = safe;
        if plain && !self.exhausted && opts.max_count != Some(0) {
            if let Some((s, e)) = self.cursor.confirmed() {
                let end = line_end(d, e - 1);
                if end >= self.sent {
                    let start = line_start(d, s);
                    state.region(opts, d, &mut self.sent, Hit { start, end });
                }
                retain = line_start(d, e).min(self.cursor.replay_from());
            }
        }
        let summary = any || opts.count && !opts.invert && !absolute;
        if summary && self.region.is_none() && !self.exhausted && re.prog.memo {
            retain = self.cursor.replay_from().saturating_sub(3);
            self.sent = self.sent.max(retain);
        }
        let drop = self.sent.min(retain).saturating_sub(self.history);
        if drop != 0 {
            if !self.exhausted && opts.max_count != Some(0) {
                self.cursor.discard(drop);
            }
            if let Some(h) = &mut self.region {
                h.start -= drop;
                h.end -= drop;
            }
            self.last_end = self.last_end.and_then(|pos| pos.checked_sub(drop));
            self.sent -= drop;
            self.data.drain(..drop);
        }
        false
    }
}

impl Stream<'_> {
    fn between(&mut self, opts: &mut Opts, data: &[u8]) {
        if opts.invert {
            for raw in data.split_inclusive(|&b| b == b'\n') {
                if opts.max_count == Some(0) {
                    if self.after == 0 { break; }
                    self.gap(raw, self.bytes);
                } else {
                    if !opts.count && !opts.files_only && !opts.quiet {
                        self.matched(raw, self.bytes);
                    }
                    self.hits += 1;
                    self.matches += 1;
                    if let Some(left) = &mut opts.max_count { *left -= 1; }
                }
                self.bytes += raw.len() as u64;
            }
        } else {
            self.context(opts, data);
        }
    }

    fn context(&mut self, opts: &Opts, data: &[u8]) {
        let mut end = data.len();
        if opts.max_count == Some(0) {
            if self.after == 0 { return; }
            if let Some(i) = memchr::memchr_iter(b'\n', data).nth(self.after - 1) {
                end = i + 1;
            }
        }
        if !opts.count && !opts.quiet && !opts.files_only {
            self.gap(&data[..end], self.bytes);
        }
        self.bytes += end as u64;
    }

    fn region(&mut self, opts: &mut Opts, d: &[u8], sent: &mut usize, mut h: Hit) {
        if h.end < *sent { return; }
        h.start = h.start.max(*sent);
        if opts.invert {
            self.between(opts, &d[*sent..h.start]);
        } else if !opts.count && !opts.quiet && !opts.files_only {
            self.gap(&d[*sent..h.start], self.bytes);
            self.bytes += (h.start - *sent) as u64;
        }
        let end = (h.end + 1).min(d.len());
        let raw = &d[h.start..end];
        *sent = end;
        if opts.invert {
            self.context(opts, raw);
            return;
        }
        let lines = super::super::count_lines_in(raw);
        self.hits += lines;
        if opts.count { return; }
        self.print_before();
        let p = &mut self.printer;
        if opts.json {
            p.json_region(d, h.start, h.end, self.number, self.bytes, self.continued);
        } else if opts.only_matching || opts.color || opts.replace.is_some() {
            let (rows, open) = p.render_region(d, h.start, h.end, self.continued);
            let (number, joined) = self.replacement.unwrap_or((self.number, false));
            let n = rows.len();
            for (i, (k, text)) in rows.into_iter().enumerate() {
                p.header();
                if !joined || i != 0 { p.prefix(number + k, b':'); }
                p.out.extend_from_slice(&text);
                if !open || i + 1 < n { p.out.push(b'\n'); }
            }
            if opts.replace.is_some() && !opts.only_matching {
                self.replacement = Some((number + n as u64 - u64::from(open), open));
            } else if open {
                p.out.push(b'\n');
            }
        } else {
            for (i, line) in raw.split_inclusive(|&b| b == b'\n').enumerate() {
                p.print_line(line, 0, self.number + i as u64, true);
            }
        }
        self.number += lines;
        self.last_printed = self.number - 1;
        self.after = opts.after;
        self.bytes += raw.len() as u64;
    }
}
