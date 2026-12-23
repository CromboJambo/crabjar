//! Swarm E2E: conductor `swarm_finish` over a real unix-socket transport to a
//! mock riod daemon (SWARM-BOARD-SPEC §6.3, in-process validation).
//!
//! The mock speaks the same JSON-RPC contract as the riod daemon
//! (`resources.list` / `resources.release`, `{success, data}` envelope) and
//! records every release so the test can assert the conductor released
//! exactly the run-tagged allocations — not someone else's.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use riod_client::RiodClient;
use serde_json::json;
use tempfile::tempdir;

use crabjar_conductor::state_store::{BoardRole, StateStore};
use crabjar_conductor::swarm_lifecycle::swarm_finish;

/// One mock allocation as the daemon's `resources.list` would return it.
fn alloc_json(id: &str, purpose: &str, client_id: &str) -> serde_json::Value {
    json!({
        "id": id,
        "client_id": client_id,
        "purpose": purpose,
        "gpus": [0],
        "cpu_percent": 25.0,
        "ram_mb": 4096,
        "granted_at": "2026-12-23T00:00:00Z",
        "expires_at": "2026-12-24T00:00:00Z",
        "last_heartbeat": "2026-12-23T00:00:00Z",
        "cgroup_path": null,
    })
}

/// Start a mock riod daemon on `socket_path`. Serves the run's allocations
/// (two tagged `swarm:<run_id>`, one unrelated) and records every release.
fn start_mock_daemon(
    socket_path: &Path,
    run_id: String,
    releases: Arc<Mutex<Vec<String>>>,
) -> thread::JoinHandle<()> {
    let socket_path = socket_path.to_path_buf();
    thread::spawn(move || {
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).expect("bind mock riod socket");

        // Run-tagged slots are owned by their (distinct) workers; the unrelated
        // one by a manual client. conductor must release each as its recorded
        // owner — real riod rejects a release whose client_id != allocation's.
        let allocations = vec![
            alloc_json("alloc-swarm-a", &format!("swarm:{run_id}"), "worker-alpha"),
            alloc_json("alloc-other", "manual-job", "manual-client"),
            alloc_json("alloc-swarm-b", &format!("swarm:{run_id}"), "worker-beta"),
        ];

        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            // Read timeout: the client keeps its write side open until it has
            // the response, so EOF never arrives first — the timeout ends the
            // request read (same pattern as riod-client's own mock daemon).
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(100)));
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => buffer.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
            }

            let request: serde_json::Value = serde_json::from_slice(&buffer).unwrap_or_default();
            let method = request["method"].as_str().unwrap_or("");

            let response = match method {
                "resources.list" => json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "success": true,
                        "data": {
                            "allocations": allocations.clone(),
                            "count": allocations.len(),
                        },
                    },
                }),
                "resources.release" => {
                    let id = request["params"]["allocation_id"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let presented = request["params"]["client_id"].as_str().unwrap_or("");
                    // Enforce riod's ownership rule: only the owner may release.
                    let owner = allocations
                        .iter()
                        .find(|a| a["id"].as_str() == Some(id.as_str()))
                        .and_then(|a| a["client_id"].as_str());
                    match owner {
                        Some(owner) if owner == presented => {
                            releases.lock().unwrap().push(id.clone());
                            json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "result": {
                                    "success": true,
                                    "data": {
                                        "released": id,
                                        "client_id": presented,
                                        "gpus_freed": [0],
                                    },
                                },
                            })
                        }
                        Some(owner) => json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "error": {
                                "code": -32000,
                                "message": format!(
                                    "NotAllocationOwner: presented '{presented}', owner '{owner}'"
                                ),
                            },
                        }),
                        None => json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "error": {
                                "code": -32000,
                                "message": format!("AllocationNotFound: {id}"),
                            },
                        }),
                    }
                }
                _ => json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": { "success": true, "data": {} },
                }),
            };
            // Newline-terminated: the client reads one line per request.
            let _ = stream.write_all(response.to_string().as_bytes());
            let _ = stream.write_all(b"\n");
        }
    })
}

/// Spec §6.3: verifier sign-off → `swarm_finish` discovers the run's riod
/// allocations over a real socket, releases exactly those, and records the
/// close on the board.
#[test]
fn swarm_finish_releases_run_allocations_over_socket() {
    let dir = tempdir().unwrap();
    let store = StateStore::open(dir.path().join("conductor.db")).unwrap();
    let goal = store.create_goal("e2e swarm run".to_string()).unwrap();

    let releases: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let socket_path = dir.path().join("riod.sock");
    let _daemon = start_mock_daemon(&socket_path, goal.id.clone(), Arc::clone(&releases));
    // Give the listener a moment to bind.
    thread::sleep(std::time::Duration::from_millis(100));

    let client = RiodClient::connect(&socket_path).unwrap();

    // Verifier signs off on the board.
    let signoff = store
        .post_message(
            &goal.id,
            BoardRole::Verifier,
            "verifier-1",
            "approved",
            None,
        )
        .unwrap();
    store.mark_signed_off(&signoff.id).unwrap();

    let report = swarm_finish(&store, &goal.id, Some(&client)).unwrap();

    assert!(report.signed_off);
    // Exactly the two run-tagged allocations — the unrelated one untouched.
    assert_eq!(
        report.released,
        vec!["alloc-swarm-a".to_string(), "alloc-swarm-b".to_string()]
    );
    assert!(report.release_errors.is_empty());
    assert!(report.terminal_message_id.is_some());

    // The daemon saw exactly those releases (server-side confirmation).
    let recorded = releases.lock().unwrap();
    assert_eq!(
        *recorded,
        vec!["alloc-swarm-a".to_string(), "alloc-swarm-b".to_string()]
    );
    drop(recorded);

    // Board persisted the run: sign-off + terminal close record.
    let msgs = store.all_messages(&goal.id).unwrap();
    assert_eq!(msgs.len(), 2);
    assert!(msgs.last().unwrap().message.contains("swarm_finish"));
}

/// Fail-open (spec §4.4): an unreachable riod must not block the run close —
/// the finish still posts its terminal record and reports no releases.
#[test]
fn swarm_finish_fails_open_when_riod_unreachable() {
    let dir = tempdir().unwrap();
    let store = StateStore::open(dir.path().join("conductor.db")).unwrap();
    let goal = store.create_goal("fail-open run".to_string()).unwrap();

    // Client constructed against a socket that does not exist.
    let client = RiodClient::connect(dir.path().join("no-such-riod.sock")).unwrap();

    let signoff = store
        .post_message(
            &goal.id,
            BoardRole::Verifier,
            "verifier-1",
            "approved",
            None,
        )
        .unwrap();
    store.mark_signed_off(&signoff.id).unwrap();

    let report = swarm_finish(&store, &goal.id, Some(&client)).unwrap();

    assert!(report.signed_off);
    assert!(report.released.is_empty());
    assert!(report.release_errors.is_empty()); // list failure is a warn, not an error row
    assert!(report.terminal_message_id.is_some());

    let msgs = store.all_messages(&goal.id).unwrap();
    assert_eq!(msgs.len(), 2);
}
