use super::{count_output, file_output, search, transcode, visit_lines, Data, Opts, Printer, Regex, CHUNK};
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
}

impl Stream<'_> {
    fn gap(&mut self, data: &[u8], mut offset: u64) {
        let o = self.printer.o;
        if o.before == 0 && self.after == 0 {
            if o.line_number || o.json || o.after != 0 {
                self.number += memchr::memchr_iter(b'\n', data).count() as u64;
            }
            return;
        }
        for raw in data.split_inclusive(|&b| b == b'\n') {
            let line = raw.strip_suffix(b"\n").unwrap_or(raw);
            if self.after != 0 {
                self.printer.print_line(line, offset, self.number, false);
                self.last_printed = self.number;
                self.after -= 1;
            } else if o.before != 0 {
                let mut buf = if self.before.len() == o.before {
                    self.before.pop_front().unwrap().1
                } else {
                    Vec::new()
                };
                buf.clear();
                buf.extend_from_slice(line);
                self.before.push_back((offset, buf));
            }
            self.number += 1;
            offset += raw.len() as u64;
        }
    }

    fn matched(&mut self, line: &[u8], offset: u64) {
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
        self.printer.print_line(line, offset, self.number, true);
        self.last_printed = self.number;
        self.number += 1;
        self.after = o.after;
    }

    // Each block ends at a newline, except the last block at EOF.
    fn block(&mut self, opts: &mut Opts, data: &[u8]) -> bool {
        let summary = opts.quiet || opts.files_only || opts.count;
        let re = self.printer.re;
        let mut scan = re.line_scan(data);
        let first = scan.as_mut().and_then(|s| s.next_at(data, 0));
        let mut at = 0;
        let n = visit_lines(opts, re, data, scan, first, |h| {
            if !summary {
                self.gap(&data[at..h.start], self.bytes + at as u64);
                self.matched(&data[h.start..h.end], self.bytes + h.start as u64);
                at = (h.end + 1).min(data.len());
            }
        });
        if !summary {
            self.gap(&data[at..], self.bytes + at as u64);
        }
        self.bytes += data.len() as u64;
        self.hits += n;
        if let Some(left) = &mut opts.max_count {
            *left -= n;
            return *left == 0 && self.after == 0;
        }
        false
    }
}

pub fn stream(
    o: &Opts, re: &Regex, path: Option<&[u8]>, mut input: impl Read, mut output: impl Write,
) -> io::Result<bool> {
    if o.max_count == Some(0) {
        return Ok(false);
    }
    if re.multiline {
        // A match can extend arbitrarily far beyond a line boundary.
        let mut raw = Vec::new();
        input.read_to_end(&mut raw)?;
        let (buf, hit) = search(o, re, &transcode(o, Data::Owned(raw)), path);
        output.write_all(&buf)?;
        output.flush()?;
        return Ok(hit);
    }
    let mut opts = o.clone();
    if o.quiet || o.files_only {
        opts.max_count = Some(1);
    }
    let mut state = Stream {
        printer: Printer { o, re, path, out: Vec::new(), header_done: false },
        before: VecDeque::new(),
        after: 0,
        last_printed: 0,
        number: 1,
        bytes: 0,
        hits: 0,
    };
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
        if !o.text && memchr::memchr(0, bytes).is_some() {
            break;
        }
        let end = if eof {
            bytes.len()
        } else if let Some(i) = memchr::memrchr(b'\n', bytes) {
            i + 1
        } else {
            partial.extend_from_slice(bytes);
            continue;
        };
        let block = if partial.is_empty() {
            &bytes[..end]
        } else {
            partial.extend_from_slice(&bytes[..end]);
            &partial[..]
        };
        let done = state.block(&mut opts, block);
        let out = &mut state.printer.out;
        if !out.is_empty() {
            output.write_all(out)?;
            output.flush()?;
            out.clear();
        }
        if done || eof {
            break;
        }
        partial.clear();
        partial.extend_from_slice(&bytes[end..]);
    }
    let hit = state.hits > 0;
    if !o.quiet {
        if o.files_only {
            if hit {
                output.write_all(&file_output(o, path))?;
            }
        } else if o.count {
            output.write_all(&count_output(o, path, state.hits).0)?;
        } else if o.json && hit {
            state.printer.json_end(state.bytes, state.hits);
            output.write_all(&state.printer.out)?;
        }
        output.flush()?;
    }
    Ok(hit)
}

#[cfg(test)]
mod tests {
    use super::*;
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
            assert_eq!((out, hit), want, "read size {size}");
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
