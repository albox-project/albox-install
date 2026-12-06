use std::collections::HashSet;
use std::fs;
use std::path::Path;

use crate::db::Database;

pub fn installed_packages(path: &Path) -> HashSet<String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut names = HashSet::new();
    let mut package = None;
    let mut installed = false;
    for line in text.lines() {
        if line.trim().is_empty() {
            if installed {
                if let Some(name) = package.take() {
                    names.insert(name);
                }
            }
            package = None;
            installed = false;
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            match key {
                "Package" => {
                    if installed {
                        if let Some(name) = package.take() {
                            names.insert(name);
                        }
                    }
                    installed = false;
                    package = Some(value.trim().to_string());
                }
                "Status" if value.contains("install ok installed") => installed = true,
                "Status" => installed = false,
                _ => {}
            }
        }
    }
    if installed {
        if let Some(name) = package {
            names.insert(name);
        }
    }
    names
}

pub fn check(depends: &[String], status_path: &Path, db: &Database) -> Result<(), String> {
    let mut available = installed_packages(status_path);
    for name in db.packages.keys() {
        available.insert(name.clone());
    }
    let mut missing = Vec::new();
    for dependency in depends {
        let name = dependency.split_whitespace().next().unwrap_or("");
        if !available.contains(name) {
            missing.push(name.to_string());
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("dependency missing-{}", missing.join(",missing-")))
    }
}

pub fn reverse_dependents(name: &str, db: &Database) -> Vec<String> {
    db.packages
        .values()
        .filter(|package| {
            package
                .depends
                .iter()
                .any(|dep| dep.split_whitespace().next() == Some(name))
        })
        .map(|package| package.name.clone())
        .collect()
}
