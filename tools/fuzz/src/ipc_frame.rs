//! What a client sends to the daemon's socket: length-prefixed frames,
//! read with `read_frame`, and the session that `serve_connection`
//! drives over them.

use std::io::Cursor;

use vapor_ipc::{
    ErrorBody, FrameError, Response, ServeError, Service, StatusResponse, read_frame,
    serve_connection, write_frame,
};
use vapor_shared::constants::ipc::MAX_PAYLOAD_BYTES;

use crate::allocation;

/// The largest block that refusing a frame may take: room for an error,
/// never for the frame.
const REFUSAL_ALLOCATION_BYTES: usize = 1024;

const PREFIX_BYTES: usize = 4;

/// How the stream of frames ends.
#[derive(Debug, Eq, PartialEq)]
enum End {
    /// EOF at a frame boundary.
    Closed,
    /// A prefix that declares more than the limit.
    Oversized(u32),
    /// EOF inside a prefix or a payload.
    Truncated,
}

pub fn ipc_frame(data: &[u8]) {
    assert!(
        allocation::installed(),
        "the binary must install vapor_fuzz::LargestAllocation as its global allocator"
    );
    let (frames, end) = read_frames(data);
    serve(data, frames, &end);
}

/// Reads every frame of `data` and checks each one against the bytes it
/// came from. Returns the count of whole frames and how the stream ends.
fn read_frames(data: &[u8]) -> (usize, End) {
    let mut reader = Cursor::new(data);
    let mut frames = 0;
    loop {
        let start = reader.position() as usize;
        let rest = &data[start..];
        let declared = rest
            .get(..PREFIX_BYTES)
            .map(|prefix| u32::from_le_bytes(prefix.try_into().expect("four bytes")));
        let (read, largest) = allocation::largest_in(|| read_frame(&mut reader));
        let consumed = reader.position() as usize - start;
        match read {
            Ok(None) => {
                assert!(
                    rest.is_empty(),
                    "a clean close with {} bytes left",
                    rest.len()
                );
                return (frames, End::Closed);
            }
            Ok(Some(payload)) => {
                let declared = declared.expect("a frame has a prefix") as usize;
                assert!(declared <= MAX_PAYLOAD_BYTES, "a frame of {declared} bytes");
                assert_eq!(
                    payload.as_slice(),
                    &rest[PREFIX_BYTES..PREFIX_BYTES + declared],
                    "the payload is not the bytes after its prefix"
                );
                assert_eq!(consumed, PREFIX_BYTES + declared, "bytes consumed");
                assert!(
                    largest <= declared.max(REFUSAL_ALLOCATION_BYTES),
                    "a frame of {declared} bytes took a block of {largest} bytes"
                );
                let mut written = Vec::new();
                write_frame(&mut written, &payload).expect("a frame that was read writes");
                assert_eq!(
                    written.as_slice(),
                    &rest[..consumed],
                    "the frame written again differs from the frame read"
                );
                frames += 1;
            }
            Err(FrameError::OversizedFrame { declared: got, max }) => {
                let declared = declared.expect("a refusal has a prefix");
                assert_eq!(got, declared, "the refusal names another length");
                assert_eq!(
                    max as usize, MAX_PAYLOAD_BYTES,
                    "the refusal names another limit"
                );
                assert!(
                    declared as usize > MAX_PAYLOAD_BYTES,
                    "{declared} bytes refused"
                );
                assert_eq!(
                    consumed, PREFIX_BYTES,
                    "the reader read past the prefix of a frame it refused"
                );
                assert!(
                    largest < REFUSAL_ALLOCATION_BYTES,
                    "refusing a frame of {declared} bytes took a block of {largest} bytes"
                );
                return (frames, End::Oversized(declared));
            }
            Err(FrameError::UnexpectedEof) => {
                if let Some(declared) = declared {
                    let declared = declared as usize;
                    assert!(
                        declared <= MAX_PAYLOAD_BYTES,
                        "{declared} bytes not refused"
                    );
                    assert!(
                        rest.len() - PREFIX_BYTES < declared,
                        "EOF with the whole payload of {declared} bytes there"
                    );
                    assert!(
                        largest <= declared.max(REFUSAL_ALLOCATION_BYTES),
                        "a frame of {declared} bytes took a block of {largest} bytes"
                    );
                } else {
                    assert!(!rest.is_empty(), "EOF inside a prefix with no prefix byte");
                }
                return (frames, End::Truncated);
            }
            Err(FrameError::Io(error)) => panic!("a read from memory failed: {error}"),
        }
    }
}

/// A daemon that answers every method and holds no state.
struct Daemon;

impl Service for Daemon {
    fn status(&self) -> StatusResponse {
        StatusResponse::default()
    }
}

/// Runs the daemon's session over `data` and checks what it answered.
fn serve(data: &[u8], frames: usize, end: &End) {
    let mut written = Vec::new();
    let outcome = serve_connection(&mut Cursor::new(data), &mut written, &Daemon);

    let mut reader = Cursor::new(written.as_slice());
    let mut answers = Vec::new();
    while let Some(frame) = read_frame(&mut reader).expect("an answer is a whole frame") {
        let answer: Response =
            serde_json::from_slice(&frame).expect("an answer decodes as a Response");
        answers.push(answer);
    }
    // Each whole frame of a session gets one answer, also one whose answer
    // would not fit in a frame; a refused frame gets one more.
    match outcome {
        Ok(()) => {
            assert_eq!(
                end,
                &End::Closed,
                "the session ended clean in a {end:?} stream"
            );
            assert_eq!(answers.len(), frames, "answers to {frames} frames");
        }
        Err(ServeError::Frame(FrameError::OversizedFrame { declared, .. })) => {
            assert_eq!(answers.len(), frames + 1, "answers to {frames} frames");
            assert_eq!(
                end,
                &End::Oversized(declared),
                "the session refused another frame"
            );
            assert_eq!(
                answers.last(),
                Some(&Response::Err(ErrorBody::PayloadTooLarge(declared))),
                "a refused frame gets no PayloadTooLarge"
            );
        }
        Err(ServeError::Frame(FrameError::UnexpectedEof)) => {
            assert_eq!(
                end,
                &End::Truncated,
                "the session saw a cut in a {end:?} stream"
            );
            assert_eq!(answers.len(), frames, "answers to {frames} frames");
        }
        Err(ServeError::Frame(FrameError::Io(error))) => {
            panic!("a session in memory failed to read or write: {error}")
        }
        Err(
            ServeError::HandshakeMissing
            | ServeError::HandshakeIncompatible(_)
            | ServeError::Parse(_),
        ) => {
            // The first frame is the handshake, and the session reads no
            // frame after a refused one.
            assert_eq!(answers.len(), 1, "answers to a refused handshake");
            assert!(
                matches!(answers.last(), Some(Response::Err(_))),
                "a refused handshake ends with {:?}",
                answers.last()
            );
        }
    }
}
