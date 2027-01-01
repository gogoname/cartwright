use cartwright_formats::RomImage;
use cartwright_formats::testrom::SnesCard;

/// Instrument 0 is a looped sample, 1 is noise and 2 a click.
fn card(patterns: &[&[&[u8]]]) -> SnesCard {
    let patterns = patterns.iter().map(|voices| voices.iter().map(|v| v.to_vec()).collect()).collect();
    SnesCard {
        early: false,
        sets: vec![vec![patterns]],
        repeats: false,
        instruments: [[0, 0x8F, 0xE0, 0, 4, 0], [0x8C, 0xFF, 0xE0, 0, 1, 0], [1, 0xFF, 0xF2, 0x7F, 2, 0x80]]
            .concat(),
        drums: vec![],
    }
}

#[test]
fn copier_headers_are_ignored() {
    let plain = card(&[&[&[24, 0x7F, 0xA4, 0]]]).finish();
    let mut copied = vec![0; 512];
    copied.extend(&plain);
    let [a, b] = [plain, copied].map(|data| RomImage::from_bytes(data).unwrap());
    assert_eq!((a.title.as_str(), &a.data), ("TEST CARD", &b.data));
}
