//! Chrome's native-messaging framing: each message is a 4-byte little-endian
//! length (native byte order, which is little-endian on every platform Yarvis
//! runs on) followed by that many bytes of UTF-8 JSON.

use serde_json::Value;

/// Chrome refuses a message to the extension over 1 MiB, so the host never
/// sends one.
pub const MAX_OUTGOING_BYTES: usize = 1024 * 1024;

/// Chrome allows a message to the host far larger than this, but a page is
/// capped well under it, so a length beyond it is a corrupt header, not a big
/// page.
pub const MAX_INCOMING_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("native message of {0} bytes exceeds Chrome's 1 MiB limit")]
    TooLarge(usize),
    #[error("native message of {0} bytes refused")]
    Refused(usize),
    #[error("native message isn't JSON: {0}")]
    NotJson(#[from] serde_json::Error),
}

pub fn encode_frame(message: &Value) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(message)?;
    if body.len() > MAX_OUTGOING_BYTES {
        return Err(FrameError::TooLarge(body.len()));
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Reassembles messages from stdin chunks, which can split or join frames
/// anywhere.
#[derive(Default)]
pub struct FrameDecoder {
    buffered: Vec<u8>,
}

impl FrameDecoder {
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Value>, FrameError> {
        self.buffered.extend_from_slice(chunk);
        let mut messages = Vec::new();
        let mut start = 0;
        while self.buffered.len() - start >= 4 {
            let header: [u8; 4] = self.buffered[start..start + 4]
                .try_into()
                .expect("four bytes");
            let length = u32::from_le_bytes(header) as usize;
            if length > MAX_INCOMING_BYTES {
                return Err(FrameError::Refused(length));
            }
            if self.buffered.len() - start < 4 + length {
                break;
            }
            let body = &self.buffered[start + 4..start + 4 + length];
            messages.push(serde_json::from_slice(body)?);
            start += 4 + length;
        }
        self.buffered.drain(..start);
        Ok(messages)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    mod native_messaging_frames {
        use super::*;

        #[test]
        fn round_trips_a_message_including_non_ascii_text() {
            let mut decoder = FrameDecoder::default();
            let frame = encode_frame(&json!({ "text": "héllo ✓" })).unwrap();
            assert_eq!(
                decoder.push(&frame).unwrap(),
                [json!({ "text": "héllo ✓" })]
            );
        }

        #[test]
        fn reassembles_a_frame_split_across_chunks_and_splits_frames_joined_in_one() {
            let mut decoder = FrameDecoder::default();
            let frame = encode_frame(&json!({ "a": 1 })).unwrap();
            assert!(decoder.push(&frame[..3]).unwrap().is_empty());
            assert!(decoder.push(&frame[3..6]).unwrap().is_empty());
            assert_eq!(decoder.push(&frame[6..]).unwrap(), [json!({ "a": 1 })]);

            let mut joined = encode_frame(&json!({ "b": 1 })).unwrap();
            joined.extend(encode_frame(&json!({ "c": 2 })).unwrap());
            assert_eq!(
                decoder.push(&joined).unwrap(),
                [json!({ "b": 1 }), json!({ "c": 2 })]
            );
        }

        #[test]
        fn refuses_a_length_header_no_page_could_account_for() {
            let header = ((MAX_INCOMING_BYTES + 1) as u32).to_le_bytes();
            let error = FrameDecoder::default().push(&header).unwrap_err();
            assert!(error.to_string().contains("refused"));
        }

        #[test]
        fn refuses_to_send_what_chrome_would_drop() {
            let error =
                encode_frame(&json!({ "text": "x".repeat(MAX_OUTGOING_BYTES) })).unwrap_err();
            assert!(error.to_string().contains("1 MiB"));
        }
    }
}
