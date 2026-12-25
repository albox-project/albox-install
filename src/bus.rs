//! Requests to the dispatcher, which starts and stops the apps and gives the
//! launcher its list. Without a running dispatcher there is nothing to ask.

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use albox_ipc::broker::{DISPATCHER_ID, ROOT_ID};
use albox_ipc::{BusClient, Error};
use serde_json::{json, Value};

const CONNECT_WAIT: Duration = Duration::from_secs(1);
/// Longer than the dispatcher waits for an app to start or stop.
const REPLY_WAIT: Duration = Duration::from_secs(35);

/// The reply of the dispatcher, or `None` if it does not run.
fn request(socket: &Path, op: &str, payload: Value) -> Result<Option<Value>, Error> {
    let offline = |error: &Error| match error {
        Error::Io(e) => matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused),
        Error::Remote { code, .. } => code == "target_unavailable",
        _ => false,
    };
    if !socket.exists() {
        return Ok(None);
    }
    let reply = BusClient::connect(socket, ROOT_ID, CONNECT_WAIT)
        .and_then(|mut bus| bus.request(DISPATCHER_ID, op, payload, REPLY_WAIT));
    match reply {
        Ok(reply) => Ok(Some(reply.payload)),
        Err(error) if offline(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Close the app if it runs, and wait until it is gone.
pub fn stop_app(socket: &Path, name: &str) -> Result<(), String> {
    let failed = |error: Error| format!("cannot close {name}: {error}");
    let Some(state) = request(socket, "snapshot", json!({})).map_err(failed)? else {
        return Ok(());
    };
    let running = state["running"]
        .as_array()
        .is_some_and(|running| running.iter().any(|id| id == name));
    if running {
        request(socket, "stop", json!({ "id": name })).map_err(failed)?;
        println!("closed {name}");
    }
    Ok(())
}

/// Let the launcher show the apps that are installed now. The install or the
/// removal is already done, so a failure is only reported.
pub fn apps_changed(socket: &Path) {
    if let Err(error) = request(socket, "reload", json!({})) {
        eprintln!("albox-install: the launcher was not told about the change: {error}");
    }
}
