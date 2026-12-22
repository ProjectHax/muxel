//! What can go with a message: images, and files of text.

use super::AttachmentKind;

/// The largest image, in bytes. Claude takes none over 5 MB.
pub const IMAGE_MAX_BYTES: usize = 5_000_000;

/// The largest text file, in bytes. It goes in the message as it is.
pub const TEXT_MAX_BYTES: usize = 400_000;

/// Why a file can't be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Neither text nor an image the CLIs take.
    Kind,
    /// Over the limit, which is this many bytes.
    TooLarge(usize),
}

/// A file as it can be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accepted {
    pub kind: AttachmentKind,
    /// `image/png`, and empty for text.
    pub mime: &'static str,
    /// What its name has to end in: the CLIs go by it.
    pub extension: &'static str,
}

/// What kind of file `bytes` are, by what is in them rather than by a name.
pub fn accept(bytes: &[u8]) -> Result<Accepted, Refused> {
    let image = match bytes {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Some(("image/png", "png")),
        [0xff, 0xd8, 0xff, ..] => Some(("image/jpeg", "jpg")),
        [b'G', b'I', b'F', b'8', ..] => Some(("image/gif", "gif")),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some(("image/webp", "webp")),
        _ => None,
    };
    let (accepted, max) = match image {
        Some((mime, extension)) => (
            Accepted {
                kind: AttachmentKind::Image,
                mime,
                extension,
            },
            IMAGE_MAX_BYTES,
        ),
        // Text has no zeros in it. UTF-16 does, and isn't read.
        None if bytes.contains(&0) || std::str::from_utf8(bytes).is_err() => {
            return Err(Refused::Kind);
        }
        None => (
            Accepted {
                kind: AttachmentKind::Text,
                mime: "",
                extension: "txt",
            },
            TEXT_MAX_BYTES,
        ),
    };
    if bytes.len() > max {
        return Err(Refused::TooLarge(max));
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::{AttachmentKind, IMAGE_MAX_BYTES, Refused, TEXT_MAX_BYTES, accept};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    #[test]
    fn images_are_known_by_what_is_in_them() {
        for (bytes, mime) in [
            (PNG, "image/png"),
            (b"\xff\xd8\xff\xe0".as_slice(), "image/jpeg"),
            (b"GIF89a", "image/gif"),
            (b"RIFF\0\0\0\0WEBPVP8 ", "image/webp"),
        ] {
            let accepted = accept(bytes).unwrap();
            assert_eq!(
                (accepted.kind, accepted.mime),
                (AttachmentKind::Image, mime)
            );
        }
    }

    #[test]
    fn anything_that_reads_as_text_is_text() {
        for text in ["", "fn main() {}\n", "naïve ✓"] {
            assert_eq!(accept(text.as_bytes()).unwrap().kind, AttachmentKind::Text);
        }
    }

    #[test]
    fn other_files_are_refused() {
        for bytes in [
            b"%PDF-1.7\n\xe2\xe3".as_slice(),
            b"PK\x03\x04\0\0",
            b"RIFF\0\0\0\0WAVE",
            b"h\0i\0",
        ] {
            assert_eq!(accept(bytes), Err(Refused::Kind));
        }
    }

    #[test]
    fn each_kind_has_a_limit() {
        let mut image = PNG.to_vec();
        image.resize(IMAGE_MAX_BYTES, 1);
        assert!(accept(&image).is_ok());
        image.push(1);
        assert_eq!(accept(&image), Err(Refused::TooLarge(IMAGE_MAX_BYTES)));
        assert!(accept(&vec![b'a'; TEXT_MAX_BYTES]).is_ok());
        assert_eq!(
            accept(&vec![b'a'; TEXT_MAX_BYTES + 1]),
            Err(Refused::TooLarge(TEXT_MAX_BYTES))
        );
    }
}
