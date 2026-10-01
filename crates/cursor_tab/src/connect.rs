use anyhow::{Result, anyhow, bail};
use flate2::{Compression, write::GzEncoder};
use prost::Message;
use std::io::Write as _;

use crate::response::StreamCppResponse;

const CONNECT_HEADER_LENGTH: usize = 5;
const CONNECT_END_STREAM_FLAG: u8 = 0x02;
const CONNECT_COMPRESSED_FLAG: u8 = 0x01;
const DEFAULT_MAX_FRAME_LENGTH: usize = 8 * 1024 * 1024;
// Below this, gzip framing overhead and CPU time outweigh the upload savings.
const MIN_COMPRESSED_PAYLOAD_LENGTH: usize = 1024;

pub fn encode_connect_message(message: &impl Message) -> Result<Vec<u8>> {
    connect_frame(0, &message.encode_to_vec())
}

pub struct EncodedConnectMessage {
    pub frame: Vec<u8>,
    pub is_compressed: bool,
    pub uncompressed_length: usize,
}

/// Requests carry whole files and are uploaded on every keystroke, so they are
/// gzip-compressed. The request must then be sent with
/// `connect-content-encoding: gzip`.
pub fn encode_compressed_connect_message(message: &impl Message) -> Result<EncodedConnectMessage> {
    let payload = message.encode_to_vec();
    let uncompressed_length = payload.len();
    if uncompressed_length < MIN_COMPRESSED_PAYLOAD_LENGTH {
        return Ok(EncodedConnectMessage {
            frame: connect_frame(0, &payload)?,
            is_compressed: false,
            uncompressed_length,
        });
    }
    let mut encoder = GzEncoder::new(
        Vec::with_capacity(uncompressed_length / 4),
        Compression::fast(),
    );
    encoder.write_all(&payload)?;
    let compressed = encoder.finish()?;
    Ok(EncodedConnectMessage {
        frame: connect_frame(CONNECT_COMPRESSED_FLAG, &compressed)?,
        is_compressed: true,
        uncompressed_length,
    })
}

fn connect_frame(flags: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let payload_length = u32::try_from(payload.len())?;
    let mut frame = Vec::with_capacity(CONNECT_HEADER_LENGTH + payload.len());
    frame.push(flags);
    frame.extend_from_slice(&payload_length.to_be_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

#[derive(Debug, PartialEq)]
pub enum ConnectFrame {
    Message(Box<StreamCppResponse>),
    EndStream(serde_json::Value),
}

pub struct ConnectDecoder {
    buffer: Vec<u8>,
    max_frame_length: usize,
}

impl Default for ConnectDecoder {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAME_LENGTH)
    }
}

impl ConnectDecoder {
    pub fn new(max_frame_length: usize) -> Self {
        Self {
            buffer: Vec::new(),
            max_frame_length,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<ConnectFrame>> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        let mut consumed = 0;

        while let Some(header) = self.buffer.get(consumed..consumed + CONNECT_HEADER_LENGTH) {
            let flags = header[0];
            let frame_length =
                u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if frame_length > self.max_frame_length {
                bail!(
                    "Connect frame length {frame_length} exceeds limit {}",
                    self.max_frame_length
                );
            }
            let frame_end = consumed
                .checked_add(CONNECT_HEADER_LENGTH)
                .and_then(|length| length.checked_add(frame_length))
                .ok_or_else(|| anyhow!("Connect frame length overflow"))?;
            if self.buffer.len() < frame_end {
                break;
            }

            let payload = &self.buffer[consumed + CONNECT_HEADER_LENGTH..frame_end];
            if flags & CONNECT_COMPRESSED_FLAG != 0 {
                bail!("compressed Connect frames require transport decompression");
            }
            let frame = if flags & CONNECT_END_STREAM_FLAG != 0 {
                ConnectFrame::EndStream(serde_json::from_slice(payload)?)
            } else {
                ConnectFrame::Message(Box::new(StreamCppResponse::decode(payload)?))
            };
            frames.push(frame);
            consumed = frame_end;
        }
        self.buffer.drain(..consumed);

        Ok(frames)
    }

    pub fn finish(self) -> Result<()> {
        if self.buffer.is_empty() {
            Ok(())
        } else {
            bail!("incomplete Connect frame at end of stream")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::response::{CursorPredictionTarget, RangeToReplace};

    fn frame(flags: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(CONNECT_HEADER_LENGTH + payload.len());
        frame.push(flags);
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn decodes_fragmented_and_coalesced_frames() {
        let first = StreamCppResponse {
            text: "function ".into(),
            begin_edit: Some(true),
            range_to_replace: Some(RangeToReplace {
                start_line: 0,
                start_column: 0,
                end_line: 0,
                end_column: 9,
            }),
            ..Default::default()
        };
        let second = StreamCppResponse {
            text: "get_data() {}".into(),
            done_edit: Some(true),
            done_stream: Some(true),
            cursor_prediction_target: Some(CursorPredictionTarget {
                relative_path: "src/main.rs".into(),
                line_number_one_indexed: 2,
                expected_content: "get_data() {}".into(),
                should_retrigger_cpp: true,
            }),
            ..Default::default()
        };
        let first_frame = frame(0, &first.encode_to_vec());
        let second_frame = frame(0, &second.encode_to_vec());
        let trailer = frame(CONNECT_END_STREAM_FLAG, br#"{"metadata":{}}"#);
        let split = first_frame.len() - 2;

        let mut decoder = ConnectDecoder::default();
        assert!(decoder.push(&first_frame[..split]).unwrap().is_empty());

        let mut remaining = first_frame[split..].to_vec();
        remaining.extend_from_slice(&second_frame);
        remaining.extend_from_slice(&trailer);
        let decoded = decoder.push(&remaining).unwrap();

        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0], ConnectFrame::Message(Box::new(first)));
        assert_eq!(decoded[1], ConnectFrame::Message(Box::new(second)));
        assert!(
            matches!(&decoded[2], ConnectFrame::EndStream(value) if value["metadata"].is_object())
        );
        decoder.finish().unwrap();
    }

    #[test]
    fn rejects_oversized_and_incomplete_frames() {
        let mut decoder = ConnectDecoder::new(3);
        assert!(decoder.push(&frame(0, &[0; 4])).is_err());

        let mut decoder = ConnectDecoder::default();
        assert!(decoder.push(&[0, 0, 0, 0, 2, 1]).unwrap().is_empty());
        assert!(decoder.finish().is_err());
    }

    #[test]
    fn rejects_compressed_frames_until_decompression_is_supported() {
        let mut decoder = ConnectDecoder::default();
        assert!(decoder.push(&frame(CONNECT_COMPRESSED_FLAG, &[])).is_err());
    }
}
