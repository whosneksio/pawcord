//! Gateway compression. Each direction of a connection is one compressed stream, in which every message
//! may refer back to earlier ones. Phoenix therefore gets a stream of our own: a message that is dropped
//! never enters it, one that is added does, and the stream stays whole either way.

use std::io;

use flate2::{Compress, Compression as Level, Decompress, FlushCompress, FlushDecompress, Status};
use zstd::stream::raw::{Decoder as ZstdDecoder, Encoder as ZstdEncoder, Operation, OutBuffer};

/// Larger than any READY, small enough to stop a decompression bomb.
const MAX_MESSAGE: usize = 256 << 20;
const CHUNK: usize = 32 << 10;
/// What a zlib sync flush ends with, and so every whole message.
const ZLIB_SUFFIX: [u8; 4] = [0x00, 0x00, 0xff, 0xff];
/// The stream only crosses the loopback device, so speed matters more than size.
const ZSTD_LEVEL: i32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("bad zlib stream: {0}")]
    Zlib(String),
    #[error("bad zstd stream: {0}")]
    Zstd(#[from] io::Error),
    #[error("a gateway message is larger than {} MiB", MAX_MESSAGE >> 20)]
    TooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Zlib,
    Zstd,
}

impl Compression {
    /// From the `compress` parameter of the gateway's address. `None` if it is one we don't know.
    pub fn from_query(value: Option<&str>) -> Option<Self> {
        match value {
            None => Some(Self::None),
            Some("zlib-stream") => Some(Self::Zlib),
            Some("zstd-stream") => Some(Self::Zstd),
            Some(_) => None,
        }
    }
}

pub enum StreamDecoder {
    None,
    Zlib {
        stream: Decompress,
        pending: Vec<u8>,
    },
    Zstd(ZstdDecoder<'static>),
}

impl StreamDecoder {
    pub fn new(compression: Compression) -> Result<Self, CodecError> {
        Ok(match compression {
            Compression::None => Self::None,
            Compression::Zlib => Self::Zlib {
                stream: Decompress::new(true),
                pending: Vec::new(),
            },
            Compression::Zstd => Self::Zstd(ZstdDecoder::new()?),
        })
    }

    /// `None` while the message is not complete yet.
    pub fn decode(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, CodecError> {
        match self {
            Self::None => Ok(Some(frame.to_vec())),
            Self::Zlib { stream, pending } => {
                if pending.len() + frame.len() > MAX_MESSAGE {
                    return Err(CodecError::TooLarge);
                }
                pending.extend_from_slice(frame);
                if !pending.ends_with(&ZLIB_SUFFIX) {
                    return Ok(None);
                }
                let input = std::mem::take(pending);
                inflate(stream, &input).map(Some)
            }
            Self::Zstd(stream) => {
                let out = unzstd(stream, frame)?;
                Ok((!out.is_empty()).then_some(out))
            }
        }
    }
}

fn inflate(stream: &mut Decompress, mut input: &[u8]) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    loop {
        if out.len() > MAX_MESSAGE {
            return Err(CodecError::TooLarge);
        }
        out.reserve(CHUNK.max(input.len() * 4));
        let before = stream.total_in();
        let status = stream
            .decompress_vec(input, &mut out, FlushDecompress::Sync)
            .map_err(|error| CodecError::Zlib(error.to_string()))?;
        input = &input[(stream.total_in() - before) as usize..];
        // Room left in the output means that nothing more is waiting inside the stream.
        if out.len() < out.capacity() {
            return match status {
                _ if input.is_empty() => Ok(out),
                Status::StreamEnd => Err(CodecError::Zlib("the stream ended".into())),
                _ => Err(CodecError::Zlib("data after a complete message".into())),
            };
        }
    }
}

fn unzstd(stream: &mut ZstdDecoder<'static>, mut input: &[u8]) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    loop {
        let start = out.len();
        if start > MAX_MESSAGE {
            return Err(CodecError::TooLarge);
        }
        out.resize(start + CHUNK.max(input.len() * 4), 0);
        let status = stream.run_on_buffers(input, &mut out[start..])?;
        input = &input[status.bytes_read..];
        let room = start + status.bytes_written < out.len();
        out.truncate(start + status.bytes_written);
        if input.is_empty() && room {
            return Ok(out);
        }
        if status.bytes_read == 0 && status.bytes_written == 0 {
            return Err(io::Error::other("the stream makes no progress").into());
        }
    }
}

pub enum StreamEncoder {
    None,
    Zlib(Compress),
    Zstd(ZstdEncoder<'static>),
}

impl StreamEncoder {
    pub fn new(compression: Compression) -> Result<Self, CodecError> {
        Ok(match compression {
            Compression::None => Self::None,
            Compression::Zlib => Self::Zlib(Compress::new(Level::fast(), true)),
            Compression::Zstd => Self::Zstd(ZstdEncoder::new(ZSTD_LEVEL)?),
        })
    }

    /// One message, flushed so that Phoenix can read all of it now. The stream itself never ends.
    pub fn encode(&mut self, message: &[u8]) -> Result<Vec<u8>, CodecError> {
        match self {
            Self::None => Ok(message.to_vec()),
            Self::Zlib(stream) => deflate(stream, message),
            Self::Zstd(stream) => zstd_flushed(stream, message),
        }
    }
}

fn deflate(stream: &mut Compress, mut input: &[u8]) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    loop {
        out.reserve(CHUNK.max(input.len() / 4));
        let before = stream.total_in();
        stream
            .compress_vec(input, &mut out, FlushCompress::Sync)
            .map_err(|error| CodecError::Zlib(error.to_string()))?;
        input = &input[(stream.total_in() - before) as usize..];
        // zlib says to go on with the same flush until it leaves room in the output.
        if input.is_empty() && out.len() < out.capacity() {
            return Ok(out);
        }
    }
}

fn zstd_flushed(
    stream: &mut ZstdEncoder<'static>,
    mut input: &[u8],
) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::new();
    while !input.is_empty() {
        let start = out.len();
        out.resize(start + CHUNK.max(input.len() / 4), 0);
        let status = stream.run_on_buffers(input, &mut out[start..])?;
        input = &input[status.bytes_read..];
        out.truncate(start + status.bytes_written);
    }
    loop {
        let start = out.len();
        out.resize(start + CHUNK, 0);
        let mut buffer = OutBuffer::around(&mut out[start..]);
        let left = stream.flush(&mut buffer)?;
        let written = buffer.pos();
        out.truncate(start + written);
        if left == 0 {
            return Ok(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: [Compression; 2] = [Compression::Zlib, Compression::Zstd];

    /// Text that compresses across messages, with a part that doesn't compress at all.
    fn message(n: usize, size: usize) -> Vec<u8> {
        let mut state = n as u64 + 1;
        let mut out = format!(r#"{{"t":"MESSAGE_CREATE","s":{n},"op":0,"d":""#).into_bytes();
        while out.len() < size {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            out.extend_from_slice(format!("{:x} the same words again ", state >> 20).as_bytes());
        }
        out.extend_from_slice(br#""}"#);
        out
    }

    #[test]
    fn dropped_changed_and_added_messages_keep_the_stream_whole() {
        for compression in BOTH {
            let mut discord = StreamEncoder::new(compression).unwrap();
            let mut ours_in = StreamDecoder::new(compression).unwrap();
            let mut ours_out = StreamEncoder::new(compression).unwrap();
            let mut phoenix = StreamDecoder::new(compression).unwrap();
            for n in 0..300 {
                let sent = message(n, 40 + n * 13);
                let got = ours_in
                    .decode(&discord.encode(&sent).unwrap())
                    .unwrap()
                    .unwrap();
                assert_eq!(got, sent);
                let out: Vec<Vec<u8>> = match n % 4 {
                    0 => vec![],
                    1 => vec![b"changed".to_vec()],
                    2 => vec![got.clone(), b"added".to_vec()],
                    _ => vec![got],
                };
                for text in out {
                    let frame = ours_out.encode(&text).unwrap();
                    assert_eq!(
                        phoenix.decode(&frame).unwrap().unwrap(),
                        text,
                        "{compression:?} {n}"
                    );
                }
            }
        }
    }

    #[test]
    fn sizes_around_the_buffers() {
        for compression in BOTH {
            let mut encoder = StreamEncoder::new(compression).unwrap();
            let mut decoder = StreamDecoder::new(compression).unwrap();
            for size in [1, CHUNK - 1, CHUNK, CHUNK + 1, 4 * CHUNK, 5 << 20, 2] {
                for text in [vec![b'a'; size], message(size, size)] {
                    let frame = encoder.encode(&text).unwrap();
                    assert!(
                        decoder.decode(&frame).unwrap().unwrap() == text,
                        "{compression:?} {size}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_zlib_message_may_come_in_pieces() {
        let mut encoder = StreamEncoder::new(Compression::Zlib).unwrap();
        let mut decoder = StreamDecoder::new(Compression::Zlib).unwrap();
        for n in 0..5 {
            let text = message(n, 5000);
            let frame = encoder.encode(&text).unwrap();
            assert!(frame.ends_with(&ZLIB_SUFFIX));
            let (a, b) = frame.split_at(frame.len() / 2);
            assert_eq!(decoder.decode(a).unwrap(), None);
            assert_eq!(decoder.decode(b).unwrap().unwrap(), text);
        }
    }

    #[test]
    fn garbage_is_an_error() {
        for compression in BOTH {
            let mut decoder = StreamDecoder::new(compression).unwrap();
            assert!(
                decoder
                    .decode(b"certainly not compressed\x00\x00\xff\xff")
                    .is_err()
            );
        }
    }
}
