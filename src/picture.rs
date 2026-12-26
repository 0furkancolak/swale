//! Pictures that are stored as bytes, which every engine shows as hexadecimal digits.

use std::sync::Arc;

use gpui_kit::{Image, ImageFormat};

/// None when the text is not `0x…` or `\x…` with the bytes of a picture.
pub fn picture_in(text: &str) -> Option<Arc<Image>> {
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("\\x"))?.as_bytes();
    let first_bytes = bytes_of(&digits[..digits.len().min(24)])?;
    let format = format_of(&first_bytes)?;
    Some(Arc::new(Image::from_bytes(format, bytes_of(digits)?)))
}

fn format_of(first_bytes: &[u8]) -> Option<ImageFormat> {
    match first_bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xff, 0xd8, 0xff, ..] => Some(ImageFormat::Jpeg),
        [b'G', b'I', b'F', b'8', ..] => Some(ImageFormat::Gif),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => Some(ImageFormat::Webp),
        _ => None,
    }
}

fn bytes_of(digits: &[u8]) -> Option<Vec<u8>> {
    let digit = |digit: u8| char::from(digit).to_digit(16).map(|value| value as u8);
    let (pairs, rest) = digits.as_chunks::<2>();
    let bytes = pairs.iter().map(|[high, low]| Some(digit(*high)? << 4 | digit(*low)?));
    rest.is_empty().then(|| bytes.collect())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_a_picture_by_its_first_bytes() {
        assert!(picture_in("0x89504E470d0a1a0a00").is_some_and(|image| image.format == ImageFormat::Png));
        assert!(picture_in("\\xffd8ffe0").is_some_and(|image| image.format == ImageFormat::Jpeg));
        for other in ["0x", "0x8950", "0x89504e470", "0x89504e47zz", "89504e47", "text"] {
            assert!(picture_in(other).is_none(), "{other}");
        }
    }
}
