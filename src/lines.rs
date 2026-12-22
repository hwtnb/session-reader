//! The records of a transcript: one JSON object per line.

use std::borrow::Cow;
use std::error::Error as StdError;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::json::parse_record;
use crate::text::trim;

/// What a transcript is read from.
pub enum Log {
    Plain(BufReader<File>),
    Packed(BufReader<Frames>),
}

impl Log {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| read_error(path, e))?;
        if path.extension().is_some_and(|ext| ext == "zst") {
            let frames = Frames::open(file).map_err(|e| read_error(path, e))?;
            Ok(Log::Packed(BufReader::with_capacity(128 * 1024, frames)))
        } else {
            Ok(Log::Plain(BufReader::with_capacity(1 << 20, file)))
        }
    }
}

impl Read for Log {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Log::Plain(file) => file.read(buffer),
            Log::Packed(frames) => frames.read(buffer),
        }
    }
}

impl BufRead for Log {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        match self {
            Log::Plain(file) => file.fill_buf(),
            Log::Packed(frames) => frames.fill_buf(),
        }
    }

    fn consume(&mut self, amount: usize) {
        match self {
            Log::Plain(file) => file.consume(amount),
            Log::Packed(frames) => frames.consume(amount),
        }
    }
}

/// `StreamingDecoder` reads one frame. Keep the buffered source across frame
/// boundaries, including empty frames and records split between frames.
pub struct Frames(Option<StreamingDecoder<BufReader<File>, Box<FrameDecoder>>>);

impl Frames {
    fn open(file: File) -> io::Result<Self> {
        let mut source = BufReader::new(file);
        if Self::first_byte(&mut source)?.is_none() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Self::next_frame(source, Box::default())
    }

    fn first_byte(source: &mut BufReader<File>) -> io::Result<Option<u8>> {
        loop {
            match source.fill_buf() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => return result.map(|bytes| bytes.first().copied()),
            }
        }
    }

    fn next_frame(mut source: BufReader<File>, mut decoder: Box<FrameDecoder>) -> io::Result<Self> {
        loop {
            match Self::first_byte(&mut source)? {
                None => return Ok(Self(None)),
                // Skippable magic numbers are 0x184D2A50 through 0x184D2A5F,
                // little-endian. Leave ordinary frame headers for the decoder.
                Some(0x50..=0x5f) => {}
                Some(_) => {
                    let frame = StreamingDecoder::new_with_decoder(source, decoder)
                        .map_err(io::Error::other)?;
                    return Ok(Self(Some(frame)));
                }
            }
            // Borrow the source so a SkipFrame result leaves its payload readable.
            let length = match decoder.init(&mut source) {
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => u64::from(length),
                Err(error) => return Err(io::Error::other(error)),
                Ok(()) => return Err(io::ErrorKind::InvalidData.into()),
            };
            let skipped = io::copy(&mut source.by_ref().take(length), &mut io::sink())?;
            if skipped != length {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
    }
}

impl Read for Frames {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(frame) = self.0.as_mut() {
            let count = frame.read(buf)?;
            if count != 0 || buf.is_empty() {
                return Ok(count);
            }
            // The calculated checksum covers all bytes delivered by this frame.
            if let Some(expected) = frame.decoder.get_checksum_from_data()
                && frame.decoder.get_calculated_checksum() != Some(expected)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let (source, decoder) = self.0.take().unwrap().into_parts();
            *self = Self::next_frame(source, decoder)?;
        }
        Ok(0)
    }
}

/// A truncated frame is damaged; an OS read failure, even inside the decoder,
/// means the file itself could not be read.
fn read_error(path: &Path, error: io::Error) -> Error {
    if crate::files::too_many_open_files(&error) {
        return Error::OpenFileLimit(path.to_path_buf());
    }
    if error.kind() == io::ErrorKind::InvalidData && error.raw_os_error().is_none() {
        return Error::Damaged(path.to_path_buf());
    }
    if let Some(frame) = error
        .get_ref()
        .and_then(|e| e.downcast_ref::<FrameDecoderError>())
    {
        let mut cause = frame.source();
        while let Some(e) = cause {
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.raw_os_error().is_some())
            {
                return Error::Unreadable(path.to_path_buf());
            }
            cause = e.source();
        }
        return Error::Damaged(path.to_path_buf());
    }
    Error::Unreadable(path.to_path_buf())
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
            Log::Packed(mut frames) => io::copy(&mut frames, &mut io::sink())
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

        // The decoder wraps the same file error while reading a frame header.
        let path = Path::new("some.jsonl.zst");
        let error = StreamingDecoder::new(Failing).err().unwrap();
        assert!(
            matches!(read_error(path, io::Error::other(error)), Error::Unreadable(at) if at == path)
        );
    }
}
