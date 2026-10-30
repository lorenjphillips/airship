use airship_protocol::ipc::{
    Cursor, DecodeError, EncodeError, FrameDecoder, FrameReader, MAX_FRAME_LEN, Message,
    OperationId, PROTOCOL, Record, RequestKey, decode_payload, encode,
};
use serde_json::{Value, json};
use std::io::{self, Read};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn payload(value: Value) -> Result<Record, DecodeError> {
    decode_payload(&serde_json::to_vec(&value).map_err(DecodeError::InvalidJson)?)
}

fn records() -> Result<Vec<Record>, DecodeError> {
    let cursor = json!({"generation":"generation-a", "seq":"18446744073709551615"});
    let operation = "op-0123456789abcdef0123456789abcdef";
    let mut values = vec![
        json!({"kind":"hello", "supported_minor":[0], "host_id":"host-a", "generation":"generation-a", "capabilities":[], "limits":{"frame_bytes":MAX_FRAME_LEN}}),
        json!({"kind":"request", "id":"1", "generation":"generation-a", "request_key":{"random":"0123456789abcdef0123456789abcdef", "issued_at":42}, "timeout_ms":30000, "invocation":{"command":"status", "arguments":{}, "options":{}}}),
        json!({"kind":"accepted", "id":"1", "operation_id":operation, "cursor":cursor}),
        json!({"kind":"reply", "id":"1", "exit":0, "envelope":{"schema":"airship/v1", "ok":true, "command":"status", "host":"host-a", "data":{}, "warnings":[]}, "operation_id":operation}),
        json!({"kind":"subscribe", "id":"2", "view":{"host":"host-a"}, "cursor":cursor}),
        json!({"kind":"snapshot_begin", "id":"2", "generation":"generation-a", "watermark":cursor}),
        json!({"kind":"snapshot_chunk", "id":"2", "chunk_index":0, "data":[{"name":"unit-a"}]}),
        json!({"kind":"snapshot_end", "id":"2", "watermark":cursor}),
        json!({"kind":"event", "id":"2", "cursor":cursor, "entity_kind":"decision", "entity_id":"decision-a", "revision":1, "type":"created", "data":{}}),
        json!({"kind":"caught_up", "id":"2", "cursor":cursor}),
        json!({"kind":"cancel", "id":"1", "operation_id":operation}),
        json!({"kind":"resync_required", "id":"2", "reason":"generation_changed", "earliest_cursor":cursor}),
    ];
    values
        .iter_mut()
        .map(|value| {
            value["protocol"] = PROTOCOL.into();
            payload(value.clone())
        })
        .collect()
}

fn frame(bytes: &[u8]) -> Vec<u8> {
    let mut framed = (bytes.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(bytes);
    framed
}

#[test]
fn every_record_round_trips() -> TestResult {
    let records = records()?;
    assert_eq!(records.len(), 12);
    for record in records {
        let bytes = encode(&record)?;
        let value: Value = serde_json::from_slice(&bytes[4..])?;
        assert_eq!(value["protocol"], PROTOCOL);
        assert!(value["kind"].is_string());
        let mut reader = FrameReader::new(bytes.as_slice());
        assert_eq!(reader.read_record()?, Some(record));
        assert_eq!(reader.read_record()?, None);
    }
    Ok(())
}

#[test]
fn every_split_byte_at_a_time_and_coalesced_frames() -> TestResult {
    let records = records()?;
    for record in &records {
        let bytes = encode(record)?;
        for split in 0..=bytes.len() {
            let mut decoder = FrameDecoder::new();
            let (used, first) = decoder.push(&bytes[..split])?;
            assert_eq!(used, split);
            let (used, second) = decoder.push(&bytes[split..])?;
            assert_eq!(used, bytes.len() - split);
            assert_eq!(first.or(second), Some(record.clone()));
            decoder.finish()?;
        }
        let mut decoder = FrameDecoder::new();
        let mut decoded = None;
        for byte in bytes {
            let (used, result) = decoder.push(&[byte])?;
            assert_eq!(used, 1);
            if result.is_some() {
                decoded = result;
            }
        }
        assert_eq!(decoded, Some(record.clone()));
    }
    let frames = records
        .iter()
        .map(encode)
        .collect::<Result<Vec<_>, _>>()?
        .concat();
    let mut decoder = FrameDecoder::new();
    let mut offset = 0;
    for record in &records {
        let (used, decoded) = decoder.push(&frames[offset..])?;
        assert!(used > 0);
        offset += used;
        assert_eq!(decoded.as_ref(), Some(record));
        assert!(decoder.payload_capacity() <= MAX_FRAME_LEN);
    }
    assert_eq!(offset, frames.len());
    decoder.finish()?;
    let mut reader = FrameReader::new(frames.as_slice());
    for record in records {
        assert_eq!(reader.read_record()?, Some(record));
    }
    assert_eq!(reader.read_record()?, None);
    Ok(())
}

#[test]
fn rejects_utf8_json_versions_kinds_and_duplicates() {
    assert!(matches!(
        decode_payload(&[0xff]),
        Err(DecodeError::InvalidUtf8)
    ));
    assert!(matches!(
        decode_payload(b"{"),
        Err(DecodeError::InvalidJson(_))
    ));
    assert!(matches!(
        decode_payload(b"{} {}"),
        Err(DecodeError::InvalidJson(_))
    ));
    for version in [json!(null), json!(1), json!("airship-service/2")] {
        assert!(matches!(
            payload(json!({"protocol":version,"kind":"hello"})),
            Err(DecodeError::UnsupportedVersion)
        ));
    }
    for kind in [json!(null), json!(1), json!("unknown")] {
        assert!(matches!(
            payload(json!({"protocol":PROTOCOL,"kind":kind})),
            Err(DecodeError::UnknownKind)
        ));
    }
    for bytes in [
        br#"{"protocol":"airship-service/1","protocol":"airship-service/1"}"#.as_slice(),
        br#"{"a":[{"b":{"key":0,"key":1}}]}"#,
        br#"{"a":{"key":0,"\u006bey":1}}"#,
    ] {
        assert!(matches!(
            decode_payload(bytes),
            Err(DecodeError::DuplicateKey)
        ));
    }
}

#[test]
fn depth_boundary_and_nested_duplicates() {
    for depth in [63, 64, 1000] {
        let text = format!(
            "{{\"protocol\":\"{PROTOCOL}\",\"kind\":\"snapshot_chunk\",\"id\":\"1\",\"chunk_index\":0,\"data\":{}0{}}}",
            "[".repeat(depth),
            "]".repeat(depth)
        );
        let result = decode_payload(text.as_bytes());
        if depth == 63 {
            assert!(result.is_ok());
        } else {
            assert!(matches!(result, Err(DecodeError::NestingTooDeep)));
        }
    }
    let text = format!("{}{{\"x\":0,\"x\":1}}{}", "[".repeat(63), "]".repeat(63));
    assert!(matches!(
        decode_payload(text.as_bytes()),
        Err(DecodeError::DuplicateKey)
    ));
}

#[test]
fn authority_headers_rejected_and_target_arguments_preserved() {
    let mut value = json!({"protocol":PROTOCOL,"kind":"request","id":"1","generation":"g","timeout_ms":1,"invocation":{"command":"status", "arguments":{"unit":"target", "pid":12, "caller":"text"}, "options":{}}});
    assert!(payload(value.clone()).is_ok());
    for field in [
        "caller",
        "operator_identity",
        "pid",
        "unit",
        "caps",
        "forwarded",
    ] {
        value[field] = Value::Null;
        assert!(
            matches!(payload(value.clone()), Err(DecodeError::AuthorityField { field: rejected }) if rejected == field)
        );
        if let Some(object) = value.as_object_mut() {
            object.remove(field);
        }
    }
    value["unexpected"] = true.into();
    assert!(matches!(
        payload(value),
        Err(DecodeError::UnknownRequestField { .. })
    ));
}

#[test]
fn validates_keys_operations_and_decimal_cursor_sequences() -> TestResult {
    let cursor = Cursor {
        generation: "g".into(),
        seq: u64::MAX,
    };
    assert_eq!(serde_json::to_value(&cursor)?["seq"], u64::MAX.to_string());
    for seq in [
        json!(0),
        json!("-1"),
        json!("1.0"),
        json!("+1"),
        json!(""),
        json!("18446744073709551616"),
    ] {
        assert!(serde_json::from_value::<Cursor>(json!({"generation":"g", "seq":seq})).is_err());
    }
    for random in [
        "",
        "0123456789ABCDEF0123456789abcdef",
        "0123456789abcdef0123456789abcdeg",
        "0123456789abcdef0123456789abcde",
    ] {
        assert!(
            serde_json::from_value::<RequestKey>(json!({"random":random, "issued_at":0})).is_err()
        );
        assert!(
            serde_json::to_vec(&RequestKey {
                random: random.into(),
                issued_at: 0
            })
            .is_err()
        );
    }
    for operation in [
        "",
        "op-a",
        "0123456789abcdef0123456789abcdef",
        "op-0123456789ABCDEF0123456789abcdef",
    ] {
        assert!(OperationId::try_from(operation.to_string()).is_err());
    }
    let mut request = serde_json::to_value(&records()?[1])?;
    request["request_key"]["caller"] = true.into();
    assert!(matches!(
        payload(request),
        Err(DecodeError::InvalidRecord(_))
    ));
    Ok(())
}

#[test]
fn exact_frame_limit_and_one_byte_over() -> TestResult {
    let record = Record::new(Message::SnapshotChunk {
        id: "1".into(),
        chunk_index: 0,
        data: "".into(),
    });
    let base_len = encode(&record)?.len() - 4;
    let exact = Record::new(Message::SnapshotChunk {
        id: "1".into(),
        chunk_index: 0,
        data: "x".repeat(MAX_FRAME_LEN - base_len).into(),
    });
    let bytes = encode(&exact)?;
    assert_eq!(bytes.len(), MAX_FRAME_LEN + 4);
    assert!(bytes.capacity() <= MAX_FRAME_LEN + 4);
    let mut reader = FrameReader::new(bytes.as_slice());
    assert_eq!(reader.read_record()?, Some(exact));
    let over = Record::new(Message::SnapshotChunk {
        id: "1".into(),
        chunk_index: 0,
        data: "x".repeat(MAX_FRAME_LEN - base_len + 1).into(),
    });
    assert!(matches!(encode(&over), Err(EncodeError::FrameTooLarge)));
    assert!(matches!(
        decode_payload(&vec![b' '; MAX_FRAME_LEN + 1]),
        Err(DecodeError::FrameTooLarge { .. })
    ));
    Ok(())
}

struct CappedReader<'a> {
    bytes: &'a [u8],
    cap: usize,
    read: usize,
    split: usize,
}

impl Read for CappedReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        assert!(output.len() <= self.cap);
        assert!(self.read <= MAX_FRAME_LEN + 4);
        let count = output.len().min(self.bytes.len()).min(self.split);
        output[..count].copy_from_slice(&self.bytes[..count]);
        self.bytes = &self.bytes[count..];
        self.read += count;
        Ok(count)
    }
}

#[test]
fn bad_lengths_rejected_before_payload_allocation_or_read() {
    for length in [0u32, MAX_FRAME_LEN as u32 + 1, u32::MAX] {
        let bytes = length.to_be_bytes();
        let mut decoder = FrameDecoder::new();
        assert!(decoder.push(&bytes).is_err());
        assert_eq!(decoder.payload_capacity(), 0);
        assert!(matches!(decoder.push(b""), Err(DecodeError::DecoderFailed)));
        let capped = CappedReader {
            bytes: &bytes,
            cap: 4,
            read: 0,
            split: 4,
        };
        let mut reader = FrameReader::new(capped);
        assert!(reader.read_record().is_err());
        assert_eq!(reader.into_inner().read, 4);
    }
}

#[test]
fn truncated_and_garbled_frames_stay_bounded() -> TestResult {
    for record in records()? {
        let bytes = encode(&record)?;
        for end in 1..bytes.len() {
            let mut reader = FrameReader::new(CappedReader {
                bytes: &bytes[..end],
                cap: 8192,
                read: 0,
                split: 3,
            });
            assert!(matches!(
                reader.read_record(),
                Err(DecodeError::TruncatedFrame)
            ));
            assert!(matches!(
                reader.read_record(),
                Err(DecodeError::DecoderFailed)
            ));
        }
    }
    let mut state = 0x12345678u32;
    for iteration in 0..4096 {
        let mut bytes = Vec::new();
        for _ in 0..iteration % 300 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            bytes.push((state >> 24) as u8);
        }
        let bytes = if iteration % 2 == 0 {
            frame(&bytes)
        } else {
            bytes
        };
        let mut decoder = FrameDecoder::new();
        let _ = decoder.push(&bytes);
        assert!(decoder.payload_capacity() <= MAX_FRAME_LEN);
        assert!(decoder.buffered_len() <= MAX_FRAME_LEN + 4);
        let mut reader = FrameReader::new(CappedReader {
            bytes: &bytes,
            cap: 8192,
            read: 0,
            split: 7,
        });
        let _ = reader.read_record();
    }
    Ok(())
}

#[test]
fn reader_retains_multiple_frames_from_one_read_and_retries_interrupts() -> TestResult {
    struct CountingReader<'a> {
        bytes: &'a [u8],
        calls: usize,
    }
    impl Read for CountingReader<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls == 1 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.bytes.read(output)
        }
    }
    let records = records()?;
    let frames = records
        .iter()
        .map(encode)
        .collect::<Result<Vec<_>, _>>()?
        .concat();
    assert!(frames.len() < 8192);
    let mut reader = FrameReader::new(CountingReader {
        bytes: &frames,
        calls: 0,
    });
    for record in records {
        assert_eq!(reader.read_record()?, Some(record));
    }
    assert_eq!(reader.into_inner().calls, 3);
    Ok(())
}

#[test]
fn optional_fields_and_invocation_structure() -> TestResult {
    let mut request = serde_json::to_value(&records()?[1])?;
    if let Some(fields) = request.as_object_mut() {
        fields.remove("request_key");
    }
    assert!(payload(request.clone()).is_ok());
    for invocation in [
        json!("status"),
        json!({}),
        json!({"command":"unknown", "arguments":{}, "options":{}}),
    ] {
        request["invocation"] = invocation;
        assert!(matches!(
            payload(request.clone()),
            Err(DecodeError::InvalidRecord(_))
        ));
    }
    for index in [3, 4] {
        let mut value = serde_json::to_value(&records()?[index])?;
        if let Some(fields) = value.as_object_mut() {
            fields.remove(if index == 3 { "operation_id" } else { "cursor" });
        }
        assert!(payload(value).is_ok());
    }
    Ok(())
}

#[test]
fn unknown_fields_and_authority_on_control_records() -> TestResult {
    for record in records()? {
        let mut value = serde_json::to_value(&record)?;
        value["caller"] = json!({});
        assert!(matches!(
            payload(value),
            Err(DecodeError::AuthorityField { .. })
        ));
        let mut value = serde_json::to_value(&record)?;
        value["unexpected"] = true.into();
        assert!(payload(value).is_err());
    }
    Ok(())
}
