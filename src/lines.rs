//! The records of a transcript: one JSON object per line.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use zstd::Decoder;

use crate::error::{Error, Result};
use crate::json::parse_record;
use crate::text::trim;

/// What a transcript is read from.
pub enum Log {
    Plain(BufReader<File>),
    Packed(BufReader<Decoder<'static, BufReader<File>>>),
}

impl Log {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| read_error(path, e))?;
        if path.extension().is_some_and(|ext| ext == "zst") {
            let decoder = Decoder::new(file).map_err(|e| read_error(path, e))?;
            let size = Decoder::<BufReader<File>>::recommended_output_size();
            Ok(Log::Packed(BufReader::with_capacity(size, decoder)))
        } else {
            Ok(Log::Plain(BufReader::with_capacity(1 << 20, file)))
        }
    }
}

impl Read for Log {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Log::Plain(file) => file.read(buffer),
            Log::Packed(decoder) => decoder.read(buffer),
        }
    }
}

impl BufRead for Log {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        match self {
            Log::Plain(file) => file.fill_buf(),
            Log::Packed(decoder) => decoder.fill_buf(),
        }
    }

    fn consume(&mut self, amount: usize) {
        match self {
            Log::Plain(file) => file.consume(amount),
            Log::Packed(decoder) => decoder.consume(amount),
        }
    }
}

/// A truncated or malformed frame is damaged. An error of the OS, which the
/// decoder passes on as it is, means the file itself could not be read.
fn read_error(path: &Path, error: io::Error) -> Error {
    let path = path.to_path_buf();
    if crate::files::too_many_open_files(&error) {
        return Error::OpenFileLimit(path);
    }
    match error.kind() {
        io::ErrorKind::Other | io::ErrorKind::UnexpectedEof if error.raw_os_error().is_none() => {
            Error::Damaged(path)
        }
        _ => Error::Unreadable(path),
    }
}

/// The JSON objects of a transcript; any other line is skipped. A read that
/// fails part-way is an error, not the end of the transcript.
pub struct JsonLines<R> {
    reader: R,
    path: PathBuf,
    buffer: Vec<u8>,
}

impl JsonLines<Log> {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self::new(Log::open(path)?, path))
    }

    /// A caller that only needs a prefix must still report a damaged suffix.
    /// Decode the remaining frames without parsing more JSON.
    pub fn finish_prefix(self) -> Result<()> {
        match self.reader {
            Log::Plain(_) => Ok(()),
            Log::Packed(mut decoder) => io::copy(&mut decoder, &mut io::sink())
                .map(|_| ())
                .map_err(|e| read_error(&self.path, e)),
        }
    }
}

impl<R: BufRead> JsonLines<R> {
    fn new(reader: R, path: &Path) -> Self {
        Self {
            reader,
            path: path.to_path_buf(),
            buffer: Vec::new(),
        }
    }

    pub fn next_with<T>(&mut self, parse: impl Fn(&str) -> Option<T>) -> Option<Result<T>> {
        loop {
            let read = match self.reader.fill_buf() {
                Ok([]) => return None,
                Ok(read) => read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Some(Err(read_error(&self.path, e))),
            };
            let record = if let Some(end) = memchr::memchr(b'\n', read) {
                // The reader holds the whole line: parse it where it is.
                let record = parse_line(&read[..end], &parse);
                self.reader.consume(end + 1);
                record
            } else {
                self.buffer.clear();
                if let Err(e) = self.reader.read_until(b'\n', &mut self.buffer) {
                    return Some(Err(read_error(&self.path, e)));
                }
                parse_line(&self.buffer, &parse)
            };
            if let Some(record) = record {
                return Some(Ok(record));
            }
        }
    }
}

fn parse_line<T>(line: &[u8], parse: impl Fn(&str) -> Option<T>) -> Option<T> {
    // Almost every line is valid, which is much faster to check than to
    // convert with replacements.
    let text = match std::str::from_utf8(line) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => String::from_utf8_lossy(line),
    };
    Some(trim(&text))
        .filter(|line| !line.is_empty())
        .and_then(parse)
}

impl<R: BufRead> Iterator for JsonLines<R> {
    type Item = Result<Map<String, Value>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_with(parse_record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_the_same_whether_or_not_the_reader_holds_all_of_it() {
        let text = "{\"a\": 1}\r\n\n  \nnot json\n{\"b\": \"\u{8a2d}\u{8a08}\"}\n{\"c\": 3}";
        for capacity in [1, 2, 7, 9, 10, 11, 1000] {
            let reader = BufReader::with_capacity(capacity, text.as_bytes());
            let records: Vec<_> = JsonLines::new(reader, Path::new("some.jsonl"))
                .map(|record| Value::Object(record.unwrap()).to_string())
                .collect();
            assert_eq!(records, [r#"{"a":1}"#, r#"{"b":"設計"}"#, r#"{"c":3}"#]);
        }
    }

    #[test]
    fn a_failed_read_is_not_the_end_of_the_transcript() {
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(5))
            }
        }
        let good = io::Cursor::new(b"{\"a\": 1}\n".to_vec());
        let path = Path::new("some.jsonl");
        let mut lines = JsonLines::new(BufReader::new(good.chain(Failing)), path);
        assert!(lines.next().unwrap().is_ok());
        assert!(matches!(lines.next(), Some(Err(Error::Unreadable(at))) if at == path));

        // The decoder passes the same error on.
        let mut lines = JsonLines::new(BufReader::new(Decoder::new(Failing).unwrap()), path);
        assert!(matches!(lines.next(), Some(Err(Error::Unreadable(at))) if at == path));
    }
}
