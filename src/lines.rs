//! The records of a transcript: one JSON object per line.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Cursor, Read};
use std::path::{Path, PathBuf};

use ruzstd::decoding::StreamingDecoder;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::json::parse_record;
use crate::text::trim;

/// What a transcript is read from.
pub enum Log {
    Plain(BufReader<File>),
    /// A compressed one, decompressed.
    Unpacked(Cursor<Vec<u8>>),
}

impl Log {
    fn open(path: &Path) -> Result<Self> {
        let unreadable = |_| Error::Unreadable(path.to_path_buf());
        if path.extension().is_some_and(|ext| ext == "zst") {
            let packed = fs::read(path).map_err(unreadable)?;
            let unpacked = unpack(&packed).ok_or_else(|| Error::Damaged(path.to_path_buf()))?;
            Ok(Log::Unpacked(Cursor::new(unpacked)))
        } else {
            let file = File::open(path).map_err(unreadable)?;
            Ok(Log::Plain(BufReader::with_capacity(1 << 20, file)))
        }
    }
}

impl Read for Log {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Log::Plain(file) => file.read(buffer),
            Log::Unpacked(bytes) => bytes.read(buffer),
        }
    }
}

impl BufRead for Log {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        match self {
            Log::Plain(file) => file.fill_buf(),
            Log::Unpacked(bytes) => bytes.fill_buf(),
        }
    }

    fn consume(&mut self, amount: usize) {
        match self {
            Log::Plain(file) => file.consume(amount),
            Log::Unpacked(bytes) => bytes.consume(amount),
        }
    }
}

/// Every frame of zstd data, or `None` when it is damaged or empty.
/// `StreamingDecoder` stops after one frame.
fn unpack(mut packed: &[u8]) -> Option<Vec<u8>> {
    if packed.is_empty() {
        return None;
    }
    let mut unpacked = Vec::new();
    while !packed.is_empty() {
        let mut decoder = StreamingDecoder::new(&mut packed).ok()?;
        decoder.read_to_end(&mut unpacked).ok()?;
    }
    Some(unpacked)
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
}

impl<R: BufRead> JsonLines<R> {
    fn new(reader: R, path: &Path) -> Self {
        Self {
            reader,
            path: path.to_path_buf(),
            buffer: Vec::new(),
        }
    }
}

impl<R: BufRead> Iterator for JsonLines<R> {
    type Item = Result<Map<String, Value>>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.buffer.clear();
            match self.reader.read_until(b'\n', &mut self.buffer) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(_) => return Some(Err(Error::Unreadable(self.path.clone()))),
            }
            let text = String::from_utf8_lossy(&self.buffer);
            let line = trim(&text);
            if line.is_empty() {
                continue;
            }
            if let Some(map) = parse_record(line) {
                return Some(Ok(map));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_read_is_not_the_end_of_the_transcript() {
        struct Failing;
        impl Read for Failing {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("device error"))
            }
        }
        let good = Cursor::new(b"{\"a\": 1}\n".to_vec());
        let path = Path::new("some.jsonl");
        let mut lines = JsonLines::new(BufReader::new(good.chain(Failing)), path);
        assert!(lines.next().unwrap().is_ok());
        assert!(matches!(lines.next(), Some(Err(Error::Unreadable(at))) if at == path));
        // The two kinds of log read alike.
        let mut unpacked =
            JsonLines::new(Log::Unpacked(Cursor::new(b"x\n{\"b\": 2}".to_vec())), path);
        assert_eq!(unpacked.next().unwrap().unwrap()["b"], 2);
        assert!(unpacked.next().is_none());
    }
}
