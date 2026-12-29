use std::fs;
use std::path::PathBuf;
use std::process::Command;

use flate2::write::GzEncoder;
use flate2::Compression;

fn binary() -> String {
    env!("CARGO_BIN_EXE_albox-install").to_string()
}

fn tar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, contents) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(if name.ends_with("/run") {
            0o4775
        } else {
            0o644
        });
        header.set_cksum();
        builder
            .append_data(&mut header, name, &contents[..])
            .unwrap();
    }
    builder.into_inner().unwrap()
}

fn ar_bytes_named(control: &[u8], data: &[u8], control_name: &[u8], data_name: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    {
        let mut builder = ar::GnuBuilder::new(
            &mut output,
            vec![
                b"debian-binary".to_vec(),
                control_name.to_vec(),
                data_name.to_vec(),
            ],
        );
        builder
            .append(
                &ar::Header::new(b"debian-binary".to_vec(), 4),
                &b"2.0\n"[..],
            )
            .unwrap();
        builder
            .append(
                &ar::Header::new(control_name.to_vec(), control.len() as u64),
                control,
            )
            .unwrap();
        builder
            .append(
                &ar::Header::new(data_name.to_vec(), data.len() as u64),
                data,
            )
            .unwrap();
    }
    output
}

fn ar_bytes(control: &[u8], data: &[u8]) -> Vec<u8> {
    ar_bytes_named(control, data, b"control.tar", b"data.tar")
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "albox-install-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let data = root.join("data");
        fs::create_dir_all(data.join("apps")).unwrap();
        fs::create_dir_all(root.join("base/var/lib/opkg")).unwrap();
        fs::write(
            root.join("base/var/lib/opkg/status"),
            "Package: flutter-engine\nStatus: install ok installed\nVersion: 1\n\n",
        )
        .unwrap();
        Self { root }
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }
    fn status(&self) -> PathBuf {
        self.root.join("base/var/lib/opkg/status")
    }

    fn bus(&self) -> PathBuf {
        self.root.join("bus.sock")
    }

    fn run_with_broker_uid(
        &self,
        arguments: &[&str],
        broker_uid: Option<&str>,
    ) -> std::process::Output {
        let mut command = Command::new(binary());
        command
            .args(arguments)
            .env("ALBOX_INSTALL_DATA", self.data())
            .env("ALBOX_INSTALL_OPKG_STATUS", self.status())
            .env("ALBOX_INSTALL_BUS", self.bus());
        match broker_uid {
            Some(uid) => {
                command.env("ALBOX_INSTALL_BROKER_UID", uid);
            }
            None => {
                command.env_remove("ALBOX_INSTALL_BROKER_UID");
            }
        }
        command.output().unwrap()
    }

    fn run(&self, arguments: &[&str]) -> std::process::Output {
        let uid = unsafe { libc::geteuid() }.to_string();
        self.run_with_broker_uid(arguments, Some(&uid))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn hello_ipk(depends: &str) -> Vec<u8> {
    let manifest = b"name = \"Flutter Hello\"\nversion = \"0.1.0\"\ncommand = [\"/usr/bin/flutter-runner\", \"-b\", \"/opt/apps/flutter-hello-sgc\"]\n";
    let control =
        format!("Package: flutter-hello-sgc\nVersion: 0.1.0\nDepends: {depends}\n").into_bytes();
    let control_tar = tar_bytes(&[("control", &control)]);
    let data_file = b"#!/bin/sh\nexit 0\n";
    let data_tar = tar_bytes(&[
        ("opt/apps/flutter-hello-sgc/app.toml", manifest),
        ("opt/apps/flutter-hello-sgc/run.sh", data_file),
    ]);
    ar_bytes(&control_tar, &data_tar)
}

fn package_ipk(name: &str, version: &str, depends: &str) -> Vec<u8> {
    let manifest =
        format!("name = \"{name}\"\nversion = \"{version}\"\ncommand = [\"/bin/true\"]\n")
            .into_bytes();
    let control = format!("Package: {name}\nVersion: {version}\nDepends: {depends}\n").into_bytes();
    let control_tar = tar_bytes(&[("control", &control)]);
    let data_tar = tar_bytes(&[(
        format!("opt/apps/{name}/app.toml").as_str(),
        manifest.as_slice(),
    )]);
    ar_bytes(&control_tar, &data_tar)
}

#[test]
fn generic_app_install_uses_package_name_for_bundle_path() {
    let fixture = Fixture::new();
    let ipk = fixture.root.join("other-app_2.3.ipk");
    fs::write(&ipk, package_ipk("other-app", "2.3", "flutter-engine")).unwrap();
    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fixture.data().join("apps/other-app/app.toml").is_file());
    assert!(!fixture.data().join("apps/flutter-hello-sgc").exists());
    let info = fixture.run(&["info", "other-app"]);
    assert!(String::from_utf8_lossy(&info.stdout).contains("Version: 2.3"));
}

#[test]
fn dependency_from_user_database_is_accepted() {
    let fixture = Fixture::new();
    let base = fixture.root.join("base.ipk");
    fs::write(&base, package_ipk("base-user", "1", "")).unwrap();
    assert!(fixture
        .run(&["install", base.to_str().unwrap()])
        .status
        .success());
    let dependent = fixture.root.join("dependent.ipk");
    fs::write(&dependent, package_ipk("dependent", "1", "base-user")).unwrap();
    let output = fixture.run(&["install", dependent.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let refused = fixture.run(&["remove", "base-user"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("required by dependent"));
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    use std::io::Write;
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn gzip_members_install() {
    let fixture = Fixture::new();
    let manifest = b"name = \"Flutter Hello\"\nversion = \"0.1.0\"\ncommand = [\"/usr/bin/flutter-runner\", \"-b\", \"/opt/apps/flutter-hello-sgc\"]\n";
    let control = b"Package: flutter-hello-sgc\nVersion: 0.1.0\nDepends: flutter-engine\n";
    let archive_bytes = ar_bytes_named(
        &gzip(&tar_bytes(&[("control", control)])),
        &gzip(&tar_bytes(&[(
            "opt/apps/flutter-hello-sgc/app.toml",
            manifest,
        )])),
        b"control.tar.gz",
        b"data.tar.gz",
    );
    let ipk = fixture.root.join("gzip.ipk");
    fs::write(&ipk, archive_bytes).unwrap();
    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fixture
        .data()
        .join("apps/flutter-hello-sgc/app.toml")
        .is_file());
}

#[test]
fn install_lists_infos_and_removes() {
    let fixture = Fixture::new();
    let ipk = fixture.root.join("flutter-hello-sgc_0.1.0.ipk");
    fs::write(&ipk, hello_ipk("flutter-engine")).unwrap();
    let before = fs::read(fixture.status()).unwrap();

    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        before,
        fs::read(fixture.status()).unwrap(),
        "opkg status must remain untouched"
    );

    let app = fixture.data().join("apps/flutter-hello-sgc/app.toml");
    assert!(app.is_file());
    assert!(fixture.data().join("albox-install/status").is_file());
    assert!(fixture
        .data()
        .join("albox-install/info/flutter-hello-sgc.list")
        .is_file());

    let output = fixture.run(&["list"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("flutter-hello-sgc\t0.1.0"));
    let output = fixture.run(&["info", "flutter-hello-sgc"]);
    assert!(output.status.success());
    let info = String::from_utf8_lossy(&output.stdout);
    assert!(info.contains("Package: flutter-hello-sgc") && info.contains("file: app.toml"));

    let output = fixture.run(&["remove", "flutter-hello-sgc"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!fixture.data().join("apps/flutter-hello-sgc").exists());
    assert!(!fixture
        .data()
        .join("albox-install/info/flutter-hello-sgc.list")
        .exists());
    assert_eq!(before, fs::read(fixture.status()).unwrap());
}

#[test]
fn missing_dependency_is_refused_without_installing() {
    let fixture = Fixture::new();
    let ipk = fixture.root.join("flutter-hello-sgc_0.1.0.ipk");
    fs::write(&ipk, hello_ipk("missing-lib")).unwrap();
    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("dependency missing-missing-lib"));
    assert!(!fixture.data().join("apps/flutter-hello-sgc").exists());
    assert!(!fixture.data().join("albox-install/status").exists());
}

fn package_ipk_with_prefix(name: &str, version: &str, prefix: &str) -> Vec<u8> {
    let manifest =
        format!("name = \"{name}\"\nversion = \"{version}\"\ncommand = [\"/bin/true\"]\n")
            .into_bytes();
    let control = format!("Package: {name}\nVersion: {version}\nDepends: \n").into_bytes();
    let control_tar = tar_bytes(&[("control", &control)]);
    let data_tar = tar_bytes(&[(
        format!("{prefix}/apps/{name}/app.toml").as_str(),
        manifest.as_slice(),
    )]);
    ar_bytes(&control_tar, &data_tar)
}

fn package_ipk_with_binary(name: &str) -> Vec<u8> {
    let manifest =
        format!("name = \"{name}\"\nversion = \"1\"\ncommand = [\"/bin/true\"]\n").into_bytes();
    let control = format!("Package: {name}\nVersion: 1\nDepends: \n").into_bytes();
    let control_tar = tar_bytes(&[("control", &control)]);
    let mut binary = vec![0, 0x7f, b'E', b'L', b'F'];
    binary.resize(1024 * 1024 + 5, 0x5a);
    let data_tar = tar_bytes(&[
        (
            format!("usr/apps/{name}/app.toml").as_str(),
            manifest.as_slice(),
        ),
        (format!("usr/apps/{name}/data/libapp.so").as_str(), &binary),
    ]);
    ar_bytes(&control_tar, &data_tar)
}

#[test]
fn usr_prefix_app_install_uses_data_prefix() {
    let fixture = Fixture::new();
    let ipk = fixture.root.join("demo_1.ipk");
    fs::write(&ipk, package_ipk_with_prefix("demo", "1", "usr")).unwrap();
    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fixture.data().join("apps/demo/app.toml").is_file());
    assert!(!fixture.data().join("usr/apps/demo").exists());
    let list = fixture.run(&["list"]);
    assert!(String::from_utf8_lossy(&list.stdout).contains("demo\t1"));
    let info = fixture.run(&["info", "demo"]);
    assert!(String::from_utf8_lossy(&info.stdout).contains("file: app.toml"));
    let removed = fixture.run(&["remove", "demo"]);
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(!fixture.data().join("apps/demo").exists());
}

#[test]
fn nul_leading_binary_is_installed_byte_identical() {
    let fixture = Fixture::new();
    let ipk = fixture.root.join("binary-app_1.ipk");
    fs::write(&ipk, package_ipk_with_binary("binary-app")).unwrap();
    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let installed = fixture.data().join("apps/binary-app/data/libapp.so");
    let contents = fs::read(&installed).unwrap();
    let mut expected = vec![0, 0x7f, b'E', b'L', b'F'];
    expected.resize(1024 * 1024 + 5, 0x5a);
    assert_eq!(contents, expected);
    let digest = |data: &[u8]| -> String {
        let mut child = Command::new("sha256sum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(data).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    };
    assert_eq!(digest(&contents), digest(&expected));
}

fn symlink_ipk(name: &str) -> Vec<u8> {
    let manifest =
        format!("name = \"{name}\"\nversion = \"1\"\ncommand = [\"/bin/true\"]\n").into_bytes();
    let control = format!("Package: {name}\nVersion: 1\nDepends: \n").into_bytes();
    let control_tar = tar_bytes(&[("control", &control)]);
    let link_target = "../../../../usr/share/flutter/3.50.1/release/data/icudtl.dat";
    let mut builder = tar::Builder::new(Vec::new());
    let mut manifest_header = tar::Header::new_gnu();
    manifest_header.set_size(manifest.len() as u64);
    manifest_header.set_mode(0o644);
    manifest_header.set_cksum();
    builder
        .append_data(
            &mut manifest_header,
            format!("opt/apps/{name}/app.toml"),
            &manifest[..],
        )
        .unwrap();
    let mut link_header = tar::Header::new_gnu();
    link_header.set_size(0);
    link_header.set_mode(0o777);
    link_header.set_entry_type(tar::EntryType::Symlink);
    link_header
        .set_link_name(std::path::Path::new(link_target))
        .unwrap();
    link_header.set_cksum();
    builder
        .append_data(
            &mut link_header,
            format!("opt/apps/{name}/data/icudtl.dat"),
            &b""[..],
        )
        .unwrap();
    let data_tar = builder.into_inner().unwrap();
    ar_bytes(&control_tar, &data_tar)
}

#[test]
fn symlink_entries_use_header_link_target() {
    let fixture = Fixture::new();
    let ipk = fixture.root.join("symlink-app_1.ipk");
    fs::write(&ipk, symlink_ipk("symlink-app")).unwrap();
    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let installed = fixture.data().join("apps/symlink-app/data/icudtl.dat");
    assert_eq!(
        fs::read_link(&installed).unwrap().to_string_lossy(),
        "../../../../usr/share/flutter/3.50.1/release/data/icudtl.dat"
    );
    let staging = fixture.data().join("albox-install/staging");
    assert_eq!(fs::read_dir(staging).unwrap().count(), 0);
}

#[test]
fn staged_install_does_not_leave_staging_dirs() {
    let fixture = Fixture::new();
    let ipk = fixture.root.join("flutter-hello-sgc_0.1.0.ipk");
    fs::write(&ipk, hello_ipk("flutter-engine")).unwrap();
    assert!(fixture
        .run(&["install", ipk.to_str().unwrap()])
        .status
        .success());
    let staging = fixture.data().join("albox-install/staging");
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
}

fn launchable_ipk(name: &str, id: &str, command: &str) -> Vec<u8> {
    let manifest =
        format!("id = \"{id}\"\nname = \"App\"\nicon = \"icon.svg\"\ncommand = [\"{command}\"]\n");
    let control = format!("Package: {name}\nVersion: 1\n").into_bytes();
    let control_tar = tar_bytes(&[("control", &control)]);
    let data_tar = tar_bytes(&[
        (
            format!("opt/apps/{name}/app.toml").as_str(),
            manifest.as_bytes(),
        ),
        (format!("opt/apps/{name}/run").as_str(), b"\x7fELF"),
    ]);
    ar_bytes(&control_tar, &data_tar)
}

#[test]
fn only_the_executable_bit_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let ipk = fixture.root.join("app.ipk");
    let name = "org.example.demo";
    let command = "/opt/apps/org.example.demo/run";
    fs::write(&ipk, launchable_ipk(name, name, command)).unwrap();
    assert!(fixture
        .run(&["install", ipk.to_str().unwrap()])
        .status
        .success());
    let mode = |file: &str| {
        let path = fixture.data().join("apps").join(name).join(file);
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    };
    assert_eq!(mode("run"), 0o755);
    assert_eq!(mode("app.toml"), 0o644);
    assert_eq!(mode(""), 0o755);
}

#[test]
fn spawn_table_follows_installed_apps() {
    let fixture = Fixture::new();
    let install = |name: &str, bytes: Vec<u8>| {
        let ipk = fixture.root.join(format!("{name}.ipk"));
        fs::write(&ipk, bytes).unwrap();
        let output = fixture.run(&["install", ipk.to_str().unwrap()]);
        assert!(output.status.success(), "{output:?}");
    };
    let table = || fs::read_to_string(fixture.data().join("albox-install/spawn.table")).unwrap();
    let demo = "org.example.demo";
    let line = "org.example.demo\t/opt/apps/org.example.demo/run\n";

    install(
        demo,
        launchable_ipk(demo, demo, "/opt/apps/org.example.demo/run"),
    );
    assert_eq!(table(), line);
    // Installs, but the dispatcher could not start it.
    install("older-app", package_ipk("older-app", "1", ""));
    assert_eq!(table(), line);
    assert!(fixture.run(&["remove", demo]).status.success());
    assert_eq!(table(), "");
}

/// A zstd frame of raw blocks, with the content checksum at the end.
fn zstd(bytes: &[u8]) -> Vec<u8> {
    use std::hash::Hasher;
    let mut out = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa4];
    out.extend((bytes.len() as u32).to_le_bytes());
    let blocks: Vec<_> = bytes.chunks(64 * 1024).collect();
    for (i, block) in blocks.iter().enumerate() {
        let header = (block.len() as u32) << 3 | u32::from(i + 1 == blocks.len());
        out.extend(&header.to_le_bytes()[..3]);
        out.extend(*block);
    }
    let mut hash = twox_hash::XxHash64::with_seed(0);
    hash.write(bytes);
    out.extend((hash.finish() as u32).to_le_bytes());
    out
}

#[test]
fn damaged_zstd_member_is_refused() {
    let fixture = Fixture::new();
    let control = tar_bytes(&[("control", b"Package: demo\nVersion: 1\n")]);
    let data = tar_bytes(&[
        ("opt/apps/demo/app.toml", b"name = \"demo\"\n"),
        ("opt/apps/demo/run", &[7u8; 5000]),
    ]);
    let good = zstd(&data);
    let mut flipped = good.clone();
    // Inside the contents of `run`, so that the tar itself stays valid.
    let position = flipped.len() - 4000;
    flipped[position] ^= 1;
    let mut trailing = good.clone();
    trailing.push(0);

    let ipk = fixture.root.join("demo.ipk");
    let mut install = |member: &[u8]| {
        let bytes = ar_bytes_named(&zstd(&control), member, b"control.tar.zst", b"data.tar.zst");
        fs::write(&ipk, bytes).unwrap();
        fixture.run(&["install", ipk.to_str().unwrap()])
    };
    for bad in [&flipped, &trailing, &good[..good.len() - 2].to_vec()] {
        let output = install(bad);
        assert!(!output.status.success(), "{output:?}");
        assert!(!fixture.data().join("apps/demo").exists());
    }
    let output = install(&good);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn refused_and_interrupted_installs_leave_nothing_staged() {
    let fixture = Fixture::new();
    let staging = fixture.data().join("albox-install/staging");
    let ipk = fixture.root.join("demo.ipk");
    fs::write(&ipk, package_ipk("demo", "1", "")).unwrap();
    fs::create_dir_all(staging.join("1.2/apps/demo")).unwrap();
    let install = || fixture.run(&["install", ipk.to_str().unwrap()]);

    assert!(install().status.success());
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    let refused = install();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("already installed"));
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
}

/// Answers `ops` like the broker and the dispatcher do, one connection each.
/// Every request is recorded with whether the app's directory was there.
fn dispatcher(
    fixture: &Fixture,
    app: &str,
    answers: Vec<(&'static str, Result<serde_json::Value, &'static str>)>,
) -> std::thread::JoinHandle<Vec<bool>> {
    use albox_ipc::{recv_message, send_message, Deadline, Kind, Message, MAX_REPLY_LEN};
    use std::time::Duration;

    let listener = std::os::unix::net::UnixListener::bind(fixture.bus()).unwrap();
    let app = fixture.data().join("apps").join(app);
    std::thread::spawn(move || {
        let wait = || Deadline::after(Duration::from_secs(5));
        let mut present = Vec::new();
        for (op, answer) in answers {
            let (sock, _) = listener.accept().unwrap();
            let hello = recv_message(&sock, MAX_REPLY_LEN, wait()).unwrap().message;
            assert_eq!(
                (hello.op.as_str(), &hello.payload["id"]),
                ("hello", &"root".into())
            );
            let reply = Message::new(Kind::Reply, hello.id, "hello", serde_json::json!({}));
            send_message(&sock, reply, MAX_REPLY_LEN, None, wait()).unwrap();

            let request = recv_message(&sock, MAX_REPLY_LEN, wait()).unwrap().message;
            assert_eq!(request.op, op);
            present.push(app.exists());
            let (kind, payload) = match answer {
                Ok(payload) => (Kind::Reply, payload),
                Err(code) => (
                    Kind::Error,
                    serde_json::json!({"code": code, "message": code}),
                ),
            };
            let mut reply = Message::new(kind, request.id, op, payload);
            reply.from = request.to;
            send_message(&sock, reply, MAX_REPLY_LEN, None, wait()).unwrap();
        }
        present
    })
}

#[test]
fn running_app_is_closed_before_it_is_removed() {
    use serde_json::json;
    let fixture = Fixture::new();
    let demo = "org.example.demo";
    let ipk = fixture.root.join("demo.ipk");
    fs::write(&ipk, package_ipk(demo, "1", "")).unwrap();

    let server = dispatcher(&fixture, demo, vec![("reload", Ok(json!({})))]);
    let output = fixture.run(&["install", ipk.to_str().unwrap()]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.join().unwrap(), [true]);
    fs::remove_file(fixture.bus()).unwrap();

    // An app that cannot be closed stays installed.
    let running = json!({"running": [demo]});
    let server = dispatcher(
        &fixture,
        demo,
        vec![("snapshot", Ok(running.clone())), ("stop", Err("refused"))],
    );
    assert!(!fixture.run(&["remove", demo]).status.success());
    server.join().unwrap();
    assert!(fixture.data().join("apps").join(demo).exists());
    fs::remove_file(fixture.bus()).unwrap();

    let server = dispatcher(
        &fixture,
        demo,
        vec![
            ("snapshot", Ok(running)),
            ("stop", Ok(json!({"id": demo}))),
            ("reload", Ok(json!({}))),
        ],
    );
    let output = fixture.run(&["remove", demo]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(server.join().unwrap(), [true, true, false]);
}

#[test]
fn removal_works_without_a_dispatcher() {
    let fixture = Fixture::new();
    let demo = "org.example.demo";
    let ipk = fixture.root.join("demo.ipk");
    fs::write(&ipk, package_ipk(demo, "1", "")).unwrap();
    let install = || {
        assert!(fixture
            .run(&["install", ipk.to_str().unwrap()])
            .status
            .success())
    };

    install();
    // The broker runs, the dispatcher does not.
    let server = dispatcher(
        &fixture,
        demo,
        vec![
            ("snapshot", Err("target_unavailable")),
            ("reload", Err("target_unavailable")),
        ],
    );
    assert!(fixture.run(&["remove", demo]).status.success());
    server.join().unwrap();

    // Now the socket is there, but nobody listens.
    install();
    let output = fixture.run(&["remove", demo]);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn wrong_broker_uid_fails_closed() {
    let fixture = Fixture::new();
    let demo = "org.example.demo";
    let ipk = fixture.root.join("demo.ipk");
    fs::write(&ipk, package_ipk(demo, "1", "")).unwrap();
    assert!(fixture
        .run(&["install", ipk.to_str().unwrap()])
        .status
        .success());

    let _listener = std::os::unix::net::UnixListener::bind(fixture.bus()).unwrap();
    let wrong_uid = unsafe { libc::geteuid() }.wrapping_add(1).to_string();

    let output = fixture.run_with_broker_uid(&["remove", demo], Some(&wrong_uid));
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unexpected peer uid"),
        "unexpected stderr: {stderr}"
    );
    assert!(fixture.data().join("apps").join(demo).exists());

    let other = "org.example.other";
    let other_ipk = fixture.root.join("other.ipk");
    fs::write(&other_ipk, package_ipk(other, "1", "")).unwrap();
    let output =
        fixture.run_with_broker_uid(&["install", other_ipk.to_str().unwrap()], Some(&wrong_uid));
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unexpected peer uid"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn unset_broker_uid_env_fails_closed() {
    let fixture = Fixture::new();
    let demo = "org.example.demo";
    let ipk = fixture.root.join("demo.ipk");
    fs::write(&ipk, package_ipk(demo, "1", "")).unwrap();
    assert!(fixture
        .run(&["install", ipk.to_str().unwrap()])
        .status
        .success());

    let _listener = std::os::unix::net::UnixListener::bind(fixture.bus()).unwrap();

    let output = fixture.run_with_broker_uid(&["remove", demo], None);
    assert!(!output.status.success(), "{output:?}");
    assert!(fixture.data().join("apps").join(demo).exists());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("/etc/albox-ipc-broker/broker-uid")
            || stderr.contains("unexpected peer uid"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn invalid_broker_uid_env_is_refused() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::new();
    for val in ["", "abc", "+1", "-1", "4294967296"] {
        let output = fixture.run_with_broker_uid(&["list"], Some(val));
        assert!(!output.status.success(), "expected failure for {val:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("invalid ALBOX_INSTALL_BROKER_UID"),
            "unexpected stderr for {val:?}: {stderr}"
        );
    }

    let output = Command::new(binary())
        .args(["list"])
        .env("ALBOX_INSTALL_DATA", fixture.data())
        .env("ALBOX_INSTALL_OPKG_STATUS", fixture.status())
        .env("ALBOX_INSTALL_BUS", fixture.bus())
        .env("ALBOX_INSTALL_BROKER_UID", OsStr::from_bytes(b"\xff"))
        .output()
        .unwrap();
    assert!(!output.status.success(), "expected failure for non-UTF-8");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid ALBOX_INSTALL_BROKER_UID"),
        "unexpected stderr for non-UTF-8: {stderr}"
    );
}
