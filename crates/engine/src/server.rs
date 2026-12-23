//! The Unix-socket RPC server: one JSON request per connection.

use std::sync::Arc;

use pinch_client::socket_path;
use pinch_proto::{NotificationStatus, PROTOCOL_VERSION, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::UpdateService;
use crate::engine::Engine;

pub fn bind() -> anyhow::Result<UnixListener> {
    let path = socket_path();
    if path.exists() {
        // A live engine would have answered before we got here (see main), so
        // whatever is left is a stale socket from a crash.
        let _ = std::fs::remove_file(&path);
    }
    Ok(UnixListener::bind(path)?)
}

type NotificationReader = Arc<dyn Fn() -> NotificationStatus + Send + Sync>;

pub async fn serve(
    listener: UnixListener,
    engine: Arc<Engine>,
    notifications: NotificationReader,
    updates: Arc<UpdateService>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let engine = Arc::clone(&engine);
        let notifications = Arc::clone(&notifications);
        let updates = Arc::clone(&updates);
        tokio::spawn(async move {
            let _ = handle(stream, engine, notifications, updates).await;
        });
    }
}

async fn handle(
    stream: UnixStream,
    engine: Arc<Engine>,
    notifications: NotificationReader,
    updates: Arc<UpdateService>,
) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await?;

    let request = serde_json::from_str::<Request>(&line);
    let quitting = matches!(request, Ok(Request::Shutdown));
    let response = match request {
        // Engine calls can block (restart waits for the old process to die).
        Ok(request) => tokio::task::spawn_blocking(move || {
            dispatch(&engine, request, &*notifications, &updates)
        })
        .await
        .unwrap_or_else(|e| Response::Error {
            message: format!("internal error: {e}"),
        }),
        Err(e) => Response::Error {
            message: format!("bad request: {e}"),
        },
    };

    let mut out = serde_json::to_vec(&response).unwrap_or_default();
    out.push(b'\n');
    let sent = write.write_all(&out).await;
    if quitting {
        // Even if the client left without its reply; managed processes live on.
        std::process::exit(0);
    }
    sent?;
    write.shutdown().await
}

fn dispatch(
    engine: &Arc<Engine>,
    request: Request,
    notifications: &dyn Fn() -> NotificationStatus,
    updates: &UpdateService,
) -> Response {
    let result: anyhow::Result<Response> = (|| {
        Ok(match request {
            Request::Hello { .. } => Response::Hello {
                version: PROTOCOL_VERSION,
            },
            Request::Ensure(spawn) => {
                let (process, already_running) = engine.ensure(spawn)?;
                Response::Ensured {
                    process,
                    already_running,
                }
            }
            Request::Run(spawn) => Response::Process {
                process: engine.run(spawn)?,
            },
            Request::Snapshot => {
                let snapshot = engine.snapshot();
                Response::Snapshot {
                    processes: snapshot.processes,
                    decisions: snapshot.decisions,
                    system: snapshot.system,
                    notifications: notifications(),
                    updates: (updates.status)(),
                    apps: snapshot.apps,
                    job_runs: snapshot.job_runs,
                    settings: snapshot.settings,
                    workloads: snapshot.workloads,
                    strain: snapshot.strain,
                    stopped_workloads: snapshot.stopped_workloads,
                    disk: engine.disk().report().summary(),
                }
            }
            Request::Disk { refresh } => {
                if refresh {
                    engine.disk().refresh();
                }
                let mut report = engine.disk().report();
                report.scanning |= refresh;
                Response::Disk { report }
            }
            Request::DeleteLeftovers { ids } => Response::LeftoversDeleted {
                results: engine.disk().delete(&ids),
            },
            Request::CheckForUpdates => {
                (updates.check)()?;
                Response::Ok
            }
            Request::SetAutomaticUpdateChecks { enabled } => {
                (updates.set_automatic_checks)(enabled)?;
                Response::Ok
            }
            Request::SetSettings { settings } => {
                engine.set_settings(settings)?;
                Response::Ok
            }
            Request::Stop { name } => Response::Process {
                process: engine.stop(&name)?,
            },
            Request::StopDiscovered { process } => Response::Process {
                process: engine.stop_discovered(&process)?,
            },
            Request::TerminateApp { pid, started_at_s } => {
                engine.terminate_app(pid, started_at_s)?;
                Response::Ok
            }
            Request::StopWorkload { id } => {
                engine.stop_workload(&id)?;
                Response::Ok
            }
            Request::Recognize { process } => {
                engine.recognize(&process)?;
                Response::Ok
            }
            Request::Unrecognize { process } => {
                engine.unrecognize(&process)?;
                Response::Ok
            }
            Request::Clear { name } => {
                engine.clear(&name)?;
                Response::Ok
            }
            Request::Restart { name } => Response::Process {
                process: engine.restart(&name)?,
            },
            Request::Logs { name, tail } => Response::Logs {
                text: engine.logs(&name, tail.unwrap_or(200))?,
            },
            Request::Answer { decision, answer } => {
                engine.tick();
                engine.answer(&decision, answer)?;
                Response::Ok
            }
            Request::Shutdown => {
                // Before the reply: an engine started right after it must not
                // find this one still answering and leave. `handle` then exits.
                let _ = std::fs::remove_file(socket_path());
                Response::Ok
            }
        })
    })();
    result.unwrap_or_else(|e| Response::Error {
        message: format!("{e:#}"),
    })
}
