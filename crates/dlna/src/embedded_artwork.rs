//! Bounded extraction of a real cover from the beginning of a media file.
//! Deliberately only uncompressed, non-unsynchronised ID3v2.3/v2.4 APIC and
//! native FLAC picture blocks: no audio decoding or arbitrary metadata allocation.
use super::artwork_extension;

const MAX_PREFIX: usize = 1024 * 1024;

fn be32(bytes: &[u8]) -> Option<usize> {
    Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize)
}

fn syncsafe(bytes: &[u8]) -> Option<usize> {
    let bytes = bytes.get(..4)?;
    if bytes.iter().any(|b| b & 0x80 != 0) {
        return None;
    }
    Some(bytes.iter().fold(0usize, |n, b| (n << 7) | usize::from(*b)))
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let value = input.get(..n)?;
    *input = input.get(n..)?;
    Some(value)
}

fn take_be32(input: &mut &[u8]) -> Option<usize> {
    be32(take(input, 4)?)
}

fn apic(frame: &[u8]) -> Option<&[u8]> {
    let encoding = *frame.first()?;
    let mime_end = frame.get(1..)?.iter().position(|b| *b == 0)? + 1;
    let kind = *frame.get(mime_end + 1)?;
    if kind != 3 && kind != 0 {
        return None;
    } // front cover or other
    let description = frame.get(mime_end + 2..)?;
    let skip = match encoding {
        0 | 3 => description.iter().position(|b| *b == 0)? + 1,
        1 | 2 => description.chunks_exact(2).position(|pair| pair == [0, 0])? * 2 + 2,
        _ => return None,
    };
    description.get(skip..)
}

fn id3_picture(bytes: &[u8]) -> Option<&[u8]> {
    let header = bytes.get(..10)?;
    let version = header[3];
    // Skip tag-level unsynchronisation/extended headers, which require decoding.
    if !matches!(version, 3 | 4) || header[5] & 0xc0 != 0 {
        return None;
    }
    let size = syncsafe(&header[6..10])?;
    // A picture frame can be complete even when subsequent tag padding is not.
    let mut frames = bytes.get(10..10 + size.min(bytes.len() - 10))?;
    while frames.len() >= 10 {
        let header = take(&mut frames, 10)?;
        if header[0] == 0 {
            break;
        }
        let size = if version == 4 { syncsafe(&header[4..8])? } else { be32(&header[4..8])? };
        let frame = take(&mut frames, size)?;
        if &header[..4] == b"APIC" && header[9] == 0 {
            if let Some(image) = apic(frame).filter(|image| artwork_extension(image).is_some()) {
                return Some(image);
            }
        }
    }
    None
}

fn flac_picture(bytes: &[u8]) -> Option<&[u8]> {
    let mut blocks = bytes.get(4..)?;
    while blocks.len() >= 4 {
        let header = take(&mut blocks, 4)?;
        let last = header[0] & 0x80 != 0;
        let size =
            (usize::from(header[1]) << 16) | (usize::from(header[2]) << 8) | usize::from(header[3]);
        let mut block = take(&mut blocks, size)?;
        if header[0] & 0x7f == 6 {
            let kind = take_be32(&mut block)?;
            let mime = take_be32(&mut block)?;
            take(&mut block, mime)?;
            let description = take_be32(&mut block)?;
            take(&mut block, description)?;
            take(&mut block, 16)?; // width, height, depth and palette size
            let length = take_be32(&mut block)?;
            let image = take(&mut block, length)?;
            if matches!(kind, 0 | 3) && artwork_extension(image).is_some() {
                return Some(image);
            }
        }
        if last {
            break;
        }
    }
    None
}

pub(super) fn extract(bytes: &[u8]) -> Option<(Vec<u8>, &'static str)> {
    let bytes = &bytes[..bytes.len().min(MAX_PREFIX)];
    let image = if bytes.starts_with(b"ID3") {
        id3_picture(bytes)?
    } else if bytes.starts_with(b"fLaC") {
        flac_picture(bytes)?
    } else {
        return None;
    };
    Some((image.to_vec(), artwork_extension(image)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    const IMAGE: &[u8] = b"\xff\xd8\xfftest";
    #[test]
    fn reads_complete_id3_picture_and_rejects_truncation() {
        let mut frame = b"\0image/jpeg\0\x03\0".to_vec();
        frame.extend_from_slice(IMAGE);
        let mut tag = b"ID3\x03\0\0\0\0\0\0APIC".to_vec();
        tag[9] = (10 + frame.len()) as u8;
        tag.extend_from_slice(&(frame.len() as u32).to_be_bytes());
        tag.extend_from_slice(&[0, 0]);
        tag.extend_from_slice(&frame);
        assert_eq!(extract(&tag), Some((IMAGE.to_vec(), "jpg")));
        assert!(extract(&tag[..tag.len() - 1]).is_none());
        tag[5] = 0x80;
        assert!(extract(&tag).is_none());
    }
    #[test]
    fn reads_flac_picture_and_checks_lengths() {
        let mut block = Vec::new();
        block.extend_from_slice(&3u32.to_be_bytes());
        block.extend_from_slice(&10u32.to_be_bytes());
        block.extend_from_slice(b"image/jpeg");
        block.extend_from_slice(&0u32.to_be_bytes());
        block.extend_from_slice(&[0; 16]);
        block.extend_from_slice(&(IMAGE.len() as u32).to_be_bytes());
        block.extend_from_slice(IMAGE);
        let mut file = b"fLaC\x86\0\0".to_vec();
        file.push(block.len() as u8);
        file.extend_from_slice(&block);
        assert_eq!(extract(&file), Some((IMAGE.to_vec(), "jpg")));
        assert!(extract(&file[..file.len() - 1]).is_none());
        assert!(extract(b"not audio").is_none());
    }
}
