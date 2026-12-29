//! Requests to the dispatcher, which starts and stops the apps and gives the
//! launcher its list. Without a running dispatcher there is nothing to ask.

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use albox_ipc::broker::{read_broker_uid, BROKER_UID_FILE, DISPATCHER_ID, ROOT_ID};
use albox_ipc::{BusClient, Error};
use serde_json::{json, Value};

const CONNECT_WAIT: Duration = Duration::from_secs(1);
/// Longer than the dispatcher waits for an app to start or stop.
const REPLY_WAIT: Duration = Duration::from_secs(35);

fn request_with_uid_file(
    socket: &Path,
    expected_uid: Option<u32>,
    uid_file: &Path,
    uid_owner: u32,
    op: &str,
    payload: Value,
) -> Result<Option<Value>, Error> {
    let offline = |error: &Error| match error {
        Error::Io(e) => matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused),
        Error::Remote { code, .. } => code == "target_unavailable",
        _ => false,
    };
    if !socket.exists() {
        return Ok(None);
    }
    let expected_uid = match expected_uid {
        Some(uid) => uid,
        None => read_broker_uid(uid_file, uid_owner).map_err(|e| {
            let msg = e.to_string();
            let path = uid_file.display().to_string();
            if msg.contains(&path) {
                Error::Io(e)
            } else {
                Error::Io(std::io::Error::new(e.kind(), format!("{path}: {e}")))
            }
        })?,
    };
    let reply = BusClient::connect(socket, ROOT_ID, CONNECT_WAIT, expected_uid)
        .and_then(|mut bus| bus.request(DISPATCHER_ID, op, payload, REPLY_WAIT));
    match reply {
        Ok(reply) => Ok(Some(reply.payload)),
        Err(error) if offline(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The reply of the dispatcher, or `None` if it does not run.
fn request(
    socket: &Path,
    expected_uid: Option<u32>,
    op: &str,
    payload: Value,
) -> Result<Option<Value>, Error> {
    request_with_uid_file(
        socket,
        expected_uid,
        Path::new(BROKER_UID_FILE),
        0,
        op,
        payload,
    )
}

/// Close the app if it runs, and wait until it is gone.
pub fn stop_app(socket: &Path, expected_uid: Option<u32>, name: &str) -> Result<(), String> {
    let failed = |error: Error| format!("cannot close {name}: {error}");
    let Some(state) = request(socket, expected_uid, "snapshot", json!({})).map_err(failed)? else {
        return Ok(());
    };
    let running = state["running"]
        .as_array()
        .is_some_and(|running| running.iter().any(|id| id == name));
    if running {
        request(socket, expected_uid, "stop", json!({ "id": name })).map_err(failed)?;
        println!("closed {name}");
    }
    Ok(())
}

/// Let the launcher show the apps that are installed now. The install or the
/// removal is already done, so a failure is only reported.
pub fn apps_changed(socket: &Path, expected_uid: Option<u32>) {
    if let Err(error) = request(socket, expected_uid, "reload", json!({})) {
        eprintln!("albox-install: the launcher was not told about the change: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::net::UnixListener;

    #[test]
    fn missing_broker_uid_file_fails_closed() {
        let dir = std::env::temp_dir().join(format!(
            "albox-install-bus-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("bus.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        let missing = dir.join("missing-broker-uid");

        let result = request_with_uid_file(&sock, None, &missing, 0, "snapshot", json!({}));
        let _ = fs::remove_dir_all(&dir);

        match result {
            Err(Error::Io(e)) => {
                assert_eq!(e.kind(), ErrorKind::NotFound);
                assert!(
                    e.to_string().contains(&missing.display().to_string()),
                    "unexpected error message: {e}"
                );
            }
            other => panic!("expected Error::Io(NotFound), got {other:?}"),
        }
    }

    #[test]
    fn wrong_owner_broker_uid_file_keeps_path_once() {
        let dir = std::env::temp_dir().join(format!(
            "albox-install-bus-owner-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("bus.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        let uid_file = dir.join("broker-uid");
        fs::write(&uid_file, "42\n").unwrap();
        let wrong_owner = unsafe { libc::geteuid() }.wrapping_add(1);

        let result =
            request_with_uid_file(&sock, None, &uid_file, wrong_owner, "snapshot", json!({}));
        let _ = fs::remove_dir_all(&dir);

        match result {
            Err(Error::Io(e)) => {
                assert_eq!(e.kind(), ErrorKind::InvalidData);
                let msg = e.to_string();
                let path = uid_file.display().to_string();
                assert_eq!(
                    msg.matches(&path).count(),
                    1,
                    "expected path once in error message: {msg}"
                );
            }
            other => panic!("expected Error::Io(InvalidData), got {other:?}"),
        }
    }
}
