//! Removes hidden data from an image before it leaves this computer.
//!
//! [`strip_image_metadata`] copies only the parts of the file a viewer needs
//! to draw the picture. It works from a list of what to keep, so location,
//! camera, author, comments, embedded thumbnails, unknown blocks, and anything
//! appended after the image are all left behind. Pixel data is copied as it
//! is, never re-encoded, so the picture loses no quality.
//!
//! A file it cannot follow from its first byte to its end marker is an error,
//! never a copy of the original: callers must not send the original instead.

use std::{
    collections::HashMap,
    io::{Read as _, Write as _},
};

use anyhow::{Context, Result, bail, ensure};

/// EXIF orientation that means "as stored".
const UPRIGHT: u8 = 1;

/// Returns `bytes` without anything a viewer does not need to draw it.
///
/// `mime` is the type sniffed from the bytes: `image/png`, `image/jpeg`,
/// `image/gif` or `image/webp`. What stays of a colour profile is its colours,
/// and of a photo's EXIF block its rotation.
pub fn strip_image_metadata(bytes: &[u8], mime: &str) -> Result<Vec<u8>> {
    match mime {
        "image/png" => strip_png(bytes),
        "image/jpeg" => strip_jpeg(bytes),
        "image/gif" => strip_gif(bytes),
        "image/webp" => strip_webp(bytes),
        other => bail!("Hidden data cannot be removed from {other} images"),
    }
}

/// Reads forward through a file, failing instead of running past its end.
struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (head, rest) = self
            .rest
            .split_at_checked(len)
            .context("The image file is cut short")?;
        self.rest = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into()?)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn expect(&mut self, magic: &[u8]) -> Result<()> {
        ensure!(
            self.take(magic.len())? == magic,
            "The image file is not what it claims to be"
        );
        Ok(())
    }
}

/// Far above any real colour profile; stops a small file from expanding
/// without end.
const MAX_PROFILE: usize = 16 * 1024 * 1024;

/// An ICC profile written again from what turns its numbers into colours.
///
/// The rest of a profile is text and private data: the maker, model and serial
/// number of the display it was measured on, a name its owner gave it, the
/// date. `None` for one that cannot be read, or that holds no colours.
pub fn colours_only(profile: &[u8]) -> Option<Vec<u8>> {
    const HEADER: usize = 128;
    let mut cursor = Cursor { rest: profile };
    let mut header: [u8; HEADER] = cursor.array().ok()?;
    if &header[36..40] != b"acsp" {
        return None;
    }
    // Who made it, for what device, when and where; its checksum; and what the
    // format reserves or leaves to the maker.
    for personal in [4..8, 10..12, 24..36, 40..66, 80..HEADER] {
        header[personal].fill(0);
    }
    // One of the four ways to fit colours that a device cannot show.
    if header[66] != 0 || header[67] > 3 {
        return None;
    }
    let count = u32::from_be_bytes(cursor.array().ok()?);
    let mut table: Vec<([u8; 4], usize, usize)> = Vec::new();
    let mut data = Vec::new();
    // Tags often share their data, such as one curve for all three colours.
    let mut copied = HashMap::new();
    for _ in 0..count {
        let name: [u8; 4] = cursor.array().ok()?;
        let at = usize::try_from(u32::from_be_bytes(cursor.array().ok()?)).ok()?;
        let len = usize::try_from(u32::from_be_bytes(cursor.array().ok()?)).ok()?;
        let draws = matches!(
            &name,
            b"wtpt"
                | b"bkpt"
                | b"chad"
                | b"cicp"
                | b"rXYZ"
                | b"gXYZ"
                | b"bXYZ"
                | b"rTRC"
                | b"gTRC"
                | b"bTRC"
                | b"kTRC"
                | b"A2B0"
                | b"A2B1"
                | b"A2B2"
                | b"B2A0"
                | b"B2A1"
                | b"B2A2"
                | b"gamt"
        );
        if !draws || table.iter().any(|(known, ..)| known == &name) {
            continue;
        }
        let tag = profile.get(at..at.checked_add(len)?)?;
        let (copy, len) = match copied.get(&(at, len)) {
            Some(copy) => *copy,
            None => {
                let tag = numbers_only(tag)?;
                let copy = (data.len(), tag.len());
                push_aligned(&mut data, &tag);
                *copied.entry((at, len)).or_insert(copy)
            }
        };
        // Tags that overlap could make a small profile grow without end.
        if data.len() > profile.len() {
            return None;
        }
        table.push((name, copy, len));
    }
    // Primaries with their curves, one curve for gray, or a table.
    let has_colours = |(name, ..): &([u8; 4], usize, usize)| {
        matches!(name, b"rXYZ" | b"kTRC" | b"A2B0" | b"A2B1" | b"A2B2")
    };
    if !table.iter().any(has_colours) {
        return None;
    }
    // Every profile must have these two. They say the same in each.
    for (name, words) in [(b"desc", "Colour profile"), (b"cprt", "No copyright")] {
        let tag = text_tag(name, words, header[8])?;
        table.push((*name, data.len(), tag.len()));
        push_aligned(&mut data, &tag);
    }
    let start = HEADER + 4 + 12 * table.len();
    let number = |value: usize| u32::try_from(value).ok().map(u32::to_be_bytes);
    header[..4].copy_from_slice(&number(start + data.len())?);
    let mut out = header.to_vec();
    out.extend_from_slice(&number(table.len())?);
    for (name, copy, len) in table {
        out.extend_from_slice(&name);
        out.extend_from_slice(&number(start + copy)?);
        out.extend_from_slice(&number(len)?);
    }
    out.extend_from_slice(&data);
    Some(out)
}

/// `words` in the form a profile of this major `version` holds text in.
fn text_tag(name: &[u8; 4], words: &str, version: u8) -> Option<Vec<u8>> {
    let number = |value: usize| u32::try_from(value).ok().map(u32::to_be_bytes);
    Some(if version >= 4 {
        let text: Vec<u8> = words.encode_utf16().flat_map(u16::to_be_bytes).collect();
        // One text of 12 bytes about it, which it follows.
        let head = b"mluc\0\0\0\0\0\0\0\x01\0\0\0\x0cenUS";
        [&head[..], &number(text.len())?, &number(28)?, &text].concat()
    } else if name == b"desc" {
        // The same text in Unicode and for early Macs may be empty.
        let others = [0; 4 + 4 + 2 + 1 + 67];
        let len = number(words.len() + 1)?;
        [&b"desc\0\0\0\0"[..], &len, words.as_bytes(), b"\0", &others].concat()
    } else {
        [&b"text\0\0\0\0"[..], words.as_bytes(), b"\0"].concat()
    })
}

fn push_aligned(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// The data of a profile's tag, without anything after its last number or in
/// the bytes the format reserves; `None` if it does not hold numbers.
fn numbers_only(tag: &[u8]) -> Option<Vec<u8>> {
    if matches!(tag.get(..4)?, b"mAB " | b"mBA ") {
        return parts_only(tag);
    }
    let mut numbers = tag.get(..numbers_len(tag)?)?.to_vec();
    numbers[4..8].fill(0);
    match &tag[..4] {
        b"para" => numbers[10..12].fill(0),
        b"mft1" | b"mft2" => numbers[11] = 0,
        _ => {}
    }
    Some(numbers)
}

/// An `mAB ` or `mBA ` tag written again from its parts. They lie where it says,
/// with anything in between.
fn parts_only(tag: &[u8]) -> Option<Vec<u8>> {
    let [into, out] = *tag.get(8..)?.first_chunk()?;
    if into == 0 || out == 0 {
        return None;
    }
    // The curves of the device's channels, and of the colour space between.
    let (device, between) = match &tag[..4] {
        b"mAB " => (into, out),
        _ => (out, into),
    };
    let mut parts = [&tag[..4], &[0; 4], &[into, out], &[0; 22]].concat();
    let mut copied = HashMap::new();
    for (field, curves) in [(12, between), (16, 0), (20, between), (24, 0), (28, device)] {
        let from = u32::from_be_bytes(*tag.get(field..)?.first_chunk()?);
        let mut from = usize::try_from(from).ok()?;
        if from == 0 {
            continue;
        }
        // Often one set of curves serves twice.
        let copy = *copied.entry((from, curves)).or_insert(parts.len());
        let is_copied = curves > 0 && copy < parts.len();
        let copy = if is_copied { copy } else { parts.len() };
        parts[field..field + 4].copy_from_slice(&u32::try_from(copy).ok()?.to_be_bytes());
        if is_copied {
            continue;
        }
        match field {
            // A matrix of three by four.
            16 => push_aligned(&mut parts, tag.get(from..)?.get(..12 * 4)?),
            // The size of the table along each channel, and its numbers.
            24 => {
                let table = tag.get(from..)?;
                let sizes = table.get(..16)?.get(..usize::from(into))?;
                let bytes = *table.get(16)?;
                if !matches!(bytes, 1 | 2) {
                    return None;
                }
                let numbers = sizes
                    .iter()
                    .chain([&out, &bytes])
                    .try_fold(1_usize, |all, size| all.checked_mul(usize::from(*size)))?;
                let mut head = [0; 20];
                head[..sizes.len()].copy_from_slice(sizes);
                head[16] = bytes;
                parts.extend_from_slice(&head);
                push_aligned(&mut parts, table.get(20..)?.get(..numbers)?);
            }
            _ => {
                for _ in 0..curves {
                    let curve = tag.get(from..)?;
                    if !matches!(curve.get(..4)?, b"curv" | b"para") {
                        return None;
                    }
                    let curve = numbers_only(curve)?;
                    push_aligned(&mut parts, &curve);
                    from = from.checked_add(curve.len())?.checked_next_multiple_of(4)?;
                }
            }
        }
    }
    Some(parts)
}

/// How long the numbers of a tag are, with what comes before them.
fn numbers_len(tag: &[u8]) -> Option<usize> {
    let short = |at: usize| {
        Some(usize::from(u16::from_be_bytes(
            *tag.get(at..)?.first_chunk()?,
        )))
    };
    Some(match tag.get(..4)? {
        b"XYZ " => 20,
        b"cicp" => 12,
        // A matrix of three by three.
        b"sf32" => 8 + 9 * 4,
        b"curv" => {
            let count = u32::from_be_bytes(*tag.get(8..)?.first_chunk()?);
            usize::try_from(count)
                .ok()?
                .checked_mul(2)?
                .checked_add(12)?
        }
        b"para" => 12 + 4 * [1, 3, 4, 5, 7].get(short(8)?)?,
        // A curve for each channel in, a grid of colours, and a curve for each
        // channel out, in bytes or in pairs of them.
        kind @ (b"mft1" | b"mft2") => {
            let [into, out, grid] = tag.get(8..)?.first_chunk()?.map(usize::from);
            let (start, size, curves) = match kind {
                b"mft1" => (48, 1, 256 * (into + out)),
                _ => (52, 2, short(48)? * into + short(50)? * out),
            };
            let grid = grid.checked_pow(u32::try_from(into).ok()?)?;
            let numbers = grid.checked_mul(out)?.checked_add(curves)?;
            numbers.checked_mul(size)?.checked_add(start)?
        }
        _ => return None,
    })
}

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

fn strip_png(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut cursor = Cursor { rest: bytes };
    cursor.expect(PNG_MAGIC)?;
    let mut out = PNG_MAGIC.to_vec();
    let (mut has_profile, mut has_rotation) = (false, false);
    let (mut first, mut has_pixels) = (true, false);
    loop {
        let chunk = cursor.rest;
        let len = usize::try_from(u32::from_be_bytes(cursor.array()?))?;
        let kind: [u8; 4] = cursor.array()?;
        let data = cursor.take(len)?;
        cursor.take(4)?;
        ensure!(
            first == (&kind == b"IHDR"),
            "The PNG file does not start with its header"
        );
        first = false;
        let keep = match &kind {
            b"IHDR" | b"PLTE" | b"IDAT" | b"IEND" | b"tRNS" | b"cHRM" | b"gAMA" | b"sBIT"
            | b"sRGB" | b"cICP" | b"mDCV" | b"cLLI" | b"bKGD" | b"pHYs" | b"acTL" | b"fcTL"
            | b"fdAT" => true,
            b"iCCP" => {
                if !std::mem::replace(&mut has_profile, true)
                    && let Some(profile) = png_profile(data).as_deref().and_then(colours_only)
                {
                    let mut chunk = b"icc\0\0".to_vec();
                    let level = flate2::Compression::default();
                    let mut zlib = flate2::write::ZlibEncoder::new(&mut chunk, level);
                    zlib.write_all(&profile)?;
                    zlib.finish()?;
                    push_png_chunk(&mut out, &kind, &chunk)?;
                }
                false
            }
            b"eXIf" => {
                if !has_rotation && let Some(rotation) = rotation_only(data) {
                    has_rotation = true;
                    push_png_chunk(&mut out, &kind, &rotation)?;
                }
                false
            }
            _ => false,
        };
        if keep {
            // Length, type and checksum around the data.
            out.extend_from_slice(&chunk[..len + 12]);
        }
        has_pixels |= &kind == b"IDAT";
        if &kind == b"IEND" {
            ensure!(data.is_empty(), "The PNG file is damaged");
            ensure!(has_pixels, "The PNG file holds no picture");
            return Ok(out);
        }
    }
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) -> Result<()> {
    let mut checksum = flate2::Crc::new();
    checksum.update(kind);
    checksum.update(data);
    out.extend_from_slice(&u32::try_from(data.len())?.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&checksum.sum().to_be_bytes());
    Ok(())
}

/// The ICC profile inside an `iCCP` chunk: a name, a zero, a compression
/// method and the compressed profile.
fn png_profile(data: &[u8]) -> Option<Vec<u8>> {
    let name_end = data.iter().position(|&byte| byte == 0)?;
    let compressed = data.get(name_end + 2..)?;
    let mut profile = Vec::new();
    flate2::read::ZlibDecoder::new(compressed)
        .take(MAX_PROFILE as u64 + 1)
        .read_to_end(&mut profile)
        .ok()?;
    (profile.len() <= MAX_PROFILE).then_some(profile)
}

fn strip_jpeg(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut cursor = Cursor { rest: bytes };
    cursor.expect(b"\xff\xd8")?;
    let mut density: Option<[u8; 7]> = None;
    let mut rotation = None;
    let mut profile: Vec<&[u8]> = Vec::new();
    let mut body = Vec::with_capacity(bytes.len());
    let (mut has_frame, mut has_scan) = (false, false);
    loop {
        ensure!(cursor.byte()? == 0xff, "The JPEG file is damaged");
        let mut marker = cursor.byte()?;
        while marker == 0xff {
            marker = cursor.byte()?;
        }
        if marker == 0xd9 {
            break;
        }
        let len = usize::from(u16::from_be_bytes(cursor.array()?));
        let data = cursor.take(len.checked_sub(2).context("The JPEG file is damaged")?)?;
        match marker {
            0xe0 => {
                if let Some(rest) = data.strip_prefix(b"JFIF\0") {
                    density = density.or(rest.first_chunk().copied());
                }
            }
            0xe1 => {
                if let Some(tiff) = data.strip_prefix(b"Exif\0\0") {
                    rotation = rotation.or(rotation_only(tiff));
                }
            }
            0xe2 if data.starts_with(b"ICC_PROFILE\0") => profile.push(data),
            // Adobe's colour transform, without which CMYK and some RGB files
            // draw in the wrong colours.
            0xee if data.len() >= 12 && data.starts_with(b"Adobe") => {
                push_segment(&mut body, marker, &data[..12])?;
            }
            // Frame headers, tables, restart interval and line count.
            0xc0..=0xc7 | 0xc9..=0xcf | 0xdb | 0xdc | 0xdd => {
                has_frame |= !matches!(marker, 0xc4 | 0xcc);
                push_segment(&mut body, marker, data)?;
            }
            0xda => {
                has_scan = true;
                push_segment(&mut body, marker, data)?;
                body.extend_from_slice(cursor.take(scan_len(cursor.rest)?)?);
            }
            // Any other application block, extensions, and comments.
            0xc8 | 0xe0.. => {}
            _ => bail!("The JPEG file is damaged"),
        }
    }
    ensure!(has_frame && has_scan, "The JPEG file holds no picture");

    let mut out = b"\xff\xd8".to_vec();
    if let Some(density) = density {
        // Version, units and density; the thumbnail that may follow is dropped.
        let mut jfif = b"JFIF\0".to_vec();
        jfif.extend_from_slice(&density);
        jfif.extend_from_slice(&[0, 0]);
        push_segment(&mut out, 0xe0, &jfif)?;
    }
    if let Some(rotation) = rotation {
        push_segment(&mut out, 0xe1, &[b"Exif\0\0", &rotation[..]].concat())?;
    }
    if let Some(profile) = jpeg_profile(profile).as_deref().and_then(colours_only) {
        // The most a segment holds after its length and the profile's header.
        let parts = profile.chunks(usize::from(u16::MAX) - 2 - 14);
        // A file can hold no more parts, so a longer profile is left out.
        let count = u8::try_from(parts.len()).unwrap_or_default();
        for (number, part) in (1..=count).zip(parts) {
            let header = [b"ICC_PROFILE\0", &[number, count][..]].concat();
            push_segment(&mut out, 0xe2, &[&header, part].concat())?;
        }
    }
    out.extend_from_slice(&body);
    out.extend_from_slice(b"\xff\xd9");
    Ok(out)
}

/// The ICC profile split over `parts`, each after its name, its place counted
/// from one, and how many there are; in any order, but whole.
fn jpeg_profile(mut parts: Vec<&[u8]>) -> Option<Vec<u8>> {
    parts.sort_by_key(|part| part.get(12).copied());
    let count = u8::try_from(parts.len()).ok()?;
    let mut profile = Vec::new();
    for (number, part) in (1..=count).zip(parts) {
        let (header, data) = part.split_at_checked(14)?;
        if header[12..] != [number, count] {
            return None;
        }
        profile.extend_from_slice(data);
    }
    Some(profile)
}

fn push_segment(out: &mut Vec<u8>, marker: u8, data: &[u8]) -> Result<()> {
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&u16::try_from(data.len() + 2)?.to_be_bytes());
    out.extend_from_slice(data);
    Ok(())
}

/// Length of the compressed pixels at the start of `rest`: up to the next
/// marker that is neither an escaped `0xff` nor a restart marker.
fn scan_len(rest: &[u8]) -> Result<usize> {
    rest.windows(2)
        .position(|pair| pair[0] == 0xff && !matches!(pair[1], 0x00 | 0xd0..=0xd7 | 0xff))
        .context("The image file is cut short")
}

/// An EXIF block that says only how to turn the picture `tiff` belongs to;
/// `None` if it is upright already.
fn rotation_only(tiff: &[u8]) -> Option<[u8; 26]> {
    let mut block = *b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\0\0\0\0\0\0\0";
    block[19] = exif_orientation(tiff).filter(|&orientation| orientation != UPRIGHT)?;
    Some(block)
}

/// The rotation recorded in the first directory of an EXIF block.
fn exif_orientation(tiff: &[u8]) -> Option<u8> {
    const ORIENTATION: u16 = 0x0112;
    let big_endian = match tiff.get(..4)? {
        b"MM\0\x2a" => true,
        b"II\x2a\0" => false,
        _ => return None,
    };
    let short = |at: usize| -> Option<u16> {
        let raw = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if big_endian {
            u16::from_be_bytes(raw)
        } else {
            u16::from_le_bytes(raw)
        })
    };
    let raw_offset = tiff.get(4..8)?.try_into().ok()?;
    let directory = usize::try_from(if big_endian {
        u32::from_be_bytes(raw_offset)
    } else {
        u32::from_le_bytes(raw_offset)
    })
    .ok()?;
    let entries = usize::from(short(directory)?);
    (0..entries)
        .map_while(|index| directory.checked_add(2 + index * 12))
        .find(|&at| short(at) == Some(ORIENTATION))
        .and_then(|at| short(at.checked_add(8)?))
        .and_then(|value| u8::try_from(value).ok())
        .filter(|value| (1..=8).contains(value))
}

fn strip_gif(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut cursor = Cursor { rest: bytes };
    let magic: [u8; 6] = cursor.array()?;
    ensure!(
        matches!(&magic, b"GIF87a" | b"GIF89a"),
        "The image file is not what it claims to be"
    );
    let mut out = magic.to_vec();
    let screen: [u8; 7] = cursor.array()?;
    out.extend_from_slice(&screen);
    out.extend_from_slice(cursor.take(gif_palette_len(screen[4]))?);
    let mut has_pixels = false;
    loop {
        match cursor.byte()? {
            0x3b => {
                ensure!(has_pixels, "The GIF file holds no picture");
                out.push(0x3b);
                return Ok(out);
            }
            0x2c => {
                has_pixels = true;
                let descriptor: [u8; 9] = cursor.array()?;
                out.push(0x2c);
                out.extend_from_slice(&descriptor);
                out.extend_from_slice(cursor.take(gif_palette_len(descriptor[8]))?);
                out.push(cursor.byte()?);
                out.extend_from_slice(gif_blocks(&mut cursor)?);
            }
            0x21 => {
                let label = cursor.byte()?;
                let blocks = gif_blocks(&mut cursor)?;
                // Frame timing and transparency, and how often to loop. Comments,
                // hidden text and other programs' blocks go.
                let loops = label == 0xff
                    && blocks.len() == 17
                    && (blocks.starts_with(b"\x0bNETSCAPE2.0\x03\x01")
                        || blocks.starts_with(b"\x0bANIMEXTS1.0\x03\x01"));
                let timing = label == 0xf9 && blocks.len() == 6 && blocks[0] == 4;
                if timing || loops {
                    out.extend_from_slice(&[0x21, label]);
                    out.extend_from_slice(blocks);
                }
            }
            _ => bail!("The GIF file is damaged"),
        }
    }
}

fn gif_palette_len(flags: u8) -> usize {
    if flags & 0x80 == 0 {
        0
    } else {
        3 << ((flags & 0x07) + 1)
    }
}

/// A run of length-prefixed blocks, with the zero that ends it.
fn gif_blocks<'a>(cursor: &mut Cursor<'a>) -> Result<&'a [u8]> {
    let start = cursor.rest;
    let mut len = 0;
    loop {
        let size = usize::from(cursor.byte()?);
        cursor.take(size)?;
        len += size + 1;
        if size == 0 {
            return Ok(&start[..len]);
        }
    }
}

fn strip_webp(bytes: &[u8]) -> Result<Vec<u8>> {
    const HAS_PROFILE: u8 = 0x20;
    const HAS_EXIF: u8 = 0x08;
    const HAS_XMP: u8 = 0x04;
    let mut cursor = Cursor { rest: bytes };
    cursor.expect(b"RIFF")?;
    let len = usize::try_from(u32::from_le_bytes(cursor.array()?))?;
    let mut chunks = Cursor {
        rest: cursor.take(len)?,
    };
    chunks.expect(b"WEBP")?;
    let mut body = b"WEBP".to_vec();
    let mut header_at = None;
    let (mut kept_profile, mut kept_rotation, mut has_pixels) = (false, false, false);
    while !chunks.rest.is_empty() {
        let (kind, data) = webp_chunk(&mut chunks)?;
        match &kind {
            b"VP8X" => {
                let is_first = body.len() == b"WEBP".len();
                ensure!(data.len() == 10 && is_first, "The WebP file is damaged");
                header_at = Some(body.len() + 8);
                push_webp_chunk(&mut body, &kind, data)?;
            }
            b"VP8 " | b"VP8L" => {
                has_pixels = true;
                push_webp_chunk(&mut body, &kind, data)?;
            }
            b"ALPH" | b"ANIM" => push_webp_chunk(&mut body, &kind, data)?,
            b"ANMF" => {
                let mut frame = Cursor { rest: data };
                let mut kept = frame.take(16)?.to_vec();
                while !frame.rest.is_empty() {
                    let (kind, data) = webp_chunk(&mut frame)?;
                    if matches!(&kind, b"ALPH" | b"VP8 " | b"VP8L") {
                        has_pixels |= &kind != b"ALPH";
                        push_webp_chunk(&mut kept, &kind, data)?;
                    }
                }
                push_webp_chunk(&mut body, &kind, &kept)?;
            }
            b"ICCP" if header_at.is_some() && !kept_profile => {
                if let Some(profile) = colours_only(data) {
                    kept_profile = true;
                    push_webp_chunk(&mut body, &kind, &profile)?;
                }
            }
            // Some writers put JPEG's prefix before the block.
            b"EXIF" if header_at.is_some() && !kept_rotation => {
                let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
                if let Some(rotation) = rotation_only(tiff) {
                    kept_rotation = true;
                    push_webp_chunk(&mut body, &kind, &rotation)?;
                }
            }
            _ => {}
        }
    }
    ensure!(has_pixels, "The WebP file holds no picture");
    if let Some(at) = header_at {
        body[at] &= !(HAS_PROFILE | HAS_EXIF | HAS_XMP);
        if kept_profile {
            body[at] |= HAS_PROFILE;
        }
        if kept_rotation {
            body[at] |= HAS_EXIF;
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(body.len())?.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

fn webp_chunk<'a>(cursor: &mut Cursor<'a>) -> Result<([u8; 4], &'a [u8])> {
    let kind = cursor.array()?;
    let len = usize::try_from(u32::from_le_bytes(cursor.array()?))?;
    let data = cursor.take(len)?;
    // An odd length is padded, though some writers leave the last pad out.
    if len % 2 == 1 && !cursor.rest.is_empty() {
        cursor.byte()?;
    }
    Ok((kind, data))
}

fn push_webp_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) -> Result<()> {
    out.extend_from_slice(kind);
    out.extend_from_slice(&u32::try_from(data.len())?.to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    Ok(())
}
