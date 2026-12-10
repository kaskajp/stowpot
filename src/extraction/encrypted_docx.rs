use crate::processing::Failure;
use cfb::CompoundFile;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

pub(super) const COMPOUND_SIGNATURE: &[u8] = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1";

const INFO_STREAM: &str = "/EncryptionInfo";
const PACKAGE_STREAM: &str = "/EncryptedPackage";
const ENCRYPTION_NAMESPACE: &str = "http://schemas.microsoft.com/office/2006/encryption";
const PASSWORD_NAMESPACE: &str = "http://schemas.microsoft.com/office/2006/keyEncryptor/password";
const COMPOUND_READ_BUDGET: usize = 8 * 1024 * 1024;
const INFO_STREAM_LIMIT: u64 = 128 * 1024;

pub(super) fn password_required(path: &Path) -> Result<bool, Failure> {
    let file = File::open(path).map_err(|_| Failure::StorageUnavailable)?;
    let reader = MetadataReader {
        file,
        remaining: COMPOUND_READ_BUDGET,
    };
    // Office writers can emit readable envelopes with noncanonical directory entries.
    let compound = CompoundFile::open(reader).map_err(parse_failure)?;
    inspect(compound)
}

fn inspect<F: Read + Seek>(mut container: CompoundFile<F>) -> Result<bool, Failure> {
    if !container.exists(INFO_STREAM) && !container.exists(PACKAGE_STREAM) {
        return Ok(false);
    }
    let mut package = container
        .open_stream(PACKAGE_STREAM)
        .map_err(parse_failure)?;
    let mut size = [0; 8];
    package.read_exact(&mut size).map_err(parse_failure)?;
    let size = u64::from_le_bytes(size);
    if size == 0 || size > package.len().saturating_sub(8) {
        return Err(Failure::InvalidDocument);
    }
    drop(package);

    let mut info = container.open_stream(INFO_STREAM).map_err(parse_failure)?;
    if info.len() > INFO_STREAM_LIMIT {
        return Err(Failure::InputLimit);
    }
    let mut info_header = [0; 8];
    info.read_exact(&mut info_header).map_err(parse_failure)?;
    let major = u16::from_le_bytes([info_header[0], info_header[1]]);
    let minor = u16::from_le_bytes([info_header[2], info_header[3]]);
    let flags = u32::from_le_bytes(info_header[4..].try_into().unwrap());
    match (major, minor) {
        (4, 4) if flags == 0x40 => {
            let mut xml = String::new();
            info.read_to_string(&mut xml).map_err(parse_failure)?;
            agile_password(&xml)
        }
        (4, 4) => Err(Failure::InvalidDocument),
        (2..=4, 2) => standard_password(info, flags),
        _ => Ok(false),
    }
}

fn agile_password(xml: &str) -> Result<bool, Failure> {
    let options = roxmltree::ParsingOptions {
        nodes_limit: 4096,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, options)
        .map_err(|_| Failure::InvalidDocument)?;
    let root = doc.root_element();
    if !root.has_tag_name((ENCRYPTION_NAMESPACE, "encryption")) {
        return Err(Failure::InvalidDocument);
    }
    let collection = root
        .children()
        .find(|node| node.has_tag_name((ENCRYPTION_NAMESPACE, "keyEncryptors")))
        .ok_or(Failure::InvalidDocument)?;
    Ok(collection.children().any(|node| {
        node.has_tag_name((ENCRYPTION_NAMESPACE, "keyEncryptor"))
            && node.attribute("uri") == Some(PASSWORD_NAMESPACE)
            && node
                .children()
                .any(|child| child.has_tag_name((PASSWORD_NAMESPACE, "encryptedKey")))
    }))
}

fn standard_password(mut info: impl Read + Seek, flags: u32) -> Result<bool, Failure> {
    if flags & 0x3c != 0x24 {
        return Err(Failure::InvalidDocument);
    }
    let mut header_size = [0; 4];
    info.read_exact(&mut header_size).map_err(parse_failure)?;
    let header_size = i64::from(u32::from_le_bytes(header_size));
    let mut header = [0; 32];
    if header_size < header.len() as i64 {
        return Err(Failure::InvalidDocument);
    }
    info.read_exact(&mut header).map_err(parse_failure)?;
    let header_flags = u32::from_le_bytes(header[..4].try_into().unwrap());
    let cipher = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if header_flags != flags || !matches!(cipher, 0x660e..=0x6610) {
        return Err(Failure::InvalidDocument);
    }
    info.seek(SeekFrom::Current(header_size - header.len() as i64))
        .map_err(parse_failure)?;
    let mut verifier = [0; 40];
    info.read_exact(&mut verifier).map_err(parse_failure)?;
    Ok(true)
}

fn parse_failure(error: io::Error) -> Failure {
    if error.kind() == io::ErrorKind::FileTooLarge {
        Failure::InputLimit
    } else {
        Failure::InvalidDocument
    }
}

struct MetadataReader {
    file: File,
    remaining: usize,
}

impl Read for MetadataReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let limit = buf.len().min(self.remaining);
        if limit == 0 && !buf.is_empty() {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        let read = self.file.read(&mut buf[..limit])?;
        self.remaining -= read;
        Ok(read)
    }
}

impl Seek for MetadataReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    #[test]
    fn detects_password_protection_on_a_real_ooxml_package() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/password-required.docx");
        assert!(matches!(password_required(&fixture), Ok(true)));
    }

    #[test]
    fn leaves_legacy_ole_unsupported() -> io::Result<()> {
        let mut compound = CompoundFile::create(Cursor::new(Vec::new()))?;
        compound
            .create_stream("/WordDocument")?
            .write_all(b"legacy")?;
        assert!(matches!(inspect(compound), Ok(false)));
        Ok(())
    }

    #[test]
    fn rejects_an_incomplete_office_envelope() -> io::Result<()> {
        let mut damaged = CompoundFile::create(Cursor::new(Vec::new()))?;
        damaged
            .create_stream(INFO_STREAM)?
            .write_all(&[4, 0, 4, 0])?;
        assert!(matches!(inspect(damaged), Err(Failure::InvalidDocument)));
        Ok(())
    }
}
