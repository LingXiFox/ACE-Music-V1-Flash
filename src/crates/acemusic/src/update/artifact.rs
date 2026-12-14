//! Select and verify native CLI install artifacts independently of desktop manifests.
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::Read;

use super::REPOSITORY;

/// Accept an exact stable tag, not a prerelease or a path.
pub fn stable_tag(version: &str) -> Result<String> {
    let version = version.strip_prefix('v').unwrap_or(version);
    let mut parts = version.split('.');
    if !(0..3).all(|_| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'))
                && part.parse::<u64>().is_ok()
        })
    }) || parts.next().is_some()
    {
        bail!("Expected a stable version such as 0.2.0");
    }
    Ok(format!("v{version}"))
}

pub fn asset_name(os: &str, arch: &str) -> Result<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Ok("acemusic-darwin-arm64.tar.gz"),
        ("linux", "x86_64") => Ok("acemusic-linux-x86_64.tar.gz"),
        ("windows", "x86_64") => Ok("acemusic-windows-amd64.zip"),
        _ => bail!("No published CLI archive for {os}/{arch}"),
    }
}

/// Pin the download and its checksum to the same official release.
pub fn asset_urls(version: &str, os: &str, arch: &str) -> Result<(String, String)> {
    let tag = stable_tag(version)?;
    let asset = asset_name(os, arch)?;
    let url = format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{asset}");
    let checksum_url = format!("{url}.sha256");
    Ok((url, checksum_url))
}

/// The release packager emits one digest and its archive filename.
pub fn verify_archive(mut reader: impl Read, sidecar: &str, asset: &str) -> Result<()> {
    let mut fields = sidecar.split_whitespace();
    let digest = fields.next().context("Missing archive SHA256")?;
    if digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || fields.next() != Some(asset)
        || fields.next().is_some()
    {
        bail!("Invalid SHA256 companion for {asset}");
    }
    let mut actual = Sha256::new();
    let mut buf = [0; 64 * 1024];
    loop {
        let bytes = reader.read(&mut buf).context("Could not read CLI archive")?;
        if bytes == 0 {
            break;
        }
        actual.update(&buf[..bytes]);
    }
    if !format!("{:x}", actual.finalize()).eq_ignore_ascii_case(digest) {
        bail!("Archive SHA256 mismatch for {asset}");
    }
    Ok(())
}

/// The native release archive must contain only this executable. Write it to
/// a fresh staging file; on error the caller must discard that staging file.
pub fn unpack_tar_gz(reader: impl Read, mut staging: impl std::io::Write) -> Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    let mut entries = archive.entries().context("Invalid CLI archive")?;
    let mut entry = entries.next().context("CLI archive is empty")??;
    if entry.path_bytes().as_ref() != b"acemusic" || !entry.header().entry_type().is_file() {
        bail!("CLI archive must contain the regular file acemusic");
    }
    let size = entry.size();
    if size == 0 || size > 256 * 1024 * 1024 {
        bail!("CLI executable size is out of range");
    }
    if std::io::copy(&mut entry, &mut staging)? != size {
        bail!("CLI archive ended before the executable was complete");
    }
    if entries.next().is_some() {
        bail!("CLI archive contains unexpected entries");
    }
    Ok(())
}

/// Attempt one same-directory replacement; do not unlink the destination on
/// failure (including a locked Windows executable). The caller must stage,
/// verify and back up the executable before invoking this operation.
pub fn replace_executable(staged: &std::path::Path, installed: &std::path::Path) -> Result<()> {
    if staged == installed || staged.parent() != installed.parent() {
        bail!("CLI replacement must use a distinct sibling staging file");
    }
    for path in [staged, installed] {
        if !std::fs::symlink_metadata(path)
            .with_context(|| format!("Cannot inspect {}", path.display()))?
            .is_file()
        {
            bail!("Not a regular CLI executable: {}", path.display());
        }
    }
    std::fs::rename(staged, installed)
        .with_context(|| format!("Could not replace {}", installed.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_release_is_pinned_to_the_official_platform_asset() {
        let (archive, checksum) = asset_urls("v0.2.0", "windows", "x86_64").unwrap();
        assert_eq!(
            archive,
            "https://github.com/ACE-Music/ACE-Music-V1-Flash/releases/download/v0.2.0/acemusic-windows-amd64.zip"
        );
        assert_eq!(checksum, format!("{archive}.sha256"));
        assert!(asset_urls("0.2.0", "windows", "aarch64").is_err());
        for bad in ["", "v2", "0.2.0-rc.1", "0.2.0/../other", "v00.1.0"] {
            assert!(stable_tag(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn companion_must_match_the_archive_name_and_contents() {
        let asset = "acemusic-linux-x86_64.tar.gz";
        let bytes = b"fixture";
        let digest = format!("{:x}", Sha256::digest(bytes));
        let valid = format!("{digest}  {asset}\n");
        assert!(verify_archive(&bytes[..], &valid, asset).is_ok());
        assert!(verify_archive(&b"corrupt"[..], &valid, asset).is_err());
        assert!(verify_archive(&bytes[..], &valid, "different.tar.gz").is_err());
        assert!(verify_archive(&bytes[..], &format!("{valid}extra"), asset).is_err());
    }

    fn fixture_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder.append_data(&mut header, name, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn unpack_only_the_expected_executable() {
        let good = fixture_tar(&[("acemusic", b"new program")]);
        let mut output = Vec::new();
        unpack_tar_gz(&good[..], &mut output).unwrap();
        assert_eq!(output, b"new program");
        let extra = fixture_tar(&[("acemusic", b"candidate"), ("extra", b"unexpected")]);
        assert!(unpack_tar_gz(&extra[..], Vec::new()).is_err());
        let wrong = fixture_tar(&[("other", b"candidate")]);
        assert!(unpack_tar_gz(&wrong[..], Vec::new()).is_err());
    }

    #[test]
    fn a_rejected_replacement_keeps_the_installed_executable() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("acemusic-replace-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let installed = root.join("acemusic");
        let staged = root.join("candidate");
        fs::write(&installed, b"old").unwrap();
        assert!(replace_executable(&staged, &installed).is_err());
        assert_eq!(fs::read(&installed).unwrap(), b"old");
        fs::write(&staged, b"new").unwrap();
        replace_executable(&staged, &installed).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"new");
        assert!(!staged.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
