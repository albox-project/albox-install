use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub depends: Vec<String>,
}

#[derive(Default)]
pub struct Database {
    pub root: PathBuf,
    pub packages: BTreeMap<String, Package>,
}

fn parse_status(text: &str) -> BTreeMap<String, Package> {
    let mut packages = BTreeMap::new();
    let mut current = Package::default();
    let mut active = false;
    for line in text.lines() {
        if line.trim().is_empty() {
            if active && !current.name.is_empty() {
                packages.insert(current.name.clone(), current.clone());
            }
            current = Package::default();
            active = false;
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            match key {
                "Package" => {
                    if active && !current.name.is_empty() {
                        packages.insert(current.name.clone(), current.clone());
                    }
                    current = Package {
                        name: value.trim().to_string(),
                        ..Package::default()
                    };
                    active = true;
                }
                "Version" if active => current.version = value.trim().to_string(),
                "Depends" if active => {
                    current.depends = value
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                }
                _ => {}
            }
        }
    }
    if active && !current.name.is_empty() {
        packages.insert(current.name.clone(), current);
    }
    packages
}

impl Database {
    pub fn load(root: &Path) -> Result<Self, String> {
        let path = root.join("status");
        let mut packages = BTreeMap::new();
        if path.exists() {
            let mut text = String::new();
            File::open(&path)
                .map_err(|e| format!("open {}: {e}", path.display()))?
                .read_to_string(&mut text)
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            packages = parse_status(&text);
        }
        Ok(Self {
            root: root.to_path_buf(),
            packages,
        })
    }

    pub fn save(&self) -> Result<(), String> {
        let path = self.root.join("status");
        let tmp = self.root.join(format!(".status.{}", std::process::id()));
        let mut text = String::new();
        for package in self.packages.values() {
            text.push_str(&format!(
                "Package: {}\nVersion: {}\n",
                package.name, package.version
            ));
            if !package.depends.is_empty() {
                text.push_str(&format!("Depends: {}\n", package.depends.join(", ")));
            }
            text.push('\n');
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .map_err(|e| format!("open {}: {e}", tmp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        file.sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
        drop(file);
        fs::rename(&tmp, &path).map_err(|e| format!("rename status: {e}"))?;
        sync_dir(&self.root)?;
        Ok(())
    }

    pub fn write_list(&self, name: &str, files: &[String]) -> Result<(), String> {
        let dir = self.root.join("info");
        fs::create_dir_all(&dir).map_err(|e| format!("create info: {e}"))?;
        let path = dir.join(format!("{name}.list"));
        let tmp = dir.join(format!(".{name}.{}.list", std::process::id()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .map_err(|e| format!("open {}: {e}", tmp.display()))?;
        for item in files {
            writeln!(file, "{item}").map_err(|e| format!("write {}: {e}", tmp.display()))?;
        }
        file.sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
        drop(file);
        fs::rename(&tmp, &path).map_err(|e| format!("rename file list: {e}"))?;
        sync_dir(&dir)
    }

    pub fn read_list(&self, name: &str) -> Result<Vec<String>, String> {
        let path = self.root.join("info").join(format!("{name}.list"));
        let text =
            fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Ok(text.lines().map(str::to_string).collect())
    }

    pub fn remove_list(&self, name: &str) -> Result<(), String> {
        let path = self.root.join("info").join(format!("{name}.list"));
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
        }
        Ok(())
    }
}

pub fn sync_dir(path: &Path) -> Result<(), String> {
    let dir = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    dir.sync_all()
        .map_err(|e| format!("sync {}: {e}", path.display()))
}

pub struct Lock(#[allow(dead_code)] File);

pub fn lock_db(root: &Path) -> Result<Lock, String> {
    fs::create_dir_all(root).map_err(|e| format!("create {}: {e}", root.display()))?;
    let path = root.join("lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result != 0 {
        return Err(format!(
            "database is locked: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(Lock(file))
}
