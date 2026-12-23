//! Every fixture is a real picture encoded here, with hidden data added by
//! hand, so a test can check both that the data went and that the pixels did
//! not change.

use std::io::{Cursor, Write as _};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

use crate::image_metadata::{colours_only, strip_image_metadata};

const SECRET: &[u8] = b"GPS 48.8584N 2.2945E /home/someone/private";

fn picture() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(24, 16, |x, y| {
        Rgb([(x * 10) as u8, (y * 15) as u8, 90])
    }))
}

fn encode(format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    picture().write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn holds(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

/// Strips `dirty`, checks the hidden text went and the pixels did not change.
fn strip(dirty: &[u8], mime: &str) -> Vec<u8> {
    assert!(
        holds(dirty, SECRET),
        "the fixture must hold the hidden text"
    );
    let clean = strip_image_metadata(dirty, mime).unwrap();
    assert!(!holds(&clean, SECRET));
    assert_eq!(
        image::load_from_memory(&clean).unwrap(),
        image::load_from_memory(dirty).unwrap()
    );
    assert_eq!(strip_image_metadata(&clean, mime).unwrap(), clean);
    clean
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc.sum().to_be_bytes());
    out
}

/// A PNG with `extra` chunks after its header.
fn png_with(extra: &[Vec<u8>]) -> Vec<u8> {
    let plain = encode(ImageFormat::Png);
    let header_end = 8 + 12 + 13;
    [&plain[..header_end], &extra.concat(), &plain[header_end..]].concat()
}

fn segment(marker: u8, data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len() + 2).unwrap().to_be_bytes();
    [&[0xff, marker], &len[..], data].concat()
}

/// A JPEG with `extra` segments after its first marker.
fn jpeg_with(extra: &[Vec<u8>]) -> Vec<u8> {
    let plain = encode(ImageFormat::Jpeg);
    [&plain[..2], &extra.concat(), &plain[2..]].concat()
}

fn exif(little_endian: bool, orientation: u8) -> Vec<u8> {
    let mut out = b"Exif\0\0".to_vec();
    if little_endian {
        out.extend_from_slice(b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
        out.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
    } else {
        out.extend_from_slice(b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01");
        out.extend_from_slice(&[0, orientation, 0, 0, 0, 0, 0, 0]);
    }
    out.extend_from_slice(SECRET);
    out
}

/// A colour profile with `tags`: each its name and its data.
fn profile(tags: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut out = vec![0; 128];
    out[36..40].copy_from_slice(b"acsp");
    out.extend_from_slice(&u32::try_from(tags.len()).unwrap().to_be_bytes());
    let mut at = 132 + 12 * tags.len();
    for (name, data) in tags {
        assert_eq!(data.len() % 4, 0);
        out.extend_from_slice(*name);
        for number in [at, data.len()] {
            out.extend_from_slice(&u32::try_from(number).unwrap().to_be_bytes());
        }
        at += data.len();
    }
    out[..4].copy_from_slice(&u32::try_from(at).unwrap().to_be_bytes());
    out.extend(tags.iter().flat_map(|(_, data)| data.iter().copied()));
    out
}

/// A tag from a printer's four channels to three, or back, with all five parts.
/// `gap` is after each of them, and `spare` in every byte the format reserves.
fn parts_tag(kind: &[u8; 4], gap: &[u8], spare: u8) -> Vec<u8> {
    let (into, to) = if kind == b"mAB " { (4, 3) } else { (3, 4) };
    let reserved = [spare; 4];
    let curve = [&b"curv"[..], &reserved, b"\0\0\0\x01\x01\x02\0\0"].concat();
    let formula = [&b"para"[..], &reserved, &[0, 0, spare, spare, 0, 1, 0, 0]].concat();
    let between = [&curve[..], &formula, &curve].concat();
    let device = [&between[..], &formula].concat();
    let mut table = vec![spare; 20];
    table[..into].fill(2);
    table[16] = 1;
    table.resize(20 + (1 << into) * to, 9);
    let channels = [into, to].map(|count| u8::try_from(count).unwrap());
    let mut out = [&kind[..], &reserved, &channels, &[spare; 2], &[0; 20]].concat();
    for (field, part) in [&between, &vec![7; 48], &between, &table, &device]
        .into_iter()
        .enumerate()
    {
        let at = u32::try_from(out.len()).unwrap().to_be_bytes();
        out[12 + 4 * field..][..4].copy_from_slice(&at);
        out.extend_from_slice(part);
        out.extend_from_slice(gap);
    }
    out
}

/// The data of the tag called `name`.
fn tag<'a>(profile: &'a [u8], name: &[u8; 4]) -> &'a [u8] {
    let number = |at: usize| {
        let bytes = profile[at..][..4].try_into().unwrap();
        usize::try_from(u32::from_be_bytes(bytes)).unwrap()
    };
    let mut rows = (0..number(128)).map(|row| 132 + 12 * row);
    let row = rows.find(|row| &profile[*row..][..4] == name).unwrap();
    &profile[number(row + 4)..][..number(row + 8)]
}

const RED: (&[u8; 4], &[u8]) = (b"rXYZ", b"XYZ \0\0\0\0\0\0\x6f\xa2\0\0\x38\xf5\0\0\x03\x90");
const CURVE: (&[u8; 4], &[u8]) = (b"rTRC", b"curv\0\0\0\0\0\0\0\0");

/// A profile of one display: its colours, its serial number and name, the
/// date it was measured, and text after the end of its last tag.
fn display_profile() -> Vec<u8> {
    let mut secret = [b"mmod\0\0\0\0", SECRET].concat();
    secret.resize(secret.len().next_multiple_of(4), 0);
    let mut out = profile(&[RED, (b"mmod", &secret), CURVE, (b"desc", &secret)]);
    out[24..36].fill(7);
    out[80..100].fill(7);
    out.extend_from_slice(SECRET);
    out
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    zlib.write_all(data).unwrap();
    zlib.finish().unwrap()
}

/// `profile` split into JPEG segments of `size` bytes each.
fn profile_segments(profile: &[u8], size: usize) -> Vec<Vec<u8>> {
    let parts = profile.chunks(size);
    let count = u8::try_from(parts.len()).unwrap();
    (1..=count)
        .zip(parts)
        .map(|(number, part)| {
            let header = [b"ICC_PROFILE\0", &[number, count][..]].concat();
            segment(0xe2, &[&header, part].concat())
        })
        .collect()
}

fn webp_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let len = u32::try_from(data.len()).unwrap().to_le_bytes();
    let pad: &[u8] = if data.len() % 2 == 1 { &[0] } else { &[] };
    [kind, &len[..], data, pad].concat()
}

fn webp(chunks: &[Vec<u8>]) -> Vec<u8> {
    let body = [b"WEBP".to_vec(), chunks.concat()].concat();
    let len = u32::try_from(body.len()).unwrap().to_le_bytes();
    [b"RIFF", &len[..], &body].concat()
}

/// The `VP8L` chunk of the picture.
fn webp_pixels() -> Vec<u8> {
    encode(ImageFormat::WebP)[12..].to_vec()
}

#[test]
fn png_keeps_only_what_draws_the_picture() {
    let dirty = [
        png_with(&[
            png_chunk(b"tEXt", &[b"Comment\0", SECRET].concat()),
            png_chunk(b"iTXt", &[b"XML:com.adobe.xmp\0", SECRET].concat()),
            png_chunk(b"eXIf", &exif(false, 1)[6..]),
            png_chunk(b"prVt", SECRET),
            png_chunk(b"gAMA", &45_455u32.to_be_bytes()),
        ]),
        SECRET.to_vec(),
    ]
    .concat();
    let clean = strip(&dirty, "image/png");
    assert!(holds(&clean, b"gAMA"));
    assert!(clean.ends_with(&png_chunk(b"IEND", b"")));
}

/// A display's profile keeps its colours, so a wide-gamut picture still looks
/// right, and nothing that says whose display it is.
#[test]
fn a_profile_keeps_only_its_colours() {
    let colours = colours_only(&profile(&[RED, CURVE])).unwrap();
    assert!(holds(&colours, RED.1) && holds(&colours, CURVE.1));
    let png = |profile: &[u8]| {
        let name = [SECRET, b"\0\0"].concat();
        png_chunk(b"iCCP", &[name, deflate(profile)].concat())
    };
    let clean = strip(&png_with(&[png(&display_profile())]), "image/png");
    let chunk = [&b"icc\0\0"[..], &deflate(&colours)].concat();
    assert_eq!(clean, png_with(&[png_chunk(b"iCCP", &chunk)]));

    // In any order, but only whole.
    let mut parts = profile_segments(&display_profile(), 90);
    parts.reverse();
    let clean = strip_image_metadata(&jpeg_with(&parts), "image/jpeg").unwrap();
    let plain = jpeg_with(&profile_segments(&colours, 60_000));
    assert_eq!(clean, strip_image_metadata(&plain, "image/jpeg").unwrap());
    assert!(holds(&clean, &colours));
    parts.pop();
    let clean = strip_image_metadata(&jpeg_with(&parts), "image/jpeg").unwrap();
    assert!(!holds(&clean, b"ICC_PROFILE"));

    let header = webp_chunk(b"VP8X", &[0x20, 0, 0, 0, 23, 0, 0, 15, 0, 0]);
    let webp =
        |profile: &[u8]| webp(&[header.clone(), webp_chunk(b"ICCP", profile), webp_pixels()]);
    let clean = strip(&webp(&display_profile()), "image/webp");
    assert_eq!(clean, webp(&colours));

    // Text after a tag's last number goes with the rest.
    let padded = |(name, data): (&'static [u8; 4], &[u8])| {
        let mut data = [data, SECRET].concat();
        data.resize(data.len().next_multiple_of(4), 0);
        (name, data)
    };
    let (red, curve) = (padded(RED), padded(CURVE));
    let stuffed = profile(&[(red.0, &red.1), (curve.0, &curve.1)]);
    assert_eq!(strip(&webp(&stuffed), "image/webp"), webp(&colours));

    // So does text after a table, or between the parts of one.
    let mut table = vec![0; 48 + 256 + 2 * 2 + 2 * 256];
    table[..12].copy_from_slice(b"mft1\0\0\0\0\x01\x02\x02\0");
    let wide = [
        &b"mft2\0\0\0\0\x01\x01\x02\0"[..],
        &[0; 36],
        &[0, 2, 0, 3],
        &[9; 14],
    ]
    .concat();
    for table in [&table, &wide] {
        let (name, data) = padded((b"A2B0", table));
        let clean = strip(&webp(&profile(&[(name, &data)])), "image/webp");
        assert!(holds(&clean, table));
    }
    for kind in [b"mAB ", b"mBA "] {
        let table = |gap: &[u8]| profile(&[(b"A2B0", &parts_tag(kind, gap, 0))]);
        let (_, gap) = padded((b"A2B0", b""));
        let clean = strip(&webp(&table(&gap)), "image/webp");
        assert_eq!(clean, webp(&colours_only(&table(b"")).unwrap()));
        assert!(holds(&clean, &parts_tag(kind, b"", 0)));
    }
    // One that repeats another is left out, unless it is all there is.
    let (name, data) = padded((b"D2B0", b"mpet"));
    let clean = strip(&webp(&profile(&[RED, (name, &data), CURVE])), "image/webp");
    assert_eq!(clean, webp(&colours));
    let clean = strip(&webp(&profile(&[(name, &data)])), "image/webp");
    assert!(!holds(&clean, b"ICCP"));

    // Tags that overlap are each copied, which must not make a file grow.
    let mut tables = vec![0; 48 + 256 + 1 + 256 + 7];
    tables[..16].copy_from_slice(b"mft1mft1\x01\x01\x01\0\x01\x01\x01\0");
    let mut overlapping = profile(&[(b"A2B0", &tables), (b"A2B1", &tables[4..])]);
    overlapping[148..152].copy_from_slice(&160_u32.to_be_bytes());
    overlapping.truncate(156 + tables.len());
    let clean = strip_image_metadata(&webp(&overlapping), "image/webp").unwrap();
    assert!(!holds(&clean, b"ICCP"));

    // One that is damaged, holds text where a colour belongs, or never ends
    // is dropped whole.
    let mut lying = profile(&[RED]);
    lying[140..144].fill(0xff);
    let text = [SECRET, b"\0\0"].concat();
    let endless = vec![0; 17 * 1024 * 1024];
    for bad in [
        &lying,
        &profile(&[(b"rXYZ", &text[..44])]),
        &profile(&[]),
        &endless,
    ] {
        let clean = strip_image_metadata(&png_with(&[png(bad)]), "image/png").unwrap();
        assert_eq!(clean, png_with(&[]));
    }
}

/// A strict reader refuses a profile without a description and a copyright, so
/// each has both, in the form of its version, and never the ones it came with.
#[test]
fn a_cleaned_profile_has_what_every_profile_must() {
    use moxcms::{ColorProfile, ProfileText};
    for version in [2, 4] {
        let mut dirty = display_profile();
        dirty[8..12].copy_from_slice(&[version, 0x10, 0, 0]);
        dirty[12..24].copy_from_slice(b"mntrRGB XYZ ");
        let clean = colours_only(&dirty).unwrap();
        assert!(!holds(&clean, SECRET));
        let tags: Vec<&[u8]> = clean[132..]
            .chunks(12)
            .take(4)
            .map(|row| &row[..4])
            .collect();
        assert_eq!(tags, [&b"rXYZ"[..], b"rTRC", b"desc", b"cprt"]);

        let read = ColorProfile::new_from_slice(&clean).unwrap();
        let text = |text: Option<ProfileText>| match text.unwrap() {
            ProfileText::PlainString(text) => (2, text),
            ProfileText::Description(text) => (2, text.ascii_string),
            ProfileText::Localizable(texts) => (4, texts[0].value.clone()),
        };
        assert_eq!(text(read.description), (version, "Colour profile".into()));
        assert_eq!(text(read.copyright), (version, "No copyright".into()));

        // That reader accepts less than the format asks for.
        let wide = |text: &str| text.bytes().flat_map(|c| [0, c]).collect::<Vec<u8>>();
        let mluc = b"mluc\0\0\0\0\0\0\0\x01\0\0\0\x0cenUS";
        let (name, rights) = if version == 4 {
            (
                [&mluc[..], b"\0\0\0\x1c\0\0\0\x1c", &wide("Colour profile")].concat(),
                [&mluc[..], b"\0\0\0\x18\0\0\0\x1c", &wide("No copyright")].concat(),
            )
        } else {
            let name = b"desc\0\0\0\0\0\0\0\x0fColour profile\0";
            (
                [&name[..], &[0; 78]].concat(),
                b"text\0\0\0\0No copyright\0".to_vec(),
            )
        };
        assert_eq!(tag(&clean, b"desc"), name);
        assert_eq!(tag(&clean, b"cprt"), rights);
    }
}

/// Bytes that the format reserves, or leaves to a maker, can hold anything.
#[test]
fn a_cleaned_profile_has_nothing_in_its_spare_bytes() {
    let stuffed = |spare: u8| {
        let head = |kind: &[u8; 4], rest: &[u8]| [&kind[..], &[spare; 4], rest].concat();
        let small = [&[1, 1, 2, spare][..], &[0; 36], &[5; 514], &[0; 2]].concat();
        let large = [&[1, 1, 2, spare][..], &[0; 36], &[0, 2, 0, 2], &[5; 12]].concat();
        let tags: [(&[u8; 4], Vec<u8>); 10] = [
            (b"rXYZ", head(b"XYZ ", &RED.1[8..])),
            (b"rTRC", head(b"curv", b"\0\0\0\x02\x01\x02\x03\x04")),
            (b"gTRC", head(b"para", &[0, 0, spare, spare, 0, 1, 0, 0])),
            (b"chad", head(b"sf32", &[1; 36])),
            (b"cicp", head(b"cicp", &[1, 13, 0, 1])),
            (b"A2B0", parts_tag(b"mAB ", b"", spare)),
            (b"B2A0", parts_tag(b"mBA ", b"", spare)),
            (b"A2B1", head(b"mft1", &small)),
            (b"B2A1", head(b"mft2", &large)),
            (b"gamt", head(b"mft1", &small)),
        ];
        let mut out = profile(&tags.each_ref().map(|(name, data)| (*name, &data[..])));
        for unused in [4..8, 10..12, 24..36, 40..66, 80..128] {
            out[unused].fill(spare);
        }
        (out, tags.map(|(name, _)| *name))
    };
    let (dirty, names) = stuffed(0xee);
    let (plain, _) = stuffed(0);
    let clean = colours_only(&dirty).unwrap();
    assert_eq!(clean, colours_only(&plain).unwrap());
    for name in &names {
        let (kept, whole) = (tag(&clean, name), tag(&plain, name));
        assert_eq!(kept, &whole[..kept.len()], "{}", name.escape_ascii());
        assert!(whole[kept.len()..].iter().all(|byte| *byte == 0));
    }

    let mut strange = plain;
    strange[67] = 4;
    assert_eq!(colours_only(&strange), None);
}

/// Blocks that look like part of the picture but may hold anything.
#[test]
fn nothing_hides_in_a_block_that_should_be_empty_or_unique() {
    let png = encode(ImageFormat::Png);
    let end = png.len() - 12;
    let stuffed = [&png[..end], &png_chunk(b"IEND", SECRET)].concat();
    strip_image_metadata(&stuffed, "image/png").unwrap_err();

    let clean = strip(&jpeg_with(&[segment(0xc8, SECRET)]), "image/jpeg");
    assert_eq!(clean, jpeg_with(&[]));

    let header = webp_chunk(b"VP8X", &[0, 0, 0, 0, 23, 0, 0, 15, 0, 0]);
    let twice = webp(&[header.clone(), header, webp_pixels()]);
    strip_image_metadata(&twice, "image/webp").unwrap_err();
    let empty_frame = webp(&[webp_chunk(b"ANMF", &[0; 16])]);
    strip_image_metadata(&empty_frame, "image/webp").unwrap_err();
}

#[test]
fn jpeg_loses_everything_but_its_rotation() {
    for little_endian in [true, false] {
        let dirty = [
            jpeg_with(&[
                segment(0xe1, &exif(little_endian, 6)),
                segment(0xe1, &[b"http://ns.adobe.com/xap/1.0/\0", SECRET].concat()),
                segment(0xe2, &[b"MPF\0", SECRET].concat()),
                segment(0xed, &[b"Photoshop 3.0\0", SECRET].concat()),
                segment(0xfe, SECRET),
            ]),
            SECRET.to_vec(),
        ]
        .concat();
        let clean = strip(&dirty, "image/jpeg");
        assert!(clean.ends_with(b"\xff\xd9"));
        assert!(holds(&clean, TURNED));
        assert!(!holds(&clean, b"MPF\0"));
    }
}

/// The one EXIF entry that stays: turn the picture this way.
const TURNED: &[u8] = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";

#[test]
fn png_keeps_only_its_rotation() {
    for little_endian in [true, false] {
        let block = |orientation| exif(little_endian, orientation)[6..].to_vec();
        let twice = [6, 3].map(|orientation| png_chunk(b"eXIf", &block(orientation)));
        let turned = strip(&png_with(&twice), "image/png");
        assert_eq!(turned, png_with(&[png_chunk(b"eXIf", TURNED)]));
        let upright = strip(&png_with(&[png_chunk(b"eXIf", &block(1))]), "image/png");
        assert_eq!(upright, png_with(&[]));
    }
}

#[test]
fn webp_keeps_only_its_rotation() {
    let header = |flags| webp_chunk(b"VP8X", &[flags, 0, 0, 0, 23, 0, 0, 15, 0, 0]);
    for prefix in [0, 6] {
        let exif = |orientation| webp_chunk(b"EXIF", &exif(true, orientation)[prefix..]);
        // Even if the header does not say there is one.
        let turned = strip(
            &webp(&[header(0), webp_pixels(), exif(6), exif(3)]),
            "image/webp",
        );
        assert_eq!(
            turned,
            webp(&[header(0x08), webp_pixels(), webp_chunk(b"EXIF", TURNED)])
        );
        let upright = strip(&webp(&[header(0x08), webp_pixels(), exif(1)]), "image/webp");
        assert_eq!(upright, webp(&[header(0), webp_pixels()]));
    }
}

#[test]
fn jpeg_thumbnail_goes() {
    let jfif = [b"JFIF\0\x01\x02\x00\0\x48\0\x48\x04\x01", SECRET].concat();
    let clean = strip(&jpeg_with(&[segment(0xe0, &jfif)]), "image/jpeg");
    assert!(!holds(&clean, b"Exif"), "an upright photo needs no EXIF");
}

#[test]
fn gif_keeps_frames_and_looping() {
    let plain = encode(ImageFormat::Gif);
    let palette_end = 13
        + if plain[10] & 0x80 == 0 {
            0
        } else {
            3 << ((plain[10] & 7) + 1)
        };
    let looping = b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0".to_vec();
    let sized = |data: &[u8]| [&[u8::try_from(data.len()).unwrap()], data, &[0]].concat();
    let dirty = [
        &plain[..palette_end],
        &looping,
        &[b"\x21\xfe".to_vec(), sized(SECRET)].concat(),
        &[b"\x21\xff\x0bXMP DataXMP".to_vec(), sized(SECRET)].concat(),
        &plain[palette_end..],
        SECRET,
    ]
    .concat();
    let clean = strip(&dirty, "image/gif");
    assert!(holds(&clean, &looping));
    assert!(clean.ends_with(b"\x3b"));
}

#[test]
fn webp_loses_hidden_chunks_and_their_flags() {
    let size = [23, 0, 0, 15, 0, 0];
    let header = |flags: u8| webp_chunk(b"VP8X", &[&[flags, 0, 0, 0], &size[..]].concat());
    let dirty = [
        webp(&[
            header(0x2c),
            webp_chunk(b"ICCP", SECRET),
            webp_pixels(),
            webp_chunk(b"EXIF", SECRET),
            webp_chunk(b"XMP ", SECRET),
        ]),
        SECRET.to_vec(),
    ]
    .concat();
    let clean = strip(&dirty, "image/webp");
    assert_eq!(clean, webp(&[header(0), webp_pixels()]));
}

#[test]
fn webp_frames_are_cleaned_too() {
    let frame_head = [0; 16];
    let frame =
        |extra: &[u8]| webp_chunk(b"ANMF", &[&frame_head[..], &webp_pixels(), extra].concat());
    let dirty = webp(&[frame(&webp_chunk(b"JUNK", SECRET))]);
    assert_eq!(
        strip_image_metadata(&dirty, "image/webp").unwrap(),
        webp(&[frame(&[])])
    );
}

/// The caller must never fall back to the original, so a file that cannot be
/// followed to its end is an error, wherever it is cut.
#[test]
fn a_file_cut_short_anywhere_is_refused() {
    for (format, mime) in [
        (ImageFormat::Png, "image/png"),
        (ImageFormat::Jpeg, "image/jpeg"),
        (ImageFormat::Gif, "image/gif"),
        (ImageFormat::WebP, "image/webp"),
    ] {
        let whole = encode(format);
        for len in 0..whole.len() {
            assert!(
                strip_image_metadata(&whole[..len], mime).is_err(),
                "{mime} cut to {len} of {} bytes",
                whole.len()
            );
        }
        assert!(strip_image_metadata(SECRET, mime).is_err());
    }
    assert!(strip_image_metadata(b"<svg/>", "image/svg+xml").is_err());
}
