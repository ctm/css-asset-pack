//! The picture a pack's manifest names as its `thumbnail`: which of the
//! three formats it may have it is in, its size in pixels and whether it is
//! animated, all read from its bytes. A pack comes from a stranger, so the
//! readers here only step through slices of the bytes they are given: no
//! length a header declares is allocated, and one that runs past the end is
//! refused.

use crate::Error;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The most pixels a PNG may be wide or high, 2^31 - 1.
const PNG_MAX_SIDE: u32 = u32::MAX >> 1;

/// A width and a height, in pixels.
type Size = (u32, u32);

/// What a picture's headers declare.
struct Header {
    size: Size,
    is_animated: bool,
}

/// What reads the header of a picture of one format, `None` when the picture
/// is cut short or damaged.
type HeaderReader = fn(&[u8]) -> Option<Header>;

/// The picture a pack's manifest names as its `thumbnail`, a PNG, JPEG or
/// WebP by its bytes, whatever its entry's name ends in. Its headers are
/// read and its pixels are not decoded, so a picture whose pixel data is
/// corrupt is not refused. What a picture must be beyond that, its shape, the
/// most bytes it may be or that it is a still one, is the host's to judge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    bytes: Vec<u8>,
    media_type: &'static str,
    width: u32,
    height: u32,
    is_animated: bool,
}

impl Picture {
    /// The picture `bytes`, the entry `name` of a pack, hold.
    pub(crate) fn read(name: &str, bytes: Vec<u8>) -> Result<Self, Error> {
        let (media_type, header): (_, HeaderReader) = if bytes.starts_with(PNG_SIGNATURE) {
            ("image/png", png_header)
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            ("image/jpeg", jpeg_header)
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            ("image/webp", webp_header)
        } else {
            return Err(Error::ThumbnailNotAPicture(name.to_string()));
        };
        let Header {
            size: (width, height),
            is_animated,
        } = header(&bytes)
            .filter(|header| header.size.0 > 0 && header.size.1 > 0)
            .ok_or_else(|| Error::ThumbnailDamaged {
                name: name.to_string(),
                media_type,
            })?;
        Ok(Self {
            bytes,
            media_type,
            width,
            height,
            is_animated,
        })
    }

    /// The picture's file, as the pack holds it.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `image/png`, `image/jpeg` or `image/webp`.
    pub fn media_type(&self) -> &'static str {
        self.media_type
    }

    /// The width the file declares, in pixels, never 0. An Exif orientation,
    /// by which a browser may show the picture turned on its side, is not
    /// applied.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height the file declares, in pixels, as [`Picture::width`] is the
    /// width.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Whether the file declares itself animated: a PNG by an acTL chunk
    /// before its first IDAT, a WebP by the animation bit of its VP8X chunk,
    /// a JPEG never. The frames are not counted, so a file that declares an
    /// animation and holds one frame or none is animated here.
    pub fn is_animated(&self) -> bool {
        self.is_animated
    }
}

/// The next `N` bytes of `rest`, which is left after them.
fn array<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
    let (array, after) = rest.split_first_chunk()?;
    *rest = after;
    Some(*array)
}

/// The next `length` bytes of `rest`, which is left after them.
fn take<'a>(rest: &mut &'a [u8], length: u32) -> Option<&'a [u8]> {
    let (taken, after) = rest.split_at_checked(usize::try_from(length).ok()?)?;
    *rest = after;
    Some(taken)
}

/// The size the IHDR chunk of the PNG `bytes` declares, and whether an acTL
/// chunk comes before the first IDAT; one after it is out of place and
/// ignored. `None` unless the IHDR is first and alone and every chunk to the
/// IEND is whole, an IDAT among them.
fn png_header(bytes: &[u8]) -> Option<Header> {
    let mut rest = bytes.get(PNG_SIGNATURE.len()..)?;
    let mut size = None;
    let mut has_data = false;
    let mut is_animated = false;
    loop {
        let length = u32::from_be_bytes(array(&mut rest)?);
        let kind: [u8; 4] = array(&mut rest)?;
        let mut data = take(&mut rest, length)?;
        let _crc: [u8; 4] = array(&mut rest)?;
        match (&kind, size) {
            (b"IHDR", None) if length == 13 => {
                let width = u32::from_be_bytes(array(&mut data)?);
                let height = u32::from_be_bytes(array(&mut data)?);
                if width.max(height) > PNG_MAX_SIDE {
                    return None;
                }
                size = Some((width, height));
            }
            (b"IHDR", _) | (_, None) => return None,
            (b"acTL", _) if !has_data => is_animated = true,
            (b"IDAT", _) => has_data = true,
            (b"IEND", Some(size)) => return has_data.then_some(Header { size, is_animated }),
            _ => {}
        }
    }
}

/// The size the frame header of the JPEG `bytes` declares, `None` unless
/// there is one alone before the first scan, every segment to that scan is
/// whole and an end-of-image marker follows it.
fn jpeg_header(bytes: &[u8]) -> Option<Header> {
    let mut rest = bytes.get(2..)?;
    let mut size = None;
    loop {
        let [mut marker] = array(&mut rest)?;
        if marker != 0xff {
            return None;
        }
        while marker == 0xff {
            [marker] = array(&mut rest)?;
        }
        // Only a marker of a segment, which has a length, may come before
        // the first scan.
        if marker < 0xc0 || (0xd0..=0xd9).contains(&marker) {
            return None;
        }
        let length = u16::from_be_bytes(array(&mut rest)?).checked_sub(2)?;
        let segment = take(&mut rest, u32::from(length))?;
        match marker {
            // Huffman tables, a reserved marker and arithmetic conditioning,
            // the three of this range that are no frame header.
            0xc4 | 0xc8 | 0xcc => {}
            0xc0..=0xcf => {
                let &[_precision, h1, h0, w1, w0, components, ref each @ ..] = segment else {
                    return None;
                };
                if size.is_some() || components == 0 || each.len() != 3 * usize::from(components) {
                    return None;
                }
                size = Some((
                    u16::from_be_bytes([w1, w0]).into(),
                    u16::from_be_bytes([h1, h0]).into(),
                ));
            }
            // An 0xff of a scan's data is followed by a 0, so this pair ends the
            // picture.
            0xda => {
                let has_end = rest.windows(2).any(|pair| pair == [0xff, 0xd9]);
                return size.filter(|_| has_end).map(|size| Header {
                    size,
                    is_animated: false,
                });
            }
            _ => {}
        }
    }
}

/// The size of the WebP `bytes`: its canvas's when it has a VP8X chunk, its
/// one image's otherwise. The VP8X chunk's animation bit alone makes it
/// animated. `None` unless the file is as long as it declares and holds a
/// still image, of the canvas's size if there is one, or, with that bit set,
/// an animation's frame.
fn webp_header(bytes: &[u8]) -> Option<Header> {
    let mut rest = bytes.get(4..)?;
    let length = u32::from_le_bytes(array(&mut rest)?);
    let mut riff = take(&mut rest, length)?;
    let _webp: [u8; 4] = array(&mut riff)?;
    let mut canvas = None;
    let mut is_animated = false;
    loop {
        let kind: [u8; 4] = array(&mut riff)?;
        let length = u32::from_le_bytes(array(&mut riff)?);
        let data = take(&mut riff, length)?;
        // A chunk of odd length is padded with one byte.
        if length % 2 == 1 {
            riff = riff.get(1..).unwrap_or_default();
        }
        let image = match (&kind, canvas) {
            (b"VP8 ", _) => vp8_size(data)?,
            (b"VP8L", _) => vp8l_size(data)?,
            (b"VP8X", None) => {
                let &[flags, _, _, _, w0, w1, w2, h0, h1, h2] = data else {
                    return None;
                };
                is_animated = flags & 0x02 != 0;
                canvas = Some((
                    u32::from_le_bytes([w0, w1, w2, 0]) + 1,
                    u32::from_le_bytes([h0, h1, h2, 0]) + 1,
                ));
                continue;
            }
            (_, None) => return None,
            (b"ANMF", Some(size)) if is_animated => return Some(Header { size, is_animated }),
            _ => continue,
        };
        return canvas
            .is_none_or(|canvas| canvas == image)
            .then_some(Header {
                size: image,
                is_animated,
            });
    }
}

/// The size a lossy WebP image declares in its key frame's header. The top
/// two bits of each side are a scale browsers do not apply.
fn vp8_size(data: &[u8]) -> Option<Size> {
    let &[tag, _, _, 0x9d, 0x01, 0x2a, w0, w1, h0, h1, ..] = data else {
        return None;
    };
    let side = |bytes| u32::from(u16::from_le_bytes(bytes) & 0x3fff);
    (tag & 1 == 0).then_some((side([w0, w1]), side([h0, h1])))
}

/// The size a lossless WebP image declares: 14 bits a side, each one less
/// than the side, then a bit for alpha and a version of three bits, 0.
fn vp8l_size(data: &[u8]) -> Option<Size> {
    let &[0x2f, b0, b1, b2, b3, ..] = data else {
        return None;
    };
    let bits = u32::from_le_bytes([b0, b1, b2, b3]);
    (bits >> 29 == 0).then_some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = include_bytes!("../test-data/picture/truecolor.png");
    const JPEG: &[u8] = include_bytes!("../test-data/picture/baseline.jpg");
    const LOSSY: &[u8] = include_bytes!("../test-data/picture/lossy.webp");
    const LOSSLESS: &[u8] = include_bytes!("../test-data/picture/lossless.webp");
    const EXTENDED: &[u8] = include_bytes!("../test-data/picture/extended.webp");
    const ANIMATED_PNG: &[u8] = include_bytes!("../test-data/picture/animated.png");
    const ANIMATED_WEBP: &[u8] = include_bytes!("../test-data/picture/animated.webp");

    /// A picture of each kind an encoder writes, each 32 by 18 pixels.
    const PICTURES: [(&str, &[u8]); 8] = [
        ("image/png", PNG),
        ("image/png", ANIMATED_PNG),
        ("image/jpeg", JPEG),
        (
            "image/jpeg",
            include_bytes!("../test-data/picture/progressive.jpg"),
        ),
        ("image/webp", LOSSY),
        ("image/webp", LOSSLESS),
        ("image/webp", EXTENDED),
        ("image/webp", ANIMATED_WEBP),
    ];

    fn read(bytes: &[u8]) -> Result<Picture, Error> {
        Picture::read("p", bytes.to_vec())
    }

    fn is_damaged(bytes: &[u8]) -> bool {
        matches!(read(bytes), Err(Error::ThumbnailDamaged { name, .. }) if name == "p")
    }

    /// `bytes` with those from `at` replaced by `with`.
    fn patched(bytes: &[u8], at: usize, with: &[u8]) -> Vec<u8> {
        let mut bytes = bytes.to_vec();
        bytes.splice(at..at + with.len(), with.iter().copied());
        bytes
    }

    /// Where `needle` first is in `bytes`.
    fn position(bytes: &[u8], needle: &[u8]) -> Result<usize, &'static str> {
        bytes
            .windows(needle.len())
            .position(|window| window == needle)
            .ok_or("no such bytes")
    }

    #[test]
    fn reads_each_format() -> Result<(), Error> {
        for (media_type, bytes) in PICTURES {
            let picture = read(bytes)?;
            assert_eq!(picture.media_type(), media_type);
            assert_eq!((picture.width(), picture.height()), (32, 18));
            assert_eq!(picture.bytes(), bytes);
            assert_eq!(
                picture.is_animated(),
                [ANIMATED_PNG, ANIMATED_WEBP].contains(&bytes)
            );
        }
        let photograph = read(include_bytes!("../test-data/easter-egg.jpg"))?;
        assert_eq!((photograph.width(), photograph.height()), (625, 350));
        Ok(())
    }

    // An acTL makes a PNG animated by where it is, not by the frames it
    // counts.
    //
    // Falsification: `png_header` taking an acTL wherever it is fails it.
    #[test]
    fn a_png_is_animated_by_an_actl_before_its_data() -> Result<(), Box<dyn std::error::Error>> {
        // A chunk's length comes before its name, and an acTL is 20 bytes: a
        // length, a name, a count of frames, a count of plays and a checksum.
        let start = position(ANIMATED_PNG, b"acTL")? - 4;
        for frames in [0, 1, u32::MAX] {
            let counted = patched(ANIMATED_PNG, start + 8, &frames.to_be_bytes());
            assert!(read(&counted)?.is_animated(), "{frames} frames");
        }
        let (before, rest) = ANIMATED_PNG.split_at(start);
        let (actl, after) = rest.split_at(20);
        assert!(!read(&[before, after].concat())?.is_animated(), "no acTL");
        let (data, end) = after.split_at(after.len() - 12);
        let late = [before, data, actl, end].concat();
        assert!(!read(&late)?.is_animated(), "an acTL after the data");
        Ok(())
    }

    // The animation bit makes a WebP animated, whatever chunks follow.
    //
    // Falsification: `webp_header` calling a file animated for its ANMF
    // chunk, not its bit, fails it.
    #[test]
    fn a_webp_is_animated_by_its_animation_bit() -> Result<(), Box<dyn std::error::Error>> {
        // The VP8X chunk's flags are at 20.
        let bit_alone = patched(EXTENDED, 20, &[EXTENDED[20] | 0x02]);
        assert!(
            read(&bit_alone)?.is_animated(),
            "a still image, the bit set"
        );
        let frame_alone = patched(ANIMATED_WEBP, 20, &[0]);
        assert!(is_damaged(&frame_alone), "frames, the bit not set");
        let mut late = [EXTENDED, b"ANMF\x00\x00\x00\x00"].concat();
        let length = u32::try_from(late.len() - 8)?;
        late = patched(&late, 4, &length.to_le_bytes());
        assert!(!read(&late)?.is_animated(), "a frame after a still image");
        Ok(())
    }

    // Bytes after a picture's end, as some cameras and tools leave, are no
    // reason to refuse it: a browser ignores them.
    #[test]
    fn accepts_bytes_after_the_end() -> Result<(), Error> {
        for (_, bytes) in PICTURES {
            read(&[bytes, b"more"].concat())?;
        }
        Ok(())
    }

    // Cut anywhere, a picture is refused, and never with a panic.
    //
    // Falsification: `png_header` returning the size as soon as it has read
    // the IHDR, `jpeg_header` as soon as it has read the frame header, or
    // `webp_header` reading what is there of a file shorter than it declares
    // fails it.
    #[test]
    fn refuses_a_picture_cut_short() {
        for (media_type, bytes) in PICTURES {
            for length in 0..bytes.len() {
                let cut = read(&bytes[..length]);
                assert!(
                    matches!(
                        cut,
                        Err(Error::ThumbnailNotAPicture(_) | Error::ThumbnailDamaged { .. })
                    ),
                    "{media_type} cut to {length} bytes"
                );
            }
        }
    }

    // No value of any one byte panics a reader.
    #[test]
    fn survives_any_byte_changed() {
        for (_, bytes) in PICTURES {
            for at in 0..bytes.len() {
                for value in [0, 1, 0x7f, 0x80, 0xfe, 0xff] {
                    let _ = read(&patched(bytes, at, &[value]));
                }
            }
        }
    }

    #[test]
    fn refuses_what_is_no_picture() {
        for bytes in [
            b"".as_slice(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"32\" height=\"18\"/>",
            b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>",
            b"GIF89a\x20\x00\x12\x00\x00\x00\x00;",
            b"RIFF\x04\x00\x00\x00WAVE",
            &patched(PNG, 0, b"\x88"),
            &patched(JPEG, 1, b"\xd9"),
            &patched(LOSSY, 8, b"WEBM"),
        ] {
            assert!(
                matches!(read(bytes), Err(Error::ThumbnailNotAPicture(name)) if name == "p"),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn refuses_a_png_whose_header_lies() {
        // The IHDR's length is at 8, its name at 12, its width at 16 and its
        // height at 20; the next chunk is at 33.
        for (at, with) in [
            (8, b"\xff\xff\xff\xff".as_slice()),
            (8, b"\x00\x00\x00\x0c"),
            (12, b"CgBI"),
            (16, b"\x00\x00\x00\x00"),
            (16, b"\x80\x00\x00\x00"),
            (20, b"\x00\x00\x00\x00"),
            (20, b"\xff\xff\xff\xff"),
            (33, b"\xff\xff\xff\xff"),
        ] {
            assert!(is_damaged(&patched(PNG, at, with)), "{at} {with:?}");
        }
        let header = &PNG[8..33];
        assert!(is_damaged(&[&PNG[..33], header, &PNG[33..]].concat()));
        let end = &PNG[PNG.len() - 12..];
        assert!(is_damaged(&[&PNG[..33], end].concat()), "no IDAT");
    }

    #[test]
    fn refuses_a_jpeg_whose_header_lies() -> Result<(), Box<dyn std::error::Error>> {
        let frame = position(JPEG, &[0xff, 0xc0])?;
        let scan = position(JPEG, &[0xff, 0xda])?;
        // The frame header's length is 2 bytes from its marker, its height 5,
        // its width 7 and its count of components 9.
        for (at, with) in [
            (2, [0xff, 0x00].as_slice()),
            (2, &[0xff, 0xd9]),
            (4, &[0, 1]),
            (4, &[0xff, 0xff]),
            (frame, &[0xff, 0xfe]),
            (frame + 2, &[0, 2]),
            (frame + 5, &[0, 0]),
            (frame + 7, &[0, 0]),
            (frame + 9, &[0]),
            (frame + 9, &[0xff]),
        ] {
            assert!(is_damaged(&patched(JPEG, at, with)), "{at} {with:?}");
        }
        let twice = [&JPEG[..scan], &JPEG[frame..frame + 19], &JPEG[scan..]].concat();
        assert!(is_damaged(&twice), "two frame headers");
        Ok(())
    }

    #[test]
    fn refuses_a_webp_whose_header_lies() -> Result<(), Box<dyn std::error::Error>> {
        // The file's length is at 4, the first chunk's name at 12, its length
        // at 16 and its data at 20.
        for (bytes, at, with) in [
            (LOSSY, 4, b"\xff\xff\xff\xff".as_slice()),
            (LOSSY, 4, b"\x00\x00\x00\x00"),
            (LOSSY, 12, b"VP9 "),
            (LOSSY, 16, b"\xff\xff\xff\xff"),
            (LOSSY, 16, b"\x04\x00\x00\x00"),
            (LOSSY, 20, b"\x11"),
            (LOSSY, 23, b"\x00"),
            (LOSSY, 26, b"\x00\x00"),
            (LOSSY, 28, b"\x00\x00"),
            (LOSSLESS, 20, b"\x00"),
            (LOSSLESS, 24, b"\xf0"),
            (EXTENDED, 16, b"\x09\x00\x00\x00"),
            // A canvas of another size than the image on it.
            (EXTENDED, 24, b"\xff\xff\xff"),
            (EXTENDED, 27, b"\x00\x00\x00"),
        ] {
            assert!(is_damaged(&patched(bytes, at, with)), "{at} {with:?}");
        }
        let image = position(EXTENDED, b"VP8 ")?;
        assert!(
            is_damaged(&patched(EXTENDED, image, b"ANMF")),
            "a frame in what is not animated"
        );
        Ok(())
    }
}
