//! Whether bytes from the internet are a picture that can be drawn: a small
//! file can be a huge one, and room for all of it is made before it is read.

/// The longest side of a picture that is drawn, in pixels. Modrinth's are a
/// few hundred; one of this size takes 4 MB once it is read.
const MAX_SIDE: u32 = 1024;

/// The bytes to draw of this picture: a PNG, a JPEG, a WebP that does not move,
/// or the first picture of a GIF. `None` for anything else, and for one that
/// says it is larger than [`MAX_SIDE`].
pub(super) fn still(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(&bytes)?;
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg(&bytes)?;
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let (end, more) = gif(&bytes)?;
        if more {
            bytes.truncate(end);
            bytes.push(GIF_END);
        }
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        webp(&bytes)?;
    } else {
        return None;
    }
    Some(bytes)
}

fn sized(width: u32, height: u32) -> Option<()> {
    let small = |side| (1..=MAX_SIDE).contains(&side);
    (small(width) && small(height)).then_some(())
}

fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn png(bytes: &[u8]) -> Option<()> {
    // Its first part is the header, which begins with the width and height.
    if bytes.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let side = |at| number(bytes, at).map(u32::from_be_bytes);
    sized(side(16)?, side(20)?)
}

/// The size is in the one part that begins a frame, before the picture data.
fn jpeg(bytes: &[u8]) -> Option<()> {
    let mut at = 2;
    let mut told = false;
    loop {
        // A part begins with 0xFF, of which there may be more before its kind.
        if *bytes.get(at)? != 0xff {
            return None;
        }
        while *bytes.get(at)? == 0xff {
            at += 1;
        }
        let kind = bytes[at];
        at += 1;
        match kind {
            // The picture data.
            0xda => return told.then_some(()),
            // Parts that are no more than their kind.
            0x01 | 0xd0..=0xd8 => continue,
            0xd9 => return None,
            _ => {}
        }
        let length = usize::from(number(bytes, at).map(u16::from_be_bytes)?);
        // The kinds of frame there are: 0xC4, 0xC8 and 0xCC are other parts.
        if matches!(kind, 0xc0..=0xcf) && !matches!(kind, 0xc4 | 0xc8 | 0xcc) {
            let side = |from| number(bytes, from).map(u16::from_be_bytes);
            sized(u32::from(side(at + 5)?), u32::from(side(at + 3)?))?;
            if told {
                return None;
            }
            told = true;
        }
        if length < 2 {
            return None;
        }
        at = at.checked_add(length)?;
    }
}

const GIF_END: u8 = 0x3b;

/// Where the first picture of the GIF ends, and whether more follows.
fn gif(bytes: &[u8]) -> Option<(usize, bool)> {
    let side = |at| number(bytes, at).map(u16::from_le_bytes).map(u32::from);
    sized(side(6)?, side(8)?)?;
    let mut at = 13 + colours(*bytes.get(10)?);
    loop {
        match *bytes.get(at)? {
            // A part that says something of what follows, in pieces.
            0x21 => at = after_pieces(bytes, at + 2)?,
            // A picture: where it goes, how large it is, its colours, and its
            // data in pieces.
            0x2c => {
                sized(side(at + 5)?, side(at + 7)?)?;
                let data = at + 10 + colours(*bytes.get(at + 9)?);
                let end = after_pieces(bytes, data + 1)?;
                let more = bytes.get(end) != Some(&GIF_END);
                return Some((end, more));
            }
            _ => return None,
        }
    }
}

/// How many bytes the table of colours takes that these flags tell of.
fn colours(flags: u8) -> usize {
    match flags & 0x80 {
        0 => 0,
        _ => 3 << ((flags & 7) + 1),
    }
}

/// Past the pieces that begin at `at`, each after its length, up to the empty
/// one that ends them.
fn after_pieces(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let length = usize::from(*bytes.get(at)?);
        at += 1 + length;
        if length == 0 {
            return Some(at);
        }
    }
}

/// Every size that is told: the one of the whole and the one of the data, which
/// is read by itself.
fn webp(bytes: &[u8]) -> Option<()> {
    let mut at = 12;
    let mut data = false;
    while at < bytes.len() {
        let name = bytes.get(at..at + 4)?;
        let length = usize::try_from(number(bytes, at + 4).map(u32::from_le_bytes)?).ok()?;
        let part = bytes.get(at + 8..(at + 8).checked_add(length)?)?;
        match name {
            // Its second flag says that it moves.
            b"VP8X" => {
                if part.first()? & 0x02 != 0 {
                    return None;
                }
                let side = |from| {
                    let [a, b, c] = number(part, from)?;
                    Some(u32::from_le_bytes([a, b, c, 0]) + 1)
                };
                sized(side(4)?, side(7)?)?;
            }
            b"VP8 " => {
                let side = |from| number(part, from).map(u16::from_le_bytes);
                let side = |from| side(from).map(|side| u32::from(side & 0x3fff));
                if part.get(3..6) != Some(&[0x9d, 0x01, 0x2a]) {
                    return None;
                }
                sized(side(6)?, side(8)?)?;
                data = true;
            }
            b"VP8L" => {
                if part.first() != Some(&0x2f) {
                    return None;
                }
                let both = number(part, 1).map(u32::from_le_bytes)?;
                sized((both & 0x3fff) + 1, (both >> 14 & 0x3fff) + 1)?;
                data = true;
            }
            b"ANIM" | b"ANMF" => return None,
            _ => {}
        }
        at += 8 + length + length % 2;
    }
    data.then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes
    }

    /// A JPEG up to where its picture data would begin.
    fn jpeg(frames: &[(u16, u16)]) -> Vec<u8> {
        // Its beginning, and a first part that says nothing of a size.
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 1, 2];
        for (width, height) in frames {
            bytes.extend([0xff, 0xc2, 0x00, 0x0b, 8]);
            bytes.extend(height.to_be_bytes());
            bytes.extend(width.to_be_bytes());
            bytes.extend([1, 1, 0x11, 0]);
        }
        bytes.extend([0xff, 0xda, 0x00, 0x02]);
        bytes
    }

    /// One picture of a GIF, with the part that says how long it is shown.
    fn gif_frame(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0x21, 0xf9, 4, 0, 10, 0, 0, 0, 0x2c, 0, 0, 0, 0];
        bytes.extend(width.to_le_bytes());
        bytes.extend(height.to_le_bytes());
        // No colours of its own; the data in one piece, and its end.
        bytes.extend([0, 2, 2, 0x44, 0x01, 0]);
        bytes
    }

    fn gif(width: u16, height: u16, frames: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend(width.to_le_bytes());
        bytes.extend(height.to_le_bytes());
        // Two colours for all of it, and a part that says it repeats.
        bytes.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        bytes.extend([0x21, 0xff, 11]);
        bytes.extend(b"NETSCAPE2.0");
        bytes.extend([3, 1, 0, 0, 0]);
        bytes.extend(frames.concat());
        bytes.push(0x3b);
        bytes
    }

    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut bytes = name.to_vec();
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        // Each part begins at an even place.
        bytes.resize(bytes.len() + data.len() % 2, 0);
        bytes
    }

    fn webp(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body = chunks.concat();
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((body.len() as u32 + 4).to_le_bytes());
        bytes.extend(b"WEBP");
        bytes.extend(body);
        bytes
    }

    fn vp8l(width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![0x2f];
        data.extend(((width - 1) | (height - 1) << 14).to_le_bytes());
        chunk(b"VP8L", &data)
    }

    fn vp8(width: u16, height: u16) -> Vec<u8> {
        let mut data = vec![0, 0, 0, 0x9d, 0x01, 0x2a];
        data.extend(width.to_le_bytes());
        data.extend(height.to_le_bytes());
        chunk(b"VP8 ", &data)
    }

    fn vp8x(flags: u8, width: u32, height: u32) -> Vec<u8> {
        let mut data = vec![flags, 0, 0, 0];
        data.extend(&(width - 1).to_le_bytes()[..3]);
        data.extend(&(height - 1).to_le_bytes()[..3]);
        chunk(b"VP8X", &data)
    }

    fn taken(bytes: Vec<u8>) -> bool {
        still(bytes.clone()) == Some(bytes)
    }

    fn refused(bytes: Vec<u8>) -> bool {
        still(bytes).is_none()
    }

    #[test]
    fn a_picture_of_a_sensible_size_is_drawn_as_it_is() {
        assert!(taken(png(1, 1)));
        assert!(taken(png(1024, 560)));
        assert!(taken(jpeg(&[(96, 96)])));
        assert!(taken(gif(300, 300, &[gif_frame(300, 300)])));
        assert!(taken(webp(&[vp8l(512, 512)])));
        assert!(taken(webp(&[vp8(96, 96)])));
        let profile = chunk(b"ICCP", b"abc");
        assert!(taken(webp(&[vp8x(0x20, 96, 96), profile, vp8(96, 96)])));
    }

    #[test]
    fn a_picture_that_says_it_is_huge_is_not_drawn() {
        for bytes in [
            png(1025, 1),
            png(1, 60_000),
            png(0, 1),
            jpeg(&[(1025, 96)]),
            jpeg(&[(96, 0)]),
            // A second size for the same picture.
            jpeg(&[(96, 96), (60_000, 60_000)]),
            gif(60_000, 1, &[gif_frame(1, 1)]),
            gif(96, 96, &[gif_frame(60_000, 60_000)]),
            webp(&[vp8l(16_384, 1)]),
            webp(&[vp8(1025, 1)]),
            webp(&[vp8x(0, 1025, 1), vp8(96, 96)]),
            // Small in front, huge behind.
            webp(&[vp8x(0, 96, 96), vp8l(16_000, 16_000)]),
        ] {
            assert!(refused(bytes.clone()), "{bytes:?}");
        }
    }

    #[test]
    fn of_a_picture_that_moves_only_the_first_is_drawn() {
        let first = gif(96, 96, &[gif_frame(96, 96)]);
        let many = vec![gif_frame(96, 96); 200];
        assert_eq!(still(gif(96, 96, &many)), Some(first.clone()));
        // A second one, however large it says it is, is not there any more.
        let two = [gif_frame(96, 96), gif_frame(60_000, 60_000)];
        assert_eq!(still(gif(96, 96, &two)), Some(first));
        assert!(refused(webp(&[
            vp8x(0x02, 96, 96),
            chunk(b"ANIM", &[0; 6])
        ])));
        let frame = chunk(b"ANMF", &[0; 16]);
        assert!(refused(webp(&[vp8x(0, 96, 96), frame])));
    }

    #[test]
    fn what_is_no_picture_or_is_cut_off_is_not_drawn() {
        let whole = gif(96, 96, &[gif_frame(96, 96)]);
        for bytes in [
            Vec::new(),
            b"<html></html>".to_vec(),
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec(),
            png(96, 96)[..20].to_vec(),
            jpeg(&[]),
            jpeg(&[(96, 96)])[..10].to_vec(),
            whole[..whole.len() - 4].to_vec(),
            gif(96, 96, &[]),
            webp(&[]),
            webp(&[vp8x(0, 96, 96)]),
            webp(&[vp8l(96, 96)])[..16].to_vec(),
        ] {
            assert!(refused(bytes.clone()), "{bytes:?}");
        }
    }
}
