//! The table that lets albox-spawn start installed apps. The image has its own
//! table for the apps in /usr/apps; this one covers /opt/apps only.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::db::{sync_dir, Database};

/// Where the data partition's `apps` directory is mounted on the target.
const APPS_ROOT: &str = "/opt/apps";

/// `id TAB program [TAB argument]...` of one app, or why it cannot be started by the dispatcher.
fn entry(manifest: &str, name: &str) -> Result<String, String> {
    let manifest: toml::Table =
        toml::from_str(manifest).map_err(|e| format!("invalid app.toml: {e}"))?;
    if manifest.get("id").and_then(toml::Value::as_str) != Some(name) {
        return Err("app.toml id is not the package name".into());
    }
    let command: Vec<&str> = manifest
        .get("command")
        .and_then(toml::Value::as_array)
        .and_then(|command| command.iter().map(toml::Value::as_str).collect())
        .ok_or("app.toml command is not a list of strings")?;
    if command.iter().any(|arg| arg.chars().any(char::is_control)) {
        return Err("control character in app.toml command".into());
    }
    let program = command.first().ok_or("app.toml command is empty")?;
    let inside = program
        .strip_prefix(APPS_ROOT)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.strip_prefix(name))
        .and_then(|rest| rest.strip_prefix('/'));
    match inside {
        Some(rest) if rest.split('/').all(|part| !matches!(part, "" | "." | "..")) => {
            Ok(format!("{name}\t{}\n", command.join("\t")))
        }
        _ => Err(format!("app.toml command is not in {APPS_ROOT}/{name}")),
    }
}

/// Rewrite the table from what is installed. An app that the dispatcher cannot
/// start stays installed and is only left out.
pub fn write(database: &Database, apps: &Path) -> Result<(), String> {
    let mut text = String::new();
    for name in database.packages.keys() {
        let line = fs::read_to_string(apps.join(name).join("app.toml"))
            .map_err(|e| format!("read app.toml: {e}"))
            .and_then(|manifest| entry(&manifest, name));
        match line {
            Ok(line) => text.push_str(&line),
            Err(error) => eprintln!("albox-install: {name} cannot be launched: {error}"),
        }
    }
    let path = database.root.join("spawn.table");
    let tmp = database
        .root
        .join(format!(".spawn.table.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(|e| format!("open {}: {e}", tmp.display()))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    drop(file);
    fs::rename(&tmp, &path).map_err(|e| format!("rename spawn table: {e}"))?;
    sync_dir(&database.root)
}

#[cfg(test)]
mod tests {
    use super::entry;

    #[test]
    fn only_commands_inside_the_bundle_are_listed() {
        let check = |id: &str, command: &str| {
            entry(
                &format!("id = \"{id}\"\ncommand = [\"{command}\"]\n"),
                "app",
            )
        };
        assert_eq!(
            check("app", "/opt/apps/app/bin/run").unwrap(),
            "app\t/opt/apps/app/bin/run\n"
        );
        assert!(check("other", "/opt/apps/app/run").is_err());
        for command in [
            "/usr/bin/run",
            "/opt/apps/other/run",
            "/opt/apps/app2/run",
            "/opt/apps/app",
            "/opt/apps/app/",
            "/opt/apps/app/../other/run",
            "/opt/apps/app/a\\tb",
            "/opt/apps/app/a\\nb",
        ] {
            assert!(check("app", command).is_err(), "{command}");
        }
    }

    #[test]
    fn arguments_follow_the_program() {
        let check = |command: &str| entry(&format!("id = 'app'\ncommand = {command}\n"), "app");
        assert_eq!(
            check("['/opt/apps/app/run', '-a', 'b c', '']").unwrap(),
            "app\t/opt/apps/app/run\t-a\tb c\t\n"
        );
        for command in [
            "'/opt/apps/app/run'",
            "[]",
            "['/opt/apps/app/run', 1]",
            "['/opt/apps/app/run', \"a\\nb\"]",
        ] {
            assert!(check(command).is_err(), "{command}");
        }
    }
}
