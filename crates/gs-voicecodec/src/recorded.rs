//! Streams of packets with what the original decoders in C make of them, for the tests: from a
//! fuzzer's finds and made-up ones those few that no wrong step of a decoder gets past
//! [measured: each of 60 deliberate breaks changes one of them].

/// Every one of `streams` (its length in 2 bytes before it) through a decoder of its own:
/// packets the same way, 0xFFFF for a reset. `original` has the number of its samples and their
/// FNV-1a.
pub fn compare<D: Default>(streams: &[u8], original: &[(usize, u64)], packet: impl Fn(&mut D, &[u8], &mut Vec<i16>)) {
    let mut rest = streams;
    let mut count = 0;
    while let Some((stream, after)) = sized(rest) {
        rest = after;
        let mut decoder = D::default();
        let mut out = Vec::new();
        let mut stream = stream;
        while let Some(&[low, high]) = stream.first_chunk::<2>() {
            if (low, high) == (0xFF, 0xFF) {
                decoder = D::default();
                stream = &stream[2..];
            } else if let Some((bytes, after)) = sized(stream) {
                packet(&mut decoder, bytes, &mut out);
                stream = after;
            }
        }
        let hash = out.iter().flat_map(|s| s.to_le_bytes()).fold(0xCBF2_9CE4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3));
        assert_eq!((out.len(), hash), original[count], "stream {count}");
        count += 1;
    }
    assert_eq!(count, original.len());
}

/// What the length before it says, or all there is.
fn sized(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (n, rest) = bytes.split_first_chunk::<2>()?;
    Some(rest.split_at(usize::from(u16::from_le_bytes(*n)).min(rest.len())))
}
