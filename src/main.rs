mod bus;
mod db;
mod deps;
mod ipk;
mod table;

use std::env;
use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn fail(message: &str) -> ! {
    eprintln!("albox-install: {message}");
    std::process::exit(1);
}

struct Paths {
    data: PathBuf,
    apps: PathBuf,
    state: PathBuf,
    opkg_status: PathBuf,
    bus: PathBuf,
    broker_uid: Option<u32>,
}

fn parse_broker_uid(raw: Option<&std::ffi::OsStr>) -> Result<Option<u32>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let s = raw
        .to_str()
        .ok_or_else(|| "invalid ALBOX_INSTALL_BROKER_UID: not valid UTF-8".to_string())?;
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid ALBOX_INSTALL_BROKER_UID: {s:?}"));
    }
    s.parse::<u32>()
        .map(Some)
        .map_err(|e| format!("invalid ALBOX_INSTALL_BROKER_UID: {e}"))
}

impl Paths {
    fn from_env() -> Result<Self, String> {
        let data =
            PathBuf::from(env::var("ALBOX_INSTALL_DATA").unwrap_or_else(|_| "/mnt/data".into()));
        let broker_uid = parse_broker_uid(env::var_os("ALBOX_INSTALL_BROKER_UID").as_deref())?;
        Ok(Self {
            apps: data.join("apps"),
            state: data.join("albox-install"),
            opkg_status: PathBuf::from(
                env::var("ALBOX_INSTALL_OPKG_STATUS")
                    .unwrap_or_else(|_| "/var/lib/opkg/status".into()),
            ),
            bus: PathBuf::from(
                env::var("ALBOX_INSTALL_BUS")
                    .unwrap_or_else(|_| "/run/albox/ipc-broker.sock".into()),
            ),
            data,
            broker_uid,
        })
    }
}

fn check_space(path: &Path) -> Result<(), String> {
    let c_path = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| format!("invalid path: {}", path.display()))?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(format!("cannot statvfs {}", path.display()));
    }
    // Needed on 32-bit glibc where f_bavail/f_frsize are u32 and would overflow.
    #[allow(clippy::useless_conversion)]
    let bytes = u64::from(stat.f_bavail) * u64::from(stat.f_frsize);
    if bytes < 16 * 1024 * 1024 {
        return Err(format!(
            "only {bytes} free bytes on {} (need 16777216)",
            path.display()
        ));
    }
    if stat.f_favail < 128 {
        return Err(format!(
            "only {} free inodes on {} (need 128)",
            stat.f_favail,
            path.display()
        ));
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn staging_root(paths: &Paths) -> PathBuf {
    paths.state.join("staging").join(format!(
        "{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ))
}

/// Removes the staged files however the install ends.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cmd_install(paths: &Paths, archive_path: &Path) -> Result<(), String> {
    if !paths.data.is_dir() {
        return Err(format!("{} is not a directory", paths.data.display()));
    }
    check_space(&paths.data)?;
    let _lock = db::lock_db(&paths.state)?;
    let mut database = db::Database::load(&paths.state)?;
    let control = ipk::read_control_file(archive_path)?;
    let name = ipk::field(&control, "Package").ok_or("Package field missing")?;
    let version = ipk::field(&control, "Version").ok_or("Version field missing")?;
    if !valid_name(&name) {
        return Err(format!("invalid package name: {name}"));
    }
    let target = paths.apps.join(&name);
    if target.exists() || target.is_symlink() {
        return Err(format!("app already installed: {name}"));
    }
    let archive = ipk::extract(archive_path, &name)?;
    let depends: Vec<String> = ipk::field(&archive.control, "Depends")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    deps::check(&depends, &paths.opkg_status, &database)?;

    // We hold the lock, so anything here is left over from an interrupted install.
    let _ = fs::remove_dir_all(paths.state.join("staging"));
    let staging = Staging(staging_root(paths));
    let app_stage = staging.0.join("apps").join(&name);
    fs::create_dir_all(&app_stage).map_err(|e| format!("create {}: {e}", app_stage.display()))?;
    ipk::write_files(&app_stage, &archive.data)?;
    db::sync_dir(&app_stage)?;

    fs::create_dir_all(&paths.apps).map_err(|e| format!("create {}: {e}", paths.apps.display()))?;
    fs::rename(&app_stage, &target)
        .map_err(|e| format!("rename app into {}: {e}", target.display()))?;
    db::sync_dir(&paths.apps)?;

    database.packages.insert(
        name.clone(),
        db::Package {
            name: name.clone(),
            version,
            depends,
        },
    );
    let files: Vec<String> = archive.data.iter().map(|(path, _)| path.clone()).collect();
    database.write_list(&name, &files)?;
    database.save()?;
    table::write(&database, &paths.apps)?;
    bus::apps_changed(&paths.bus, paths.broker_uid);
    println!("installed {name}");
    Ok(())
}

fn cmd_remove(paths: &Paths, name: &str) -> Result<(), String> {
    let _lock = db::lock_db(&paths.state)?;
    let mut database = db::Database::load(&paths.state)?;
    if !database.packages.contains_key(name) {
        return Err(format!("package not installed: {name}"));
    }
    let dependents = deps::reverse_dependents(name, &database);
    if !dependents.is_empty() {
        return Err(format!("package is required by {}", dependents.join(", ")));
    }
    bus::stop_app(&paths.bus, paths.broker_uid, name)?;
    let app = paths.apps.join(name);
    if app.exists() || app.is_symlink() {
        fs::remove_dir_all(&app).map_err(|e| format!("remove {}: {e}", app.display()))?;
    }
    db::sync_dir(&paths.apps)?;
    database.remove_list(name)?;
    database.packages.remove(name);
    database.save()?;
    table::write(&database, &paths.apps)?;
    bus::apps_changed(&paths.bus, paths.broker_uid);
    println!("removed {name}");
    Ok(())
}

fn cmd_list(paths: &Paths) -> Result<(), String> {
    let database = db::Database::load(&paths.state)?;
    for package in database.packages.values() {
        println!("{}\t{}", package.name, package.version);
    }
    Ok(())
}

fn cmd_info(paths: &Paths, name: &str) -> Result<(), String> {
    let database = db::Database::load(&paths.state)?;
    let package = database
        .packages
        .get(name)
        .ok_or_else(|| format!("package not installed: {name}"))?;
    println!("Package: {}", package.name);
    println!("Version: {}", package.version);
    if !package.depends.is_empty() {
        println!("Depends: {}", package.depends.join(", "));
    }
    for file in database.read_list(name)? {
        println!("file: {file}");
    }
    Ok(())
}

fn main() {
    // Apps run as another user, so what is installed must be readable to all.
    unsafe { libc::umask(0o022) };
    let mut args = env::args().skip(1);
    let command = args
        .next()
        .unwrap_or_else(|| fail("usage: albox-install <install|remove|list|info> [arg]"));
    let paths = Paths::from_env().unwrap_or_else(|error| fail(&error));
    let result = match command.as_str() {
        "install" => {
            let archive = args
                .next()
                .unwrap_or_else(|| fail("usage: albox-install install <file.ipk>"));
            cmd_install(&paths, Path::new(&archive))
        }
        "remove" => {
            let name = args
                .next()
                .unwrap_or_else(|| fail("usage: albox-install remove <pkg>"));
            cmd_remove(&paths, &name)
        }
        "list" => cmd_list(&paths),
        "info" => {
            let name = args
                .next()
                .unwrap_or_else(|| fail("usage: albox-install info <pkg>"));
            cmd_info(&paths, &name)
        }
        _ => fail("usage: albox-install <install|remove|list|info> [arg]"),
    };
    if let Err(error) = result {
        fail(&error);
    }
    let mut stdout = std::io::stdout();
    let _ = stdout.flush();
}
