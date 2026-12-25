use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;
use lzma_rs::xz_decompress;
use ruzstd::StreamingDecoder;
use tar::{Archive, EntryType};

#[derive(Debug)]
pub enum Entry {
    File { contents: Vec<u8>, executable: bool },
    Symlink(String),
}

#[derive(Debug)]
pub struct Ipk {
    pub control: Vec<u8>,
    pub data: Vec<(String, Entry)>,
}

fn members(path: &Path) -> Result<(Vec<u8>, String, Vec<u8>, String), String> {
    let mut archive =
        ar::Archive::new(File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?);
    let mut control_tar = None;
    let mut data_tar = None;
    while let Some(entry) = archive.next_entry() {
        let mut entry = entry.map_err(|e| format!("read ar member: {e}"))?;
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .map_err(|e| format!("read ar member: {e}"))?;
        let name = String::from_utf8_lossy(&entry.header().identifier())
            .trim_end()
            .to_string();
        if name.starts_with("control.tar") {
            control_tar = Some((bytes, name));
        } else if name.starts_with("data.tar") {
            data_tar = Some((bytes, name));
        }
    }
    let control = control_tar.ok_or("control.tar member missing")?;
    let data = data_tar.ok_or("data.tar member missing")?;
    Ok((control.0, control.1, data.0, data.1))
}

pub fn read_control_file(path: &Path) -> Result<Vec<u8>, String> {
    let (bytes, name, _, _) = members(path)?;
    read_control(&bytes, &name)
}

pub fn extract(path: &Path, app_id: &str) -> Result<Ipk, String> {
    let (control_tar, control_name, data_tar, data_name) = members(path)?;
    let control = read_control(&control_tar, &control_name)?;
    let data = read_data(&data_tar, &data_name, app_id)?;
    Ok(Ipk { control, data })
}

fn decoder<'a>(bytes: &'a [u8], name: &str) -> Result<Box<dyn Read + 'a>, String> {
    if name.ends_with(".gz") {
        Ok(Box::new(GzDecoder::new(bytes)))
    } else if name.ends_with(".xz") || name.ends_with(".lzma") {
        let mut output = Vec::new();
        xz_decompress(&mut Cursor::new(bytes), &mut output)
            .map_err(|e| format!("xz decompress: {e}"))?;
        Ok(Box::new(Cursor::new(output)))
    } else if name.ends_with(".zst") {
        let mut decoder =
            StreamingDecoder::new(Cursor::new(bytes)).map_err(|e| format!("zstd decoder: {e}"))?;
        let mut output = Vec::new();
        decoder
            .read_to_end(&mut output)
            .map_err(|e| format!("zstd decompress: {e}"))?;
        // The decoder reads the checksum but leaves the comparison to us.
        let frame = &decoder.decoder;
        if let Some(expected) = frame.get_checksum_from_data() {
            if frame.get_calculated_checksum() != Some(expected) {
                return Err(format!("{name} is damaged: checksum mismatch"));
            }
        }
        if decoder.get_ref().position() != bytes.len() as u64 {
            return Err(format!("{name} has data after the zstd frame"));
        }
        Ok(Box::new(Cursor::new(output)))
    } else {
        Ok(Box::new(Cursor::new(bytes)))
    }
}

fn read_control(bytes: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let mut archive = Archive::new(decoder(bytes, name)?);
    for entry in archive.entries().map_err(|e| format!("control tar: {e}"))? {
        let mut entry = entry.map_err(|e| format!("control tar entry: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("control path: {e}"))?
            .into_owned();
        if path == Path::new("./control") || path == Path::new("control") {
            let mut control = Vec::new();
            entry
                .read_to_end(&mut control)
                .map_err(|e| format!("read control: {e}"))?;
            return Ok(control);
        }
    }
    Err("control file missing".into())
}

pub fn validate_relocate_path(raw: &Path, app_id: &str) -> Result<Option<PathBuf>, String> {
    let path = Path::new(raw);
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                parts.push(part.to_str().ok_or("non-UTF-8 path")?.to_string())
            }
            Component::CurDir | Component::RootDir => {}
            Component::ParentDir => {
                return Err(format!("path escapes archive: {}", path.display()))
            }
            Component::Prefix(_) => {
                return Err(format!("unsupported path prefix: {}", path.display()))
            }
        }
    }
    let bare = parts.is_empty()
        || matches!(parts.as_slice(), [p] if p == "usr" || p == "opt")
        || matches!(parts.as_slice(), [p, q] if (p == "usr" || p == "opt") && q == "apps");
    if bare {
        return Ok(None);
    }
    if parts.len() < 3
        || !matches!(parts[0].as_str(), "usr" | "opt")
        || parts[1] != "apps"
        || parts[2] != app_id
    {
        return Err(format!("path outside {app_id} bundle: {}", path.display()));
    }
    Ok(Some(parts[3..].iter().collect()))
}

fn read_data(bytes: &[u8], name: &str, app_id: &str) -> Result<Vec<(String, Entry)>, String> {
    let mut archive = Archive::new(decoder(bytes, name)?);
    let mut files = Vec::new();
    for entry in archive.entries().map_err(|e| format!("data tar: {e}"))? {
        let entry = entry.map_err(|e| format!("data tar entry: {e}"))?;
        let kind = entry.header().entry_type();
        let raw = entry
            .path()
            .map_err(|e| format!("data path: {e}"))?
            .into_owned();
        let relative = match validate_relocate_path(&raw, app_id)? {
            Some(relative) => relative,
            None => {
                if !kind.is_dir() {
                    return Err(format!("unexpected bare entry: {}", raw.display()));
                }
                continue;
            }
        };
        if kind.is_dir() {
            continue;
        }
        let relative = relative.to_string_lossy().replace('\\', "/");
        if kind.is_file() {
            let mode = entry
                .header()
                .mode()
                .map_err(|e| format!("data mode: {e}"))?;
            let mut reader = entry;
            let mut contents = Vec::new();
            reader
                .read_to_end(&mut contents)
                .map_err(|e| format!("read data: {e}"))?;
            files.push((
                relative,
                Entry::File {
                    contents,
                    executable: mode & 0o111 != 0,
                },
            ));
            continue;
        }
        if kind.is_symlink() {
            let link = entry
                .header()
                .link_name()
                .map_err(|e| format!("symlink target: {e}"))?
                .ok_or("symlink without target")?;
            let link = link.to_string_lossy().replace('\\', "/");
            let target = Path::new(&link);
            if target.is_absolute()
                || target
                    .components()
                    .any(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
            {
                return Err(format!("unsafe symlink target: {link:?}"));
            }
            files.push((relative, Entry::Symlink(link)));
            continue;
        }
        if kind == EntryType::Link {
            let link = entry
                .header()
                .link_name()
                .map_err(|e| format!("hardlink name: {e}"))?;
            let link = link.ok_or("hardlink without target")?;
            let target = validate_relocate_path(&link, app_id)?
                .ok_or("hardlink to archive root")?
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, Entry::Symlink(target)));
            continue;
        }
        return Err(format!("unsupported tar entry: {}", raw.display()));
    }
    if !files.iter().any(|(path, _)| path == "app.toml") {
        return Err("app.toml missing from data.tar".into());
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::validate_relocate_path;
    use std::path::Path;

    #[test]
    fn parent_entries_are_refused() {
        assert!(
            validate_relocate_path(Path::new("opt/apps/hello/../../etc/passwd"), "hello").is_err()
        );
        assert!(validate_relocate_path(Path::new("../hello/app.toml"), "hello").is_err());
        assert!(
            validate_relocate_path(Path::new("usr/apps/hello/../other/app.toml"), "hello").is_err()
        );
    }

    #[test]
    fn bundle_entries_are_relocated() {
        assert_eq!(
            validate_relocate_path(Path::new("./opt/apps/hello/app.toml"), "hello")
                .unwrap()
                .unwrap(),
            Path::new("app.toml")
        );
        assert!(validate_relocate_path(Path::new("opt"), "hello")
            .unwrap()
            .is_none());
        assert!(validate_relocate_path(Path::new("opt/apps/other/app.toml"), "hello").is_err());
    }

    #[test]
    fn usr_bundle_entries_are_relocated() {
        assert_eq!(
            validate_relocate_path(Path::new("./usr/apps/demo/app.toml"), "demo")
                .unwrap()
                .unwrap(),
            Path::new("app.toml")
        );
        assert_eq!(
            validate_relocate_path(Path::new("/usr/apps/demo/data/libapp.so"), "demo")
                .unwrap()
                .unwrap(),
            Path::new("data/libapp.so")
        );
        assert_eq!(
            validate_relocate_path(Path::new("usr/apps/demo"), "demo")
                .unwrap()
                .unwrap(),
            Path::new("")
        );
        assert!(validate_relocate_path(Path::new("usr/apps/other/app.toml"), "demo").is_err());
    }
}

pub fn field(control: &[u8], key: &str) -> Option<String> {
    let control = String::from_utf8_lossy(control);
    for line in control.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case(key) {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

pub fn write_files(root: &Path, files: &[(String, Entry)]) -> Result<(), String> {
    for (relative, entry) in files {
        let target = root.join(relative);
        if !target.starts_with(root) {
            return Err(format!("path escapes staging: {relative}"));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        match entry {
            Entry::Symlink(link) => {
                std::os::unix::fs::symlink(link, &target)
                    .map_err(|e| format!("symlink {}: {e}", target.display()))?;
            }
            Entry::File {
                contents,
                executable,
            } => {
                fs::write(&target, contents)
                    .map_err(|e| format!("write {}: {e}", target.display()))?;
                // Only the executable bit is taken from the archive: apps run as
                // another user, and setuid or shared-writable files are refused.
                let mode = if *executable { 0o755 } else { 0o644 };
                fs::set_permissions(&target, fs::Permissions::from_mode(mode))
                    .map_err(|e| format!("chmod {}: {e}", target.display()))?;
            }
        }
    }
    Ok(())
}
