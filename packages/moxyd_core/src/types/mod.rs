//! File types that moxyd knows. The names are those of `files.allow`.

use moxyd_image::{OutputFormat, SourceFormat};

/// Content whose type is not recognised.
pub const UNKNOWN: &str = "application/octet-stream";
/// Bytes that are enough to recognise every type.
pub const HEAD_LEN: usize = 8 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct FileType {
    pub name: &'static str,
    /// Unique, because `_meta` holds only this.
    pub mime: &'static str,
    pub extension: &'static str,
    signature: Signature,
}

#[derive(Debug, PartialEq, Eq)]
enum Signature {
    Image(SourceFormat),
    /// Recognised by `infer`, which has this extension for it.
    Infer(&'static str),
}

const fn image(
    format: SourceFormat,
    name: &'static str,
    mime: &'static str,
    extension: &'static str,
) -> FileType {
    FileType {
        name,
        mime,
        extension,
        signature: Signature::Image(format),
    }
}

const fn file(name: &'static str, mime: &'static str) -> FileType {
    FileType {
        name,
        mime,
        extension: name,
        signature: Signature::Infer(name),
    }
}

/// Whatever else `infer` recognises counts as unknown, so an update of it cannot
/// change what is allowed. Missing on purpose: `doc`, `xls` and `ppt`, which
/// cannot be told apart by their first bytes, and text such as HTML, which has
/// no signature.
const TYPES: &[FileType] = &[
    image(SourceFormat::Jpeg, "jpeg", "image/jpeg", "jpg"),
    image(SourceFormat::Png, "png", "image/png", "png"),
    image(SourceFormat::Gif, "gif", "image/gif", "gif"),
    image(SourceFormat::Webp, "webp", "image/webp", "webp"),
    image(SourceFormat::Heic, "heic", "image/heic", "heic"),
    image(SourceFormat::Tiff, "tiff", "image/tiff", "tif"),
    file("avif", "image/avif"),
    file("bmp", "image/bmp"),
    file("psd", "image/vnd.adobe.photoshop"),
    file("pdf", "application/pdf"),
    file("rtf", "application/rtf"),
    file("epub", "application/epub+zip"),
    file(
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    file(
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    file(
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    file("odt", "application/vnd.oasis.opendocument.text"),
    file("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    file("odp", "application/vnd.oasis.opendocument.presentation"),
    file("zip", "application/zip"),
    file("tar", "application/x-tar"),
    file("gz", "application/gzip"),
    file("bz2", "application/x-bzip2"),
    file("xz", "application/x-xz"),
    file("zst", "application/zstd"),
    file("7z", "application/x-7z-compressed"),
    file("rar", "application/vnd.rar"),
    file("mp4", "video/mp4"),
    file("m4v", "video/x-m4v"),
    file("mov", "video/quicktime"),
    file("mkv", "video/x-matroska"),
    file("webm", "video/webm"),
    file("avi", "video/x-msvideo"),
    file("mp3", "audio/mpeg"),
    file("m4a", "audio/mp4"),
    file("aac", "audio/aac"),
    file("ogg", "audio/ogg"),
    file("opus", "audio/opus"),
    file("flac", "audio/flac"),
    file("wav", "audio/wav"),
];

/// By the first [`HEAD_LEN`] bytes.
pub fn detect(head: &[u8]) -> Option<&'static FileType> {
    if let Some(format) = moxyd_image::detect(head) {
        return Some(of_source(format));
    }
    if let Some(name) = office_type(head) {
        return by_name(name);
    }
    let extension = infer::get(head)?.extension();
    find(|file| file.signature == Signature::Infer(extension))
}

/// `infer` looks only at the first files of an archive, and many programs put
/// others there. This one looks at all names in `head`.
///
/// `None` unless there is also a file that every Office document has: any archive
/// can have a folder called `word`.
fn office_type(head: &[u8]) -> Option<&'static str> {
    const SIGNATURE: &[u8] = b"PK\x03\x04";
    const HEADER_LEN: usize = 30;
    /// The sizes follow after the content, because they were not known before.
    const STREAMED: u16 = 1 << 3;
    const STORED: u16 = 0;

    let mut found = None;
    let mut is_office = false;
    let mut rest = head;
    while let Some(header) = rest.get(..HEADER_LEN)
        && header.starts_with(SIGNATURE)
    {
        let number = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let (flags, method) = (number(6), number(8));
        let size = usize::from(number(18)) | usize::from(number(20)) << 16;
        let name_end = HEADER_LEN + usize::from(number(26));

        // Can be cut off at the end of `head`.
        let name = &rest[HEADER_LEN..name_end.min(rest.len())];
        is_office |= name == b"[Content_Types].xml"
            || name == b"_rels/.rels"
            || name.starts_with(b"docProps/");
        found = found.or(match name {
            _ if name.starts_with(b"word/") => Some("docx"),
            _ if name.starts_with(b"xl/") => Some("xlsx"),
            _ if name.starts_with(b"ppt/") => Some("pptx"),
            _ => None,
        });
        if is_office && found.is_some() {
            return found;
        }

        // None of these numbers can be trusted.
        let content = name_end + usize::from(number(28));
        let streamed = flags & STREAMED != 0;
        if streamed && method == STORED {
            // Could itself be an archive, and nothing tells where it ends.
            return None;
        }
        if streamed {
            rest = rest.get(content..)?;
            let next = rest
                .windows(SIGNATURE.len())
                .position(|at| at == SIGNATURE)?;
            rest = &rest[next..];
        } else {
            rest = rest.get(content.checked_add(size)?..)?;
        }
    }
    None
}

pub fn by_name(name: &str) -> Option<&'static FileType> {
    find(|file| file.name == name)
}

pub fn by_mime(mime: &str) -> Option<&'static FileType> {
    find(|file| file.mime == mime)
}

pub fn of_source(format: SourceFormat) -> &'static FileType {
    find(|file| file.signature == Signature::Image(format)).expect("every source format is listed")
}

pub fn of_output(format: OutputFormat) -> &'static FileType {
    of_source(match format {
        OutputFormat::Jpeg => SourceFormat::Jpeg,
        OutputFormat::Png => SourceFormat::Png,
        OutputFormat::Webp => SourceFormat::Webp,
    })
}

impl FileType {
    pub fn source_format(&self) -> Option<SourceFormat> {
        match self.signature {
            Signature::Image(format) => Some(format),
            Signature::Infer(_) => None,
        }
    }
}

fn find(is_it: impl Fn(&FileType) -> bool) -> Option<&'static FileType> {
    TYPES.iter().find(|file| is_it(file))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn names_and_mime_types_are_unique() {
        let names: HashSet<_> = TYPES.iter().map(|file| file.name).collect();
        let mimes: HashSet<_> = TYPES.iter().map(|file| file.mime).collect();
        assert_eq!((names.len(), mimes.len()), (TYPES.len(), TYPES.len()));
        assert!(!mimes.contains(UNKNOWN));
    }

    #[test]
    fn every_image_format_is_listed() {
        for format in SourceFormat::ALL {
            assert_eq!(of_source(format).source_format(), Some(format));
        }
        let extensions = OutputFormat::ALL.map(|format| of_output(format).extension);
        assert_eq!(extensions, ["jpg", "png", "webp"]);
    }

    #[test]
    fn signatures() {
        let ftyp = |brand: &[u8; 4]| [b"\0\0\0\x14ftyp", &brand[..], b"\0\0\0\0", brand].concat();
        // The first file of the archive has this name and content.
        let zip = |name: &str, content: &str| {
            let mut data = b"PK\x03\x04".to_vec();
            data.extend([0; 14]);
            data.extend((content.len() as u32).to_le_bytes());
            data.extend((content.len() as u32).to_le_bytes());
            data.extend((name.len() as u16).to_le_bytes());
            data.extend([0; 2]);
            data.extend(name.bytes().chain(content.bytes()));
            data
        };
        let odt = "application/vnd.oasis.opendocument.text";
        let mut tar = vec![0; 512];
        tar[257..262].copy_from_slice(b"ustar");

        for (head, name) in [
            (b"\xff\xd8\xff\xe0".to_vec(), Some("jpeg")),
            (ftyp(b"heic"), Some("heic")),
            (ftyp(b"avif"), Some("avif")),
            (b"II*\0aaaaaaaa".to_vec(), Some("tiff")),
            (b"MM\0+\0\x08\0\0".to_vec(), Some("tiff")),
            // A raw photo of a camera.
            (b"II*\0\x10\0\0\0CR\x02\0".to_vec(), None),
            (b"%PDF-1.7".to_vec(), Some("pdf")),
            (zip("a.txt", "text"), Some("zip")),
            (zip("word/document.xml", ""), Some("docx")),
            (zip("mimetype", odt), Some("odt")),
            (zip("mimetype", "application/epub+zip"), Some("epub")),
            (tar, Some("tar")),
            (b"\x1f\x8b\x08".to_vec(), Some("gz")),
            (b"7z\xbc\xaf\x27\x1c".to_vec(), Some("7z")),
            (ftyp(b"isom"), Some("mp4")),
            (ftyp(b"qt  "), Some("mov")),
            (b"ID3\x03".to_vec(), Some("mp3")),
            (b"RIFF\0\0\0\0WAVEfmt ".to_vec(), Some("wav")),
            // Known to `infer`, but not to the table.
            (b"\x7fELF".repeat(20), None),
            (b"<!DOCTYPE html><html>".to_vec(), None),
            (b"#!/bin/sh".to_vec(), None),
            (b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1".repeat(8), None),
            (b"plain text".to_vec(), None),
            (vec![], None),
        ] {
            let found = detect(&head).map(|file| file.name);
            assert_eq!(found, name, "{:?}", String::from_utf8_lossy(&head));
        }
    }

    /// Real files, or their first bytes. Their `docProps` come before
    /// `word` or `ppt`.
    #[test]
    fn office_files() {
        let files: [(&[u8], _); 4] = [
            (
                include_bytes!("../../tests/fixtures/libreoffice.docx"),
                "docx",
            ),
            (
                include_bytes!("../../tests/fixtures/libreoffice.pptx"),
                "pptx",
            ),
            (include_bytes!("../../tests/fixtures/python.docx"), "docx"),
            (include_bytes!("../../tests/fixtures/python.pptx"), "pptx"),
        ];
        let found = files.map(|(data, _)| {
            let head = &data[..data.len().min(HEAD_LEN)];
            detect(head).map(|file| file.name)
        });
        assert_eq!(found, files.map(|(_, name)| Some(name)));
    }

    /// Entries of an archive: name, method, extra bytes and content.
    fn archive(streamed: bool, entries: &[(&str, u16, usize, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        for &(name, method, extra, content) in entries {
            let size = match streamed {
                true => 0,
                false => content.len() as u32,
            };
            data.extend(b"PK\x03\x04\x14\0");
            data.extend((u16::from(streamed) << 3).to_le_bytes());
            data.extend(method.to_le_bytes());
            data.extend([0; 8]);
            data.extend(size.to_le_bytes());
            data.extend(size.to_le_bytes());
            data.extend((name.len() as u16).to_le_bytes());
            data.extend((extra as u16).to_le_bytes());
            data.extend(name.as_bytes());
            data.resize(data.len() + extra, 0);
            data.extend(content);
            if streamed {
                data.extend(b"PK\x07\x08");
                data.extend([1; 12]);
            }
        }
        data
    }

    #[test]
    fn office_files_in_any_order() {
        let name = |data: &[u8]| detect(data).map(|file| file.name);
        let text = &[b'x'; 300][..];

        for (folder, expected) in [
            ("word/document.xml", "docx"),
            ("xl/workbook.xml", "xlsx"),
            ("ppt/presentation.xml", "pptx"),
        ] {
            for entries in [
                // With extra bytes, as Microsoft Office does it.
                &[
                    ("[Content_Types].xml", 8, 520, text),
                    ("_rels/.rels", 8, 520, text),
                    (folder, 8, 0, text),
                ][..],
                &[
                    ("docProps/app.xml", 8, 0, text),
                    ("docProps/core.xml", 8, 0, text),
                    ("docProps/thumbnail.jpeg", 0, 0, text),
                    ("_rels/", 0, 0, b""),
                    (folder, 8, 0, text),
                ],
                &[(folder, 8, 0, text), ("[Content_Types].xml", 8, 0, text)],
            ] {
                let found = name(&archive(false, entries));
                assert_eq!(found, Some(expected), "{entries:?}");
                // Written as a stream, where everything is compressed.
                let compressed: Vec<_> = entries
                    .iter()
                    .map(|&(name, _, extra, content)| (name, 8, extra, content))
                    .collect();
                let found = name(&archive(true, &compressed));
                assert_eq!(found, Some(expected), "{entries:?}");
            }
        }

        let document = archive(
            false,
            &[
                ("_rels/.rels", 8, 0, text),
                ("word/document.xml", 8, 0, text),
            ],
        );
        for entries in [
            &[("a.txt", 8, 0, text), ("word/a.txt", 8, 0, text)][..],
            &[("words/a.txt", 8, 0, text), ("_rels/.rels", 8, 0, text)],
            // A document inside of an archive.
            &[("a.docx", 0, 0, &document), ("b.txt", 8, 0, text)],
        ] {
            for streamed in [false, true] {
                let found = name(&archive(streamed, entries));
                assert_eq!(found, Some("zip"), "{entries:?}");
            }
        }

        // Cut off anywhere, and with a wrong byte anywhere.
        for at in 0..document.len() {
            detect(&document[..at]);
            for value in [0, 1, 8, 0xff] {
                let mut damaged = document.clone();
                damaged[at] = value;
                detect(&damaged);
            }
        }
    }

    /// Every type can be found, so `allow` never has a name without effect.
    #[test]
    fn every_type_exists_in_infer() {
        for file in TYPES {
            if let Signature::Infer(extension) = file.signature {
                assert!(infer::is_supported(extension), "{extension}");
            }
        }
    }
}
