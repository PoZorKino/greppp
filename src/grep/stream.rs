use super::{count_output, file_output, visit_lines, Hit, Opts, Printer, Regex, SearchMode, CHUNK};
mod multiline;
use std::collections::VecDeque;
use std::io::{self, Read, Write};

// Keep the same line matcher and printer as file searches. Only a partial line
// and unprinted before-context need to survive across reads.
struct Stream<'a> {
    printer: Printer<'a>,
    before: VecDeque<(u64, Vec<u8>)>,
    after: usize,
    last_printed: u64,
    number: u64,
    bytes: u64,
    hits: u64,
    matches: u64,
    replacement: Option<(u64, bool)>,
    continued: bool,
}

fn limited_anchors(re: &Regex, data: &[u8], limit: u64, mut emit: impl FnMut(Hit)) -> (u64, u64) {
    let mut lines = 0;
    let mut consumed = 0;
    let mut start = 0;
    for raw in data.split_inclusive(|&b| b == b'\n') {
        let line = raw.strip_suffix(b"\n").unwrap_or(raw);
        let mut pos = 0;
        while pos <= line.len() {
            let Some((s, e)) = re.find_at(&line[pos..], 0) else { break };
            if pos == 0 {
                emit(Hit { start, end: start + line.len() });
                lines += 1;
            }
            consumed += 1;
            if consumed == limit { return (lines, consumed); }
            pos += e + usize::from(s == e);
        }
        start += raw.len();
    }
    (lines, consumed)
}

impl<'a> Stream<'a> {
    fn new(o: &'a Opts, re: &'a Regex, path: Option<&'a [u8]>) -> (Self, Opts) {
        let mut opts = o.clone();
        if (o.quiet || o.files_only) && o.max_count != Some(0) {
            opts.max_count = Some(1);
        }
        let state = Self {
            printer: Printer { o, re, path, out: Vec::new(), header_done: false },
            before: VecDeque::new(),
            after: 0,
            last_printed: 0,
            number: 1,
            bytes: 0,
            hits: 0,
            matches: 0,
            replacement: None,
            continued: false,
        };
        (state, opts)
    }

    fn close_replacement(&mut self) {
        if let Some((_, true)) = self.replacement.take() {
            self.printer.out.push(b'\n');
        }
    }

    fn gap(&mut self, data: &[u8], mut offset: u64) {
        if !data.is_empty() {
            self.close_replacement();
        }
        let o = self.printer.o;
        if o.before == 0 && self.after == 0 {
            if o.line_number || o.json || o.after != 0 || o.only_matching {
                self.number += memchr::memchr_iter(b'\n', data).count() as u64;
            }
            return;
        }
        for raw in data.split_inclusive(|&b| b == b'\n') {
            if self.after != 0 {
                self.printer.print_line(raw, offset, self.number, false);
                self.last_printed = self.number;
                self.after -= 1;
            } else if o.before != 0 {
                let mut buf = if self.before.len() == o.before {
                    self.before.pop_front().unwrap().1
                } else {
                    Vec::new()
                };
                buf.clear();
                buf.extend_from_slice(raw);
                self.before.push_back((offset, buf));
            }
            self.number += 1;
            offset += raw.len() as u64;
        }
    }

    fn print_before(&mut self) {
        let o = self.printer.o;
        let first = self.number - self.before.len() as u64;
        if self.last_printed == 0 && o.json {
            self.printer.json_begin();
        } else if self.last_printed != 0 && first > self.last_printed + 1
            && (o.before != 0 || o.after != 0) && !o.json
        {
            self.printer.out.extend_from_slice(b"--\n");
        }
        for (i, (off, text)) in self.before.drain(..).enumerate() {
            self.printer.print_line(&text, off, first + i as u64, false);
        }
    }

    fn matched(&mut self, line: &[u8], offset: u64) {
        let o = self.printer.o;
        self.print_before();
        if self.printer.re.mode == SearchMode::Anchored && o.only_matching && !o.invert && !o.json {
            let adjacent = self.last_printed != 0 && self.last_printed + 1 == self.number && self.after == o.after;
            self.printer.print_matches(line, self.number, !adjacent);
        } else {
            self.printer.print_line(line, offset, self.number, true);
        }
        self.last_printed = self.number;
        self.number += 1;
        self.after = o.after;
    }

    // Each block ends at a newline, except the last block at EOF.
    fn block(&mut self, opts: &mut Opts, data: &[u8]) -> bool {
        let summary = opts.quiet || opts.files_only || opts.count;
        let re = self.printer.re;
        let count = opts.count && !opts.quiet && !opts.files_only;
        if count && opts.max_count.is_none() {
            if let Some((lines, matches)) = re.fast_counts(data, opts.invert) {
                self.hits += lines;
                self.matches += matches;
                return false;
            }
        }
        let count_spans = count && !opts.invert && re.count_spans();
        let mut at = 0;
        let emit = |h: Hit| {
            if count_spans {
                let mut matches = 0;
                self.printer.spans(&data[h.start..h.end], h.end < data.len(), |_, _, _, _| matches += 1);
                self.matches += matches;
            } else if !summary {
                self.gap(&data[at..h.start], self.bytes + at as u64);
                at = (h.end + 1).min(data.len());
                self.matched(&data[h.start..at], self.bytes + h.start as u64);
            }
        };
        let (n, consumed) = match opts.max_count {
            Some(limit) if limit > 1 && !opts.invert && re.mode == SearchMode::Anchored => {
                limited_anchors(re, data, limit, emit)
            }
            _ => {
                let mut scan = re.line_scan(data);
                let first = scan.as_mut().and_then(|s| s.next_at(data, 0));
                let n = visit_lines(opts, re, data, scan, first, emit);
                (n, n)
            }
        };
        self.hits += n;
        if !count_spans {
            self.matches += n;
        }
        let limited = opts.max_count == Some(consumed);
        if let Some(left) = &mut opts.max_count {
            *left -= consumed;
        }
        if !summary {
            let end = if !limited {
                data.len()
            } else if self.after == 0 {
                at
            } else {
                memchr::memchr_iter(b'\n', &data[at..]).nth(self.after - 1)
                    .map_or(data.len(), |i| at + i + 1)
            };
            self.gap(&data[at..end], self.bytes + at as u64);
            self.bytes += end as u64;
        }
        limited && self.after == 0
    }

    fn finish(&mut self, limited: bool) -> bool {
        self.close_replacement();
        let o = self.printer.o;
        let hit = self.hits != 0;
        if o.quiet {
            return hit;
        }
        if o.files_only {
            if hit {
                self.printer.out = file_output(o, self.printer.path);
            }
        } else if o.count {
            self.printer.out = count_output(o, self.printer.path, self.matches.max(u64::from(hit))).0;
        } else if o.json {
            if hit {
                self.printer.json_end(self.bytes, self.hits);
            }
        } else if self.printer.re.mode == SearchMode::Anchored && !limited && !o.invert
            && self.before.back().is_some_and(|(_, raw)| raw.ends_with(b"\n"))
            && self.printer.re.is_match(b"")
        {
            self.print_before();
        }
        hit
    }
}

pub(super) fn search_anchored(o: &Opts, re: &Regex, data: &[u8], path: Option<&[u8]>) -> (Vec<u8>, bool) {
    let (mut state, mut opts) = Stream::new(o, re, path);
    state.block(&mut opts, data);
    let hit = state.finish(opts.max_count == Some(0));
    (state.printer.out, hit)
}

pub fn stream(
    o: &Opts, re: &Regex, path: Option<&[u8]>, mut input: impl Read, mut output: impl Write,
) -> io::Result<bool> {
    if o.max_count == Some(0) {
        return Ok(false);
    }
    let immediate = re.mode == SearchMode::Multiline && !o.invert && (o.quiet || o.files_only);
    let mut multiline = (re.mode == SearchMode::Multiline).then(|| multiline::Multiline::new(re));
    let (mut state, mut opts) = Stream::new(o, re, path);
    let mut partial = Vec::new();
    let mut buf = vec![0; CHUNK];
    let mut decoder = o.encoding.map(|enc| enc.new_decoder());
    let mut decoded = String::new();
    let mut start = true;
    let mut pending = 0;
    loop {
        let n = match input.read(&mut buf[pending..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        let eof = n == 0;
        let mut bytes = &buf[..pending + n];
        pending = 0;
        if start && decoder.is_none() {
            // Wait only on a partial BOM, never on a short complete line.
            if !eof && matches!(bytes, [0xff] | [0xfe] | [0xef] | [0xef, 0xbb]) {
                pending = bytes.len();
                continue;
            }
            if let Some((enc, len)) = encoding_rs::Encoding::for_bom(bytes) {
                bytes = &bytes[len..];
                if enc != encoding_rs::UTF_8 {
                    decoder = Some(enc.new_decoder_without_bom_handling());
                }
            }
        }
        start = false;
        if let Some(dec) = &mut decoder {
            decoded.clear();
            decoded.reserve(dec.max_utf8_buffer_length(bytes.len()).unwrap());
            let (result, _, _) = dec.decode_to_string(bytes, &mut decoded, eof);
            debug_assert_eq!(result, encoding_rs::CoderResult::InputEmpty);
            bytes = decoded.as_bytes();
        }
        let binary = if o.text { None } else { memchr::memchr(0, bytes) };
        let end = if let Some(zero) = binary {
            memchr::memrchr(b'\n', &bytes[..zero]).map_or(0, |i| i + 1)
        } else if eof || immediate {
            bytes.len()
        } else if let Some(i) = memchr::memrchr(b'\n', bytes) {
            i + 1
        } else {
            partial.extend_from_slice(bytes);
            continue;
        };
        let block = if binary.is_some() && end == 0 {
            &[][..]
        } else if partial.is_empty() {
            &bytes[..end]
        } else {
            partial.extend_from_slice(&bytes[..end]);
            &partial[..]
        };
        let done = match &mut multiline {
            Some(m) => m.feed(&mut state, &mut opts, block, eof || binary.is_some()),
            None => state.block(&mut opts, block),
        };
        let out = &mut state.printer.out;
        if !out.is_empty() {
            output.write_all(out)?;
            output.flush()?;
            out.clear();
        }
        if done || eof || binary.is_some() {
            break;
        }
        partial.clear();
        partial.extend_from_slice(&bytes[end..]);
    }
    let hit = state.finish(opts.max_count == Some(0));
    output.write_all(&state.printer.out)?;
    output.flush()?;
    Ok(hit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Data, search, transcode};
    use crate::engine::Flags;

    struct Chunks<'a>(&'a [u8], usize);

    impl Read for Chunks<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.1);
            self.0.read(&mut buf[..n])
        }
    }

    fn check(o: &Opts, re: &Regex, input: &[u8], sizes: &[usize]) {
        let name = Some(&b"<stdin>"[..]);
        let want = search(o, re, &transcode(o, Data::Owned(input.to_vec())), name);
        for &size in sizes {
            let mut out = Vec::new();
            let hit = stream(o, re, name, Chunks(input, size), &mut out).unwrap();
            assert_eq!((out, hit), want, "read size {size}, {:?}, invert={}, count={}, only={}, replace={}", re.ast, o.invert, o.count, o.only_matching, o.replace.is_some());
        }
    }

    #[test]
    fn ordered_matches_keep_overlapping_delimiters() {
        let flags = Flags { multiline: true, ..Flags::default() };
        let base = Opts { multiline: true, line_number: true, ..Opts::default() };
        for (pattern, input) in [
            (r"(?s)start.*finish\nfinish\n", b"start\nfinish\nfinish\nfinish\nother\n".as_slice()),
            (r"(?s)start.*finish", b"start\nfinish\n\xffstart\nfinish\n"),
            (r"(?s)start.*?finish", b"start\n\xff\nfinish\nstart\nfinish"),
            (r"(?s)é.*?東京", "é\n東京\né\n東京".as_bytes()),
        ] {
            let re = Regex::new(pattern, flags).unwrap();
            for opts in [
                base.clone(),
                Opts { count: true, ..base.clone() },
                Opts { only_matching: true, ..base.clone() },
                Opts { replace: Some(b"Z".to_vec()), ..base.clone() },
            ] {
                check(&opts, &re, input, &[1, 3, 5, 7, 19, 20, 64]);
            }
        }
    }

    #[test]
    fn multiline_discards_settled_input() {
        let flags = Flags { multiline: true, ..Flags::default() };
        for (pattern, count) in [
            (r"foo\nbar", false), (r"\Afoo", false), (r"bar\n\z", false),
            (r"(?s)foo.*bar", false), (r"(?s)foo.*never", true),
        ] {
            let re = Regex::new(pattern, flags).unwrap();
            let opts = Opts { multiline: true, count, ..Opts::default() };
            let (mut state, mut remaining) = Stream::new(&opts, &re, None);
            let mut m = multiline::Multiline::new(&re);
            let block = b"foo\nbar\n".repeat(64);
            for _ in 0..64 {
                assert!(!m.feed(&mut state, &mut remaining, &block, false));
                assert!(m.buffered() < 32, "{pattern} retained {} bytes", m.buffered());
                state.printer.out.clear();
            }
        }
    }

    #[test]
    fn end_assertion_only_accepts_the_last_candidate() {
        let flags = Flags { multiline: true, ..Flags::default() };
        let re = Regex::new(r"foo\nbar\n\z", flags).unwrap();
        let opts = Opts { multiline: true, line_number: true, ..Opts::default() };
        let (mut state, mut remaining) = Stream::new(&opts, &re, None);
        let mut m = multiline::Multiline::new(&re);
        for block in [b"foo\nbar\n".as_slice(), b"skip\nfoo\n", b"bar\n"] {
            assert!(!m.feed(&mut state, &mut remaining, block, false));
            assert!(state.printer.out.is_empty());
        }
        assert!(m.feed(&mut state, &mut remaining, b"", true));
        assert_eq!(state.printer.out, b"4:foo\n5:bar\n");
    }

    #[test]
    fn multiline_decoding_and_positions() {
        let flags = Flags { multiline: true, ..Flags::default() };
        let re = Regex::new(r"hé\n🍊", flags).unwrap();
        let opts = Opts { multiline: true, json: true, ..Opts::default() };
        let text = "\u{feff}one\nhé\n🍊\nother\nhé\n🍊";
        let wide: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for data in [text.as_bytes(), &wide] {
            check(&opts, &re, data, &[1, 3, 4, 7]);
            let quiet = Opts { quiet: true, multiline: true, ..Opts::default() };
            check(&quiet, &re, data, &[1, 2, 3, 5]);
        }
    }

    #[test]
    fn multiline_across_reads() {
        let flags = Flags { multiline: true, ..Flags::default() };
        let base = Opts { multiline: true, line_number: true, ..Opts::default() };
        let data = "first\nfoo\nbar\nfoo\nbar\n\nother\nfoo\nβ\nlast".as_bytes();
        for pattern in [
            r"foo\nbar", r"(?s)foo.*?bar", r"(?s)foo.*bar", r"\nbar", r"foo\s+bar", r"\s+",
            r"(?s:foo.{1,5}bar)", r"(foo)\n(bar)", r"(?s).", r"foo\nbar|foo", r"foo|bar\z",
            r"\Afirst", r"\Afirst\nfoo", r"\A", r"\z", r"last\z", r"\Afoo|last\z",
            r"(?s)β.*", r"foo\n\p{L}+", r"(?s)\bfoo.*?\blast\b", r"(?s)foo.*nope",
        ] {
            let re = Regex::new(pattern, flags).unwrap();
            for o in [
                base.clone(),
                Opts { before: 1, after: 2, ..base.clone() },
                Opts { count: true, ..base.clone() },
                Opts { invert: true, ..base.clone() },
                Opts { max_count: Some(1), after: 1, ..base.clone() },
                Opts { only_matching: true, ..base.clone() },
                Opts { replace: Some(b"<$1>".to_vec()), ..base.clone() },
            ] {
                check(&o, &re, data, &[1, 2, 5, 8, 13, 64]);
            }
        }
    }

    #[test]
    fn multiline_backrefs_and_lookarounds() {
        let flags = Flags { multiline: true, pcre: true, ..Flags::default() };
        let data = b"one\nfoo\nfoo\nother\nfoo\nbar\nfoo\nlast\n";
        for pattern in [r"(foo)\n\1", r"foo(?=\nbar)", r"foo(?!\nbar)", r"(?<=foo\n)bar", r"(?s)(?>foo.*?bar)\nfoo"] {
            let re = Regex::new(pattern, flags).unwrap();
            let o = Opts { multiline: true, line_number: true, ..Opts::default() };
            check(&o, &re, data, &[1, 3, 7, 64]);
        }
    }

    #[test]
    fn anchored_search_is_independent_of_read_size() {
        let flags = Flags { multiline: true, ..Flags::default() };
        let base = Opts { multiline: true, line_number: true, ..Opts::default() };
        for pattern in ["^", "$", "^$", "^|$", "^a*", "a*$", "^(a+)?$"] {
            let re = Regex::new(pattern, flags).unwrap();
            for input in ["a\n\né\nabc\n\nlast", "aaa\n\nlast\n", "a", "\n", ""] {
                for o in [
                    base.clone(),
                    Opts { before: 2, after: 1, ..base.clone() },
                    Opts { count: true, ..base.clone() },
                    Opts { count: true, invert: true, ..base.clone() },
                    Opts { max_count: Some(2), after: 2, ..base.clone() },
                    Opts { only_matching: true, ..base.clone() },
                    Opts { json: true, ..base.clone() },
                    Opts { replace: Some(b"<$1>".to_vec()), ..base.clone() },
                ] {
                    check(&o, &re, input.as_bytes(), &[1, 2, 3, 5, 64]);
                }
            }
        }
    }

    #[test]
    fn binary_cut_keeps_complete_lines_across_reads() {
        let re = Regex::new("hit", Flags::default()).unwrap();
        let input = b"ok\nhit\nhit\0here\nhit\n";
        let base = Opts { line_number: true, ..Opts::default() };
        for size in 1..=input.len() {
            for (opts, expected) in [
                (base.clone(), &b"2:hit\n"[..]),
                (Opts { count: true, ..base.clone() }, b"1\n"),
                (Opts { before: 1, after: 1, ..base.clone() }, b"1-ok\n2:hit\n"),
                (Opts { text: true, ..base.clone() }, b"2:hit\n3:hit\0here\n4:hit\n"),
            ] {
                let mut out = Vec::new();
                assert!(stream(&opts, &re, None, Chunks(input, size), &mut out).unwrap());
                assert_eq!(out, expected, "read size {size}");
            }
        }
    }

    #[test]
    fn json_limit_counts_only_consumed_lines() {
        let re = Regex::new("hit", Flags::default()).unwrap();
        let opts = Opts { json: true, max_count: Some(1), after: 1, ..Opts::default() };
        let input = b"hit\nnext\nignored\nhit\n";
        let want = search(&opts, &re, &input[..9], None).0;
        for size in 1..=input.len() {
            let mut out = Vec::new();
            assert!(stream(&opts, &re, None, Chunks(input, size), &mut out).unwrap());
            assert_eq!(out, want, "read size {size}");
        }
    }

    #[test]
    fn matches_file_output_across_reads() {
        let re = Regex::new(r"(hit)([0-9])", Flags::default()).unwrap();
        let data = "first\n\nhit1 hit2\nhit3\nx\nhit4\nskip\nskip\nskip\nskip\né\nhit5".as_bytes();
        let base = Opts { line_number: true, ..Opts::default() };
        let context = Opts { before: 2, after: 1, ..base.clone() };
        for o in [
            base.clone(),
            context.clone(),
            Opts { json: true, ..context.clone() },
            Opts { heading: true, color: true, ..context.clone() },
            Opts { max_count: Some(2), ..context.clone() },
            Opts { invert: true, ..context },
            Opts { only_matching: true, replace: Some(b"<$2>".to_vec()), ..base.clone() },
            Opts { count: true, max_count: Some(3), ..base },
        ] {
            check(&o, &re, data, &[1, 2, 5, 11, 64]);
        }
    }

    #[test]
    fn split_boms_codepoints_and_long_lines() {
        let re = Regex::new("hé", Flags::default()).unwrap();
        let o = Opts { line_number: true, ..Opts::default() };
        let text = "\u{feff}other\nhé🍊\nhé";
        check(&o, &re, text.as_bytes(), &[1, 2, 3]);
        let wide: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        check(&o, &re, &wide, &[1, 3, 5]);
        check(&Opts { encoding: Some(encoding_rs::WINDOWS_1252), ..o.clone() }, &re, b"a\nh\xe9\n", &[1]);
        let mut long = vec![b'x'; CHUNK * 3];
        long.extend_from_slice("hé\nhé".as_bytes());
        check(&o, &re, &long, &[4096, CHUNK]);
    }
}
