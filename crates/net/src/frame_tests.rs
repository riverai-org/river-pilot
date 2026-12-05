use tokio::io::{AsyncWriteExt, duplex};

use crate::frame::{FrameError, MAX_VARINT, encode_varint, read_frame, read_varint, write_frame};

async fn decode(bytes: &[u8]) -> Option<u64> {
    let mut reader = bytes;
    read_varint(&mut reader).await.unwrap()
}

#[tokio::test]
async fn varints_take_their_shortest_form_and_read_back() {
    for (value, length) in [
        (0, 1),
        (63, 1),
        (64, 2),
        (16_383, 2),
        (16_384, 4),
        ((1 << 30) - 1, 4),
        (1 << 30, 8),
        (MAX_VARINT, 8),
    ] {
        let mut out = Vec::new();
        encode_varint(value, &mut out);
        assert_eq!(out.len(), length, "{value}");
        assert_eq!(decode(&out).await, Some(value));
    }
}

#[tokio::test]
async fn varints_read_as_rfc_9000_spells_them() {
    // RFC 9000, appendix A.1, including a two-byte spelling of 37.
    for (bytes, value) in [
        (
            &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c][..],
            151_288_809_941_952_652,
        ),
        (&[0x9d, 0x7f, 0x3e, 0x7d][..], 494_878_333),
        (&[0x7b, 0xbd][..], 15_293),
        (&[0x25][..], 37),
        (&[0x40, 0x25][..], 37),
    ] {
        assert_eq!(decode(bytes).await, Some(value));
    }
    assert_eq!(decode(&[]).await, None, "a clean end");
}

#[test]
#[should_panic(expected = "does not fit")]
fn a_value_past_62_bits_is_not_encoded() {
    encode_varint(MAX_VARINT + 1, &mut Vec::new());
}

#[tokio::test]
async fn frames_round_trip_and_a_clean_end_reads_as_none() {
    let (mut writer, mut reader) = duplex(1024);
    let big = vec![7u8; 200_000];
    let sent = big.clone();
    let writing = tokio::spawn(async move {
        write_frame(&mut writer, b"hello").await.unwrap();
        write_frame(&mut writer, b"").await.unwrap();
        write_frame(&mut writer, &sent).await.unwrap();
    });
    assert_eq!(
        read_frame(&mut reader, 1 << 20).await.unwrap().unwrap(),
        b"hello"
    );
    assert_eq!(
        read_frame(&mut reader, 1 << 20).await.unwrap().unwrap(),
        b""
    );
    assert_eq!(
        read_frame(&mut reader, 1 << 20).await.unwrap().unwrap(),
        big
    );
    writing.await.unwrap();
    assert!(read_frame(&mut reader, 1 << 20).await.unwrap().is_none());
}

#[tokio::test]
async fn a_frame_over_the_callers_limit_is_refused_before_it_is_read() {
    let mut header = Vec::new();
    encode_varint(1 << 40, &mut header);
    let mut reader = header.as_slice();
    match read_frame(&mut reader, 1 << 20).await {
        Err(FrameError::TooLarge { announced, limit }) => {
            assert_eq!(announced, 1 << 40);
            assert_eq!(limit, 1 << 20);
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
    let (mut writer, mut reader) = duplex(64);
    write_frame(&mut writer, &[1u8; 11]).await.unwrap();
    assert!(matches!(
        read_frame(&mut reader, 10).await,
        Err(FrameError::TooLarge {
            announced: 11,
            limit: 10
        })
    ));
}

#[tokio::test]
async fn a_stream_that_ends_inside_a_frame_is_truncated() {
    let (mut writer, mut reader) = duplex(64);
    let mut header = Vec::new();
    encode_varint(10, &mut header);
    writer.write_all(&header).await.unwrap();
    writer.write_all(b"abc").await.unwrap();
    drop(writer);
    assert!(matches!(
        read_frame(&mut reader, 100).await,
        Err(FrameError::Truncated)
    ));
    let mut cut = &[0x80u8, 0x01][..];
    assert!(matches!(
        read_varint(&mut cut).await,
        Err(FrameError::Truncated)
    ));
}
