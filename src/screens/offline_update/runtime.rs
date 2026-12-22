//! Event-driven runtime for `offline-update`: systemd D-Bus, Netlink link/ARP, and inotify.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use tokio::sync::{mpsc, watch};
use tracing::{error, info, warn};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

use crate::display::Display;
use crate::epd::Render;
use crate::frame::Frame;
use crate::handle_shutdown_signal;
use crate::screens::offline_update::{
    netlink, update, view, Model, Msg, ServiceState, UpdateReport,
};

const SYSTEMD_DEST: &str = "org.freedesktop.systemd1";
const DBUS_RETRY_COOLDOWN: Duration = Duration::from_secs(5);
const REPORT_WATCH_RETRY_COOLDOWN: Duration = Duration::from_secs(5);

pub struct RuntimeBuilder<R: Render> {
    pub display: Display<R>,
    pub target_ip: Ipv4Addr,
    pub ota_report: PathBuf,
    pub iface: String,
}

impl<R: Render> RuntimeBuilder<R> {
    pub fn build(self) -> Runtime<R> {
        Runtime {
            display: self.display,
            target_ip: self.target_ip,
            ota_report: self.ota_report,
            iface: self.iface,
        }
    }
}

pub struct Runtime<R: Render> {
    display: Display<R>,
    target_ip: Ipv4Addr,
    ota_report: PathBuf,
    iface: String,
}

impl<R: Render> Runtime<R> {
    pub async fn run(self) {
        let (frame_tx, frame_rx) = watch::channel(Frame::empty());
        let (msg_tx, msg_rx) = mpsc::channel::<Msg>(64);
        let (handle_netlink_connection, handle_netlink_events) =
            netlink::open(self.iface, self.target_ip, msg_tx.clone());
        let handle_dbus_events = handle_dbus_events(msg_tx.clone());
        let handle_report_events = handle_report_events(self.ota_report, msg_tx);
        let handle_model_updates = handle_model_updates(msg_rx, frame_tx);
        let handle_display_loop = self.display.handle_display_loop(frame_rx);
        let handle_shutdown_signal = handle_shutdown_signal();

        tokio::select! {
            _ = handle_shutdown_signal => info!("Shutdown signal received, stopping"),
            _ = handle_display_loop => error!("Task handles display loop has ended"),
            _ = handle_dbus_events => error!("Task handles D-Bus events has ended"),
            _ = handle_netlink_connection => error!("Task handles Netlink connection has ended"),
            _ = handle_netlink_events => error!("Task handles Netlink events has ended"),
            _ = handle_report_events => error!("Task handles update report events has ended"),
            _ = handle_model_updates => error!("Task handles offline-update model updates has ended"),
        }
        self.display.clear_and_sleep().await;
    }
}

async fn handle_model_updates(mut msg_rx: mpsc::Receiver<Msg>, frame_tx: watch::Sender<Frame>) {
    let mut model = Model::default();
    let _ = frame_tx.send(view(&model));

    while let Some(msg) = msg_rx.recv().await {
        model = update(model, msg);
        let _ = frame_tx.send(view(&model));
    }
}

async fn handle_dbus_events(tx: mpsc::Sender<Msg>) {
    loop {
        if let Err(error) = try_dbus_watcher(&tx).await {
            warn!("Failed to watch offline-update systemd unit due to {error}, retrying");
        }
        tokio::time::sleep(DBUS_RETRY_COOLDOWN).await;
    }
}

async fn try_dbus_watcher(tx: &mpsc::Sender<Msg>) -> zbus::Result<()> {
    let conn = Connection::system().await?;
    let manager = Proxy::new(
        &conn,
        SYSTEMD_DEST,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .await?;
    manager.call_method("Subscribe", &()).await?;
    let unit_path: OwnedObjectPath = manager
        .call_method("LoadUnit", &("offline-update.service",))
        .await?
        .body()
        .deserialize()?;
    let unit = Proxy::new(
        &conn,
        SYSTEMD_DEST,
        unit_path,
        "org.freedesktop.systemd1.Unit",
    )
    .await?;

    let mut changes = unit.receive_property_changed::<String>("ActiveState").await;
    if let Ok(state) = unit.get_property::<String>("ActiveState").await {
        let _ = tx
            .send(Msg::ServiceChanged(ServiceState::from_systemd(&state)))
            .await;
    }

    while let Some(change) = changes.next().await {
        if let Ok(state) = change.get().await {
            let _ = tx
                .send(Msg::ServiceChanged(ServiceState::from_systemd(&state)))
                .await;
        }
    }
    warn!("Systemd property stream ended unexpectedly, retrying");
    Ok(())
}

async fn handle_report_events(report_path: PathBuf, tx: mpsc::Sender<Msg>) {
    let Some(file_name) = report_path.file_name() else {
        error!("Report path must have a file name");
        std::future::pending::<()>().await;
        return;
    };
    let parent = report_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    read_and_emit_report(&report_path, &tx).await;
    let (ev_tx, mut ev_rx) = mpsc::channel::<Event>(32);
    let _watcher = loop {
        let tx_clone = ev_tx.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(event) => {
                let _ = tx_clone.blocking_send(event);
            }
            Err(error) => warn!("Report directory watcher error due to {error}, ignored"),
        })
        .and_then(|mut w| {
            w.watch(parent, RecursiveMode::NonRecursive)?;
            Ok(w)
        });
        match watcher {
            Ok(w) => break w,
            Err(error) => {
                warn!("Failed to watch report directory due to {error}, retrying");
                tokio::time::sleep(REPORT_WATCH_RETRY_COOLDOWN).await;
            }
        }
    };
    read_and_emit_report(&report_path, &tx).await;
    while let Some(event) = ev_rx.recv().await {
        if !event.paths.iter().any(|p| p.file_name() == Some(file_name)) {
            continue;
        }
        match event.kind {
            EventKind::Remove(_) => {
                info!("Update report removed, clearing display");
                let _ = tx.send(Msg::ReportCleared).await;
            }
            EventKind::Create(_)
            | EventKind::Modify(_)
            | EventKind::Access(AccessKind::Close(AccessMode::Write)) => {
                read_and_emit_report(&report_path, &tx).await;
            }
            _ => {}
        }
    }
}

async fn read_and_emit_report(path: &Path, tx: &mpsc::Sender<Msg>) {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => match toml::from_str::<UpdateReport>(&content) {
            Ok(report) if report.version == 0 => {
                let _ = tx.send(Msg::ReportUpdated(report)).await;
            }
            Ok(report) => {
                warn!(
                    "Unsupported update report version {} (expected 0), skipped",
                    report.version
                );
            }
            Err(error) => warn!("Failed to parse update report due to {error}, skipped"),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let _ = tx.send(Msg::ReportCleared).await;
        }
        Err(error) => error!("Failed to read update report due to {error}"),
    }
}
