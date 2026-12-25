//! Checksums that accompany an OVF export.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use whiter_core::{ByteRange, CoreResult};
use whiter_storage::image;

use crate::Progress;
use crate::machine::{invalid, read_text};
use crate::ovf::{members, read_member};

const BUFFER: usize = 1024 * 1024;

enum Hash {
    /// Finds damage, but is no protection against deliberate changes.
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hash {
    fn new(algorithm: &str) -> Option<Self> {
        match algorithm.to_ascii_uppercase().as_str() {
            "SHA1" => Some(Self::Sha1(Sha1::new())),
            "SHA256" => Some(Self::Sha256(Sha256::new())),
            "SHA512" => Some(Self::Sha512(Sha512::new())),
            _ => None,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(hash) => hash.update(bytes),
            Self::Sha256(hash) => hash.update(bytes),
            Self::Sha512(hash) => hash.update(bytes),
        }
    }

    fn finish(self) -> String {
        match self {
            Self::Sha1(hash) => hex::encode(hash.finalize()),
            Self::Sha256(hash) => hex::encode(hash.finalize()),
            Self::Sha512(hash) => hex::encode(hash.finalize()),
        }
    }
}

struct Entry<'a> {
    algorithm: &'a str,
    file: &'a str,
    digest: &'a str,
}

/// Lines have the form `SHA256(disk.vmdk)= 0123...`.
fn parse(text: &str) -> CoreResult<Vec<Entry<'_>>> {
    let entry = |line| -> Option<Entry<'_>> {
        let (algorithm, rest) = str::split_once(line, '(')?;
        let (file, digest) = rest.rsplit_once(')')?;
        Some(Entry {
            algorithm: algorithm.trim(),
            file,
            digest: digest.trim_start().strip_prefix('=')?.trim(),
        })
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            entry(line).ok_or_else(|| invalid(format!("unexpected manifest line '{line}'")))
        })
        .collect()
}

pub(crate) fn verify_ova(path: &Path, progress: &Progress) -> CoreResult<bool> {
    let members = members(path)?;
    let Some(manifest) = members.iter().find(|member| member.name.ends_with(".mf")) else {
        return Ok(false);
    };
    let text = read_member(path, manifest)?;
    let mut files = Vec::new();
    for entry in parse(&text)? {
        let member = members
            .iter()
            .find(|member| member.name == entry.file)
            .ok_or_else(|| missing(entry.file))?;
        files.push((entry, member.range));
    }
    let is_listed = |name: &str| files.iter().any(|(entry, _)| entry.file == name);
    if let Some(member) = members
        .iter()
        .find(|member| !is_listed(&member.name) && !is_metadata(&member.name))
    {
        return Err(not_covered(&member.name));
    }
    progress.restart(files.iter().map(|(_, range)| range.length).sum());
    for (entry, range) in &files {
        check(path, *range, entry, progress)?;
    }
    Ok(true)
}

/// The manifest itself and the signature over it.
fn is_metadata(name: &str) -> bool {
    name.ends_with(".mf") || name.ends_with(".cert")
}

fn not_covered(file: &str) -> whiter_core::CoreError {
    invalid(format!("the manifest does not cover '{file}'"))
}

/// `used` are the names of the files that an import would read.
pub(crate) fn verify_ovf(path: &Path, used: &[&str], progress: &Progress) -> CoreResult<bool> {
    let manifest = path.with_extension("mf");
    if !manifest.exists() {
        return Ok(false);
    }
    let text = read_text(&manifest)?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut files = Vec::new();
    for entry in parse(&text)? {
        let file = image::resolve(dir, entry.file).map_err(|_| missing(entry.file))?;
        let length = std::fs::metadata(&file)
            .map_err(|_| missing(entry.file))?
            .len();
        files.push((entry, file, ByteRange { offset: 0, length }));
    }
    let is_listed = |name: &str| files.iter().any(|(entry, _, _)| entry.file == name);
    if let Some(name) = used.iter().find(|name| !is_listed(name)) {
        return Err(not_covered(name));
    }
    progress.restart(files.iter().map(|(_, _, range)| range.length).sum());
    for (entry, file, range) in &files {
        check(file, *range, entry, progress)?;
    }
    Ok(true)
}

fn missing(file: &str) -> whiter_core::CoreError {
    invalid(format!(
        "'{file}' is listed in the manifest, but does not exist"
    ))
}

fn check(path: &Path, range: ByteRange, entry: &Entry, progress: &Progress) -> CoreResult<()> {
    let mut hash = Hash::new(entry.algorithm)
        .ok_or_else(|| invalid(format!("unknown checksum '{}'", entry.algorithm)))?;
    let mut read = || -> std::io::Result<()> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(range.offset))?;
        let mut content = file.take(range.length);
        let mut buffer = vec![0u8; BUFFER];
        loop {
            let count = content.read(&mut buffer)?;
            if count == 0 {
                return Ok(());
            }
            hash.update(buffer.get(..count).unwrap_or_default());
            progress.advance(count as u64);
        }
    };
    read().map_err(|err| invalid(format!("failed to read '{}': {err}", entry.file)))?;
    if hash.finish().eq_ignore_ascii_case(entry.digest) {
        return Ok(());
    }
    Err(invalid(format!(
        "'{}' does not match its checksum in the manifest",
        entry.file
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn write_ova(path: &Path, files: &[(&str, &[u8])]) -> std::io::Result<()> {
        let mut archive = tar::Builder::new(File::create(path)?);
        for (name, content) in files {
            let mut header = tar::Header::new_ustar();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive.append_data(&mut header, name, *content)?;
        }
        archive.finish()
    }

    /// Manifest with the checksums of `files` in the form that OVF tools write.
    fn manifest(files: &[(&str, &[u8])]) -> String {
        let digest = |content: &[u8]| hex::encode(Sha256::digest(content));
        files
            .iter()
            .map(|(name, content)| format!("SHA256({name})= {}\n", digest(content)))
            .collect()
    }

    #[test]
    fn archives_are_checked_completely() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("vm.ova");
        let progress = Progress::default();
        let files: [(&str, &[u8]); 2] = [("vm.ovf", b"<Envelope/>"), ("disk.vmdk", &[5; 3000])];
        let [description, disk] = files;
        let complete = manifest(&files);
        let with_manifest = |text: &str, disk| -> CoreResult<bool> {
            let members = [description, ("vm.mf", text.as_bytes()), disk];
            write_ova(&path, &members).map_err(|err| invalid(err.to_string()))?;
            verify_ova(&path, &progress)
        };
        assert!(with_manifest(&complete, disk)?);
        assert_eq!(progress.done(), progress.total());

        let changed = with_manifest(&complete, ("disk.vmdk", &[6; 3000]));
        let uncovered = with_manifest(&manifest(&[description]), disk);
        let renamed = with_manifest(&complete, ("other.vmdk", disk.1));
        let weak = with_manifest(&complete.replace("SHA256", "CRC32"), disk);
        for refused in [changed, uncovered, renamed, weak] {
            assert!(refused.is_err());
        }

        write_ova(&path, &files)?;
        assert!(!verify_ova(&path, &progress)?);
        Ok(())
    }

    #[test]
    fn exports_next_to_their_disks_are_checked() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("vm.ovf");
        let progress = Progress::default();
        let files: [(&str, &[u8]); 2] = [("vm.ovf", b"<Envelope/>"), ("disk.vmdk", &[5; 3000])];
        for (name, content) in files {
            std::fs::write(dir.path().join(name), content)?;
        }
        let used = ["vm.ovf", "disk.vmdk"];
        assert!(!verify_ovf(&path, &used, &progress)?);
        std::fs::write(dir.path().join("vm.mf"), manifest(&files))?;
        assert!(verify_ovf(&path, &used, &progress)?);
        assert!(verify_ovf(&path, &["vm.ovf", "second.vmdk"], &progress).is_err());
        std::fs::write(dir.path().join("disk.vmdk"), b"changed")?;
        assert!(verify_ovf(&path, &used, &progress).is_err());
        Ok(())
    }
}
