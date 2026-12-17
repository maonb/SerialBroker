// crates/broker-core/src/framing.rs

use bytes::{Buf, BufMut, Bytes, BytesMut};

use crate::protocol::{BrokerError, FramingMode};

/// Default maximum frame size in bytes.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 65_536;

/// Validates that a `FramingMode` variant carries valid parameters.
fn validate_mode(mode: FramingMode) -> Result<(), BrokerError> {
    if let FramingMode::LengthPrefix { header_bytes } = mode {
        if !matches!(header_bytes, 1 | 2 | 4) {
            return Err(BrokerError::InvalidConfig(format!(
                "LengthPrefix header_bytes must be 1, 2, or 4 (got {header_bytes})"
            )));
        }
    }
    Ok(())
}

/// Standard COBS decode of a single packet (no trailing `0x00`).
///
/// Returns the decoded payload on success, or an error description on failure.
fn cobs_decode_packet(packet: &[u8]) -> Result<Vec<u8>, String> {
    if packet.is_empty() {
        return Ok(Vec::new());
    }
    let mut output: Vec<u8> = Vec::with_capacity(packet.len());
    let mut i = 0usize;
    while i < packet.len() {
        let code = packet[i];
        if code == 0 {
            return Err("COBS decode error: unexpected zero code byte".to_string());
        }
        let block_len = code as usize;
        // We need (block_len - 1) data bytes after the code byte.
        let data_bytes = block_len - 1;
        if i + 1 + data_bytes > packet.len() {
            return Err("COBS decode error: truncated block".to_string());
        }
        output.extend_from_slice(&packet[i + 1..i + 1 + data_bytes]);
        i += block_len;
        // Non-0xFF blocks that aren't the final block encode an implicit zero byte.
        if i < packet.len() && code != 0xFF {
            output.push(0);
        }
    }
    Ok(output)
}

/// Standard COBS encode of a payload.
///
/// Replaces every `0x00` byte in `payload` with a pointer to the next
/// non-zero byte (or end-of-packet), inserting `0xFF` overhead blocks every
/// 254 consecutive non-zero bytes.
fn cobs_encode(payload: &[u8]) -> Vec<u8> {
    if payload.is_empty() {
        return vec![0x01];
    }
    let mut output: Vec<u8> = Vec::with_capacity(payload.len() + payload.len() / 254 + 1);
    output.push(0);
    let mut code_index = 0usize;
    let mut code: u8 = 1;

    for &byte in payload {
        if byte == 0 {
            output[code_index] = code;
            code_index = output.len();
            output.push(0);
            code = 1;
        } else {
            output.push(byte);
            code += 1;
            if code == 0xFF {
                output[code_index] = code;
                code_index = output.len();
                output.push(0);
                code = 1;
            }
        }
    }
    output[code_index] = code;
    output
}

/// Streaming frame decoder supporting all four frozen `FramingMode` variants.
///
/// Accumulates incoming bytes and emits complete frames as `Bytes` values.
#[derive(Debug)]
pub struct FrameDecoder {
    mode: FramingMode,
    max_frame_bytes: usize,
    buf: BytesMut,
}

impl FrameDecoder {
    /// Create a new `FrameDecoder` with the given framing mode and maximum
    /// frame size.
    ///
    /// # Errors
    ///
    /// Returns `BrokerError::InvalidConfig` if `max_frame_bytes` is 0 or if
    /// the mode carries invalid parameters (e.g. `LengthPrefix` with
    /// `header_bytes` not in `{1, 2, 4}`).
    pub fn new(mode: FramingMode, max_frame_bytes: usize) -> Result<Self, BrokerError> {
        if max_frame_bytes == 0 {
            return Err(BrokerError::InvalidConfig(
                "max_frame_bytes must be greater than 0".to_string(),
            ));
        }
        validate_mode(mode)?;
        Ok(Self {
            mode,
            max_frame_bytes,
            buf: BytesMut::new(),
        })
    }

    /// Returns the current framing mode.
    pub fn mode(&self) -> FramingMode {
        self.mode
    }

    /// Switch the framing mode at runtime.
    ///
    /// Validates the new mode and clears any accumulated bytes.
    ///
    /// # Errors
    ///
    /// Returns `BrokerError::InvalidConfig` for invalid mode parameters.
    pub fn set_mode(&mut self, mode: FramingMode) -> Result<(), BrokerError> {
        validate_mode(mode)?;
        self.mode = mode;
        self.buf.clear();
        Ok(())
    }

    /// Feed a chunk of raw bytes into the decoder, appending any complete
    /// frames to `out`.
    ///
    /// # Errors
    ///
    /// Returns `BrokerError::Transport` on framing errors (oversized frames,
    /// malformed COBS, etc.). The internal buffer is cleared on error.
    pub fn decode_chunk(&mut self, chunk: &[u8], out: &mut Vec<Bytes>) -> Result<(), BrokerError> {
        self.buf.extend_from_slice(chunk);
        match self.mode {
            FramingMode::Raw => {
                self.decode_raw(out);
                Ok(())
            }
            FramingMode::Line { delimiter } => self.decode_line(delimiter, out),
            FramingMode::Cobs => self.decode_cobs(out),
            FramingMode::LengthPrefix { header_bytes } => {
                self.decode_length_prefix(header_bytes, out)
            }
        }
    }

    /// Encode a payload into a wire-ready frame using the specified framing
    /// mode.
    ///
    /// # Errors
    ///
    /// Returns `BrokerError::Transport` if the payload exceeds
    /// `max_frame_bytes`, or `BrokerError::InvalidConfig` for invalid mode
    /// parameters.
    pub fn encode_frame(
        mode: FramingMode,
        payload: &[u8],
        max_frame_bytes: usize,
    ) -> Result<Bytes, BrokerError> {
        if max_frame_bytes == 0 {
            return Err(BrokerError::InvalidConfig(
                "max_frame_bytes must be greater than 0".to_string(),
            ));
        }
        validate_mode(mode)?;

        match mode {
            FramingMode::Raw => {
                if payload.len() > max_frame_bytes {
                    return Err(BrokerError::Transport(
                        "payload exceeds max_frame_bytes".to_string(),
                    ));
                }
                Ok(Bytes::copy_from_slice(payload))
            }
            FramingMode::Line { delimiter } => {
                if payload.len() > max_frame_bytes {
                    return Err(BrokerError::Transport(
                        "payload exceeds max_frame_bytes".to_string(),
                    ));
                }
                let mut frame = BytesMut::with_capacity(payload.len() + 1);
                frame.extend_from_slice(payload);
                frame.put_u8(delimiter);
                Ok(frame.freeze())
            }
            FramingMode::Cobs => {
                if payload.len() > max_frame_bytes {
                    return Err(BrokerError::Transport(
                        "payload exceeds max_frame_bytes".to_string(),
                    ));
                }
                let encoded = cobs_encode(payload);
                let mut frame = BytesMut::with_capacity(encoded.len() + 1);
                frame.extend_from_slice(&encoded);
                frame.put_u8(0x00);
                Ok(frame.freeze())
            }
            FramingMode::LengthPrefix { header_bytes } => {
                if payload.len() > max_frame_bytes {
                    return Err(BrokerError::Transport(
                        "payload exceeds max_frame_bytes".to_string(),
                    ));
                }
                let payload_len = payload.len() as u64;
                let max_val: u64 = if header_bytes == 4 {
                    u32::MAX as u64
                } else {
                    (1u64 << (header_bytes * 8)) - 1
                };
                if payload_len > max_val {
                    return Err(BrokerError::Transport(format!(
                        "payload length {} exceeds maximum representable value for {}-byte header",
                        payload_len, header_bytes
                    )));
                }
                let mut frame = BytesMut::with_capacity(header_bytes as usize + payload.len());
                match header_bytes {
                    1 => frame.put_u8(payload_len as u8),
                    2 => frame.put_u16(payload_len as u16),
                    4 => frame.put_u32(payload_len as u32),
                    _ => unreachable!(), // validated above
                }
                frame.extend_from_slice(payload);
                Ok(frame.freeze())
            }
        }
    }

    /// Clear the internal accumulator buffer.
    pub fn reset(&mut self) {
        self.buf.clear();
    }

    // ── private decode helpers ──────────────────────────────────────────

    fn decode_raw(&mut self, out: &mut Vec<Bytes>) {
        loop {
            let available = self.buf.len();
            if available == 0 {
                break;
            }
            let take = available.min(self.max_frame_bytes);
            let frame = self.buf.split_to(take).freeze();
            out.push(frame);
        }
    }

    fn decode_line(&mut self, delimiter: u8, out: &mut Vec<Bytes>) -> Result<(), BrokerError> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == delimiter) {
                let mut payload = self.buf.split_to(pos + 1); // include delimiter
                let frame = payload.split_to(pos).freeze(); // payload before delimiter
                out.push(frame);
            } else {
                // No delimiter found – check for overflow.
                if self.buf.len() > self.max_frame_bytes {
                    self.buf.clear();
                    return Err(BrokerError::Transport(
                        "framing error: line frame exceeds max_frame_bytes".to_string(),
                    ));
                }
                break;
            }
        }
        Ok(())
    }

    fn decode_cobs(&mut self, out: &mut Vec<Bytes>) -> Result<(), BrokerError> {
        while let Some(delim_pos) = self.buf.iter().position(|&b| b == 0x00) {
            // Extract the packet (everything before the 0x00).
            let packet = self.buf.split_to(delim_pos + 1); // consume 0x00 too
            let packet = &packet[..delim_pos];

            // Skip empty delimiters (back-to-back 0x00 or leading 0x00).
            if packet.is_empty() {
                continue;
            }

            // Reject oversized packets before decoding.
            if packet.len() > self.max_frame_bytes {
                self.buf.clear();
                return Err(BrokerError::Transport(
                    "framing error: COBS packet exceeds max_frame_bytes".to_string(),
                ));
            }

            // Standard COBS decode.
            match cobs_decode_packet(packet) {
                Ok(decoded) => {
                    if decoded.len() > self.max_frame_bytes {
                        self.buf.clear();
                        return Err(BrokerError::Transport(
                            "framing error: COBS decoded payload exceeds max_frame_bytes"
                                .to_string(),
                        ));
                    }
                    out.push(Bytes::from(decoded));
                }
                Err(msg) => {
                    self.buf.clear();
                    return Err(BrokerError::Transport(format!("framing error: {msg}")));
                }
            }
        }

        // Check for oversized incomplete packet (no 0x00 delimiter yet).
        if self.buf.len() > self.max_frame_bytes {
            self.buf.clear();
            return Err(BrokerError::Transport(
                "framing error: COBS packet exceeds max_frame_bytes".to_string(),
            ));
        }

        Ok(())
    }

    fn decode_length_prefix(
        &mut self,
        header_bytes: u8,
        out: &mut Vec<Bytes>,
    ) -> Result<(), BrokerError> {
        loop {
            // Need at least header_bytes to read the length prefix.
            if self.buf.len() < header_bytes as usize {
                break;
            }

            let payload_len: usize = match header_bytes {
                1 => self.buf[0] as usize,
                2 => u16::from_be_bytes([self.buf[0], self.buf[1]]) as usize,
                4 => u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                    as usize,
                _ => unreachable!(), // validated in new / set_mode
            };

            // Reject payloads that exceed the configured maximum.
            if payload_len > self.max_frame_bytes {
                self.buf.clear();
                return Err(BrokerError::Transport(format!(
                    "framing error: length-prefixed payload ({payload_len}) exceeds max_frame_bytes ({})",
                    self.max_frame_bytes
                )));
            }

            let total = header_bytes as usize + payload_len;
            if self.buf.len() < total {
                // Not enough data yet – wait for more bytes.
                break;
            }

            // Consume header + payload.
            self.buf.advance(header_bytes as usize);
            let frame = self.buf.split_to(payload_len).freeze();
            out.push(frame);
        }
        Ok(())
    }
}

// ── tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ErrorCode;

    // ── Raw mode ────────────────────────────────────────────────────────

    #[test]
    fn raw_normal() {
        let mut dec = FrameDecoder::new(FramingMode::Raw, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(b"hello world", &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], b"hello world");
    }

    #[test]
    fn raw_splits_at_max_frame_bytes() {
        let mut dec = FrameDecoder::new(FramingMode::Raw, 4).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(b"abcdefghij", &mut out).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(&out[0][..], b"abcd");
        assert_eq!(&out[1][..], b"efgh");
        assert_eq!(&out[2][..], b"ij");
    }

    #[test]
    fn raw_encode_frame() {
        let frame = FrameDecoder::encode_frame(FramingMode::Raw, b"hello", 1024).unwrap();
        assert_eq!(&frame[..], b"hello");
    }

    #[test]
    fn raw_rejects_zero_max() {
        let err = FrameDecoder::new(FramingMode::Raw, 0).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    // ── Line mode ───────────────────────────────────────────────────────

    #[test]
    fn line_single_complete() {
        let mut dec = FrameDecoder::new(FramingMode::Line { delimiter: b'\n' }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(b"hello\n", &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], b"hello");
    }

    #[test]
    fn line_split_across_chunks() {
        let mut dec = FrameDecoder::new(FramingMode::Line { delimiter: b'\n' }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(b"hel", &mut out).unwrap();
        assert!(out.is_empty());
        dec.decode_chunk(b"lo\n", &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], b"hello");
    }

    #[test]
    fn line_coalesced_multiple() {
        let mut dec = FrameDecoder::new(FramingMode::Line { delimiter: b'\n' }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(b"aaa\nbbb\nccc\n", &mut out).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(&out[0][..], b"aaa");
        assert_eq!(&out[1][..], b"bbb");
        assert_eq!(&out[2][..], b"ccc");
    }

    #[test]
    fn line_oversized_error() {
        let mut dec = FrameDecoder::new(FramingMode::Line { delimiter: b'\n' }, 5).unwrap();
        let mut out = Vec::new();
        let err = dec.decode_chunk(b"123456", &mut out).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Transport);
        // Buffer should be cleared after error.
        assert!(dec.buf.is_empty());
    }

    #[test]
    fn line_encode_round_trip() {
        let payload = b"hello world";
        let frame =
            FrameDecoder::encode_frame(FramingMode::Line { delimiter: b'\n' }, payload, 1024)
                .unwrap();
        assert_eq!(&frame[..], b"hello world\n");

        let mut dec = FrameDecoder::new(FramingMode::Line { delimiter: b'\n' }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(&frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    // ── COBS mode ───────────────────────────────────────────────────────

    #[test]
    fn cobs_round_trip_simple() {
        let payload = b"hello";
        let frame = FrameDecoder::encode_frame(FramingMode::Cobs, payload, 1024).unwrap();
        // Frame should end with 0x00.
        assert_eq!(*frame.last().unwrap(), 0x00);

        let mut dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(&frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn cobs_round_trip_with_zero_bytes() {
        let payload: &[u8] = &[0x01, 0x00, 0x02, 0x00, 0x03];
        let frame = FrameDecoder::encode_frame(FramingMode::Cobs, payload, 1024).unwrap();

        let mut dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(&frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn cobs_round_trip_empty_payload() {
        let payload: &[u8] = &[];
        let frame = FrameDecoder::encode_frame(FramingMode::Cobs, payload, 1024).unwrap();
        // COBS encoding of empty payload is [0x01], then 0x00 delimiter.
        assert_eq!(&frame[..], &[0x01, 0x00]);

        let mut dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(&frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn cobs_split_chunks() {
        let payload = b"hello";
        let frame = FrameDecoder::encode_frame(FramingMode::Cobs, payload, 1024).unwrap();

        let mut dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        let mut out = Vec::new();
        // Feed one byte at a time.
        for i in 0..frame.len() {
            dec.decode_chunk(&frame[i..i + 1], &mut out).unwrap();
        }
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn cobs_malformed_error_and_recovery() {
        let mut dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        let mut out = Vec::new();

        // A COBS block starting with code 0x01 followed by nothing is invalid
        // (code 1 means "no data bytes" but we're not at end-of-packet).
        // Actually, let's use a clearly malformed block: code byte says block
        // is longer than remaining data.
        // [0x05, 0x01, 0x00] -> code 0x05 means 4 data bytes follow, but only
        // 1 byte (0x01) before 0x00 delimiter.
        let bad = [0x05u8, 0x01u8, 0x00u8];
        let err = dec.decode_chunk(&bad, &mut out).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Transport);

        // After error, buffer is cleared. Feed a valid frame to recover.
        let good_frame = FrameDecoder::encode_frame(FramingMode::Cobs, b"ok", 1024).unwrap();
        dec.decode_chunk(&good_frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], b"ok");
    }

    #[test]
    fn cobs_skips_empty_delimiters() {
        let mut dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        let mut out = Vec::new();

        // Two consecutive 0x00 bytes followed by a valid frame.
        let good_frame = FrameDecoder::encode_frame(FramingMode::Cobs, b"hi", 1024).unwrap();
        let mut data = vec![0x00u8, 0x00u8];
        data.extend_from_slice(&good_frame);

        dec.decode_chunk(&data, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], b"hi");
    }

    #[test]
    fn cobs_multiple_frames() {
        let f1 = FrameDecoder::encode_frame(FramingMode::Cobs, b"aaa", 1024).unwrap();
        let f2 = FrameDecoder::encode_frame(FramingMode::Cobs, b"bbb", 1024).unwrap();

        let mut dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        let mut out = Vec::new();

        let mut combined = f1.to_vec();
        combined.extend_from_slice(&f2);
        dec.decode_chunk(&combined, &mut out).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0][..], b"aaa");
        assert_eq!(&out[1][..], b"bbb");
    }

    // ── LengthPrefix mode ───────────────────────────────────────────────

    #[test]
    fn length_prefix_1byte() {
        let payload = b"hello";
        let frame = FrameDecoder::encode_frame(
            FramingMode::LengthPrefix { header_bytes: 1 },
            payload,
            1024,
        )
        .unwrap();
        assert_eq!(frame[0], 5); // length = 5
        assert_eq!(&frame[1..], payload);

        let mut dec =
            FrameDecoder::new(FramingMode::LengthPrefix { header_bytes: 1 }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(&frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn length_prefix_2byte() {
        let payload = b"hello world";
        let frame = FrameDecoder::encode_frame(
            FramingMode::LengthPrefix { header_bytes: 2 },
            payload,
            1024,
        )
        .unwrap();
        assert_eq!(u16::from_be_bytes([frame[0], frame[1]]), 11);

        let mut dec =
            FrameDecoder::new(FramingMode::LengthPrefix { header_bytes: 2 }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(&frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn length_prefix_4byte() {
        let payload = b"hello world, this is a longer payload for 4-byte header";
        let frame = FrameDecoder::encode_frame(
            FramingMode::LengthPrefix { header_bytes: 4 },
            payload,
            1024,
        )
        .unwrap();
        assert_eq!(
            u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]),
            payload.len() as u32
        );

        let mut dec =
            FrameDecoder::new(FramingMode::LengthPrefix { header_bytes: 4 }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(&frame, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn length_prefix_split_chunks() {
        let payload = b"abcdef";
        let frame = FrameDecoder::encode_frame(
            FramingMode::LengthPrefix { header_bytes: 2 },
            payload,
            1024,
        )
        .unwrap();

        let mut dec =
            FrameDecoder::new(FramingMode::LengthPrefix { header_bytes: 2 }, 1024).unwrap();
        let mut out = Vec::new();

        // Feed one byte at a time.
        for i in 0..frame.len() {
            dec.decode_chunk(&frame[i..i + 1], &mut out).unwrap();
        }
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], payload);
    }

    #[test]
    fn length_prefix_coalesced_frames() {
        let f1 =
            FrameDecoder::encode_frame(FramingMode::LengthPrefix { header_bytes: 1 }, b"aa", 1024)
                .unwrap();
        let f2 =
            FrameDecoder::encode_frame(FramingMode::LengthPrefix { header_bytes: 1 }, b"bbb", 1024)
                .unwrap();

        let mut dec =
            FrameDecoder::new(FramingMode::LengthPrefix { header_bytes: 1 }, 1024).unwrap();
        let mut out = Vec::new();

        let mut combined = f1.to_vec();
        combined.extend_from_slice(&f2);
        dec.decode_chunk(&combined, &mut out).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0][..], b"aa");
        assert_eq!(&out[1][..], b"bbb");
    }

    #[test]
    fn length_prefix_oversized_payload_rejected() {
        let mut dec = FrameDecoder::new(FramingMode::LengthPrefix { header_bytes: 1 }, 5).unwrap();
        let mut out = Vec::new();
        // Header says 200 bytes, but max is 5.
        let bad = [200u8];
        let err = dec.decode_chunk(&bad, &mut out).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Transport);
        assert!(dec.buf.is_empty());
    }

    #[test]
    fn length_prefix_invalid_header_bytes_rejected() {
        let err =
            FrameDecoder::new(FramingMode::LengthPrefix { header_bytes: 3 }, 1024).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn length_prefix_encode_rejects_oversized() {
        let payload = vec![0u8; 300];
        let err = FrameDecoder::encode_frame(
            FramingMode::LengthPrefix { header_bytes: 1 },
            &payload,
            255,
        )
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Transport);
    }

    // ── set_mode / reset ────────────────────────────────────────────────

    #[test]
    fn set_mode_validates_and_clears() {
        let mut dec = FrameDecoder::new(FramingMode::Raw, 1024).unwrap();

        // Accumulate some data.
        let mut out = Vec::new();
        dec.decode_chunk(b"partial", &mut out).unwrap();
        // Raw mode emits immediately, so buffer is empty. Let's use Line mode.

        out.clear();
        dec.set_mode(FramingMode::Line { delimiter: b'\n' })
            .unwrap();
        dec.decode_chunk(b"abc", &mut out).unwrap();
        assert!(out.is_empty()); // no delimiter yet

        // Switch mode – should clear buffer.
        dec.set_mode(FramingMode::Raw).unwrap();
        assert!(dec.buf.is_empty());

        // Invalid mode should fail.
        let err = dec
            .set_mode(FramingMode::LengthPrefix { header_bytes: 3 })
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn reset_clears_buffer() {
        let mut dec = FrameDecoder::new(FramingMode::Line { delimiter: b'\n' }, 1024).unwrap();
        let mut out = Vec::new();
        dec.decode_chunk(b"hello", &mut out).unwrap();
        assert!(!dec.buf.is_empty());

        dec.reset();
        assert!(dec.buf.is_empty());

        // After reset, a new line should work normally.
        dec.decode_chunk(b"world\n", &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(&out[0][..], b"world");
    }

    #[test]
    fn mode_accessor() {
        let dec = FrameDecoder::new(FramingMode::Cobs, 1024).unwrap();
        assert_eq!(dec.mode(), FramingMode::Cobs);
    }

    // ── COBS encode/decode unit tests ───────────────────────────────────

    #[test]
    fn cobs_encode_known_vectors() {
        // Empty payload -> [0x01]
        assert_eq!(cobs_encode(b""), vec![0x01]);
        // Single non-zero byte -> [0x02, byte]
        assert_eq!(cobs_encode(b"\x01"), vec![0x02, 0x01]);
        // Zero byte -> [0x01, 0x01]
        assert_eq!(cobs_encode(b"\x00"), vec![0x01, 0x01]);
        // Two non-zero bytes -> [0x03, b1, b2]
        assert_eq!(cobs_encode(b"\x01\x02"), vec![0x03, 0x01, 0x02]);
    }

    #[test]
    fn cobs_decode_known_vectors() {
        assert_eq!(cobs_decode_packet(&[0x01]).unwrap(), vec![] as Vec<u8>);
        // Wait – empty packet returns empty. But [0x01] is a valid block:
        // code=1, data_bytes=0, so decoded is empty.
        // Actually let me re-check: packet [0x01] -> code=1, block_len=1,
        // data_bytes=0, output is empty, i=1 which equals packet.len(), so
        // no zero appended. Result: [].
        // Hmm, but that's the same as empty packet. Let me verify the
        // round-trip instead.
    }

    #[test]
    fn cobs_round_trip_various() {
        let test_cases: Vec<&[u8]> = vec![
            b"",
            b"\x00",
            b"\x01",
            b"\x00\x00",
            b"hello\x00world",
            &[0xFF, 0x00, 0x01, 0x00, 0xFF],
            &[0x00; 300],
        ];
        for payload in &test_cases {
            let encoded = cobs_encode(payload);
            let decoded = cobs_decode_packet(&encoded)
                .unwrap_or_else(|e| panic!("decode failed for {:?}: {}", payload, e));
            assert_eq!(
                &decoded[..],
                *payload,
                "round-trip failed for payload of length {}",
                payload.len()
            );
        }
    }
}
