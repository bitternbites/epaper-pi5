//! Standalone single-vehicle remote upload hook trigger (`epaper-hook`).
//! Publishes an `s3Upload` request immediately regardless of online state.

use std::collections::BTreeSet;

use clap::Parser;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::{info, warn, Level};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

use epaper_status::error::{Error, Result};
use epaper_status::handle_shutdown_signal;
use epaper_status::screens::remote_upload::actor::{UPLOAD_ACCEPT_TIMEOUT, UPLOAD_STALL_TIMEOUT};
use epaper_status::screens::remote_upload::hook::default_log_dirs;
use epaper_status::screens::remote_upload::schema::{
    build_upload_payload, parse_inbound_message, topic_upload_req, InboundEvent, LogDir,
};
use epaper_status::screens::remote_upload::sigv4::{sign_iot_wss_url, AwsCredentials};
use epaper_status::screens::remote_upload::transport::{AwsIotWsSession, IncomingPublish};
use epaper_status::vehicle::{SerialNumber, Vincode};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Parser)]
#[command(
    name = "epaper-hook",
    about = "Trigger a single-vehicle FDC-IoV s3Upload hook immediately"
)]
struct Args {
    #[arg(long, env = "AWS_IOT_ENDPOINT")]
    aws_endpoint: String,
    #[arg(long, env = "AWS_REGION", default_value = "ap-northeast-1")]
    aws_region: String,
    #[arg(long)]
    aws_mqtt_client: Option<String>,
    #[arg(long)]
    sn: SerialNumber,
    #[arg(long)]
    vin: Vincode,
    #[arg(long, value_parser = parse_rfc3339)]
    since: OffsetDateTime,
    #[arg(long, value_parser = parse_rfc3339)]
    until: OffsetDateTime,
    #[arg(long = "dir", value_enum)]
    dirs: Vec<LogDir>,
}

fn parse_rfc3339(s: &str) -> std::result::Result<OffsetDateTime, String> {
    OffsetDateTime::parse(s, &Rfc3339).map_err(|e| format!("invalid RFC3339 timestamp: {e}"))
}

#[tokio::main]
async fn main() {
    let args = Args::parse();

    let env_filter = EnvFilter::builder()
        .with_default_directive(Level::DEBUG.into())
        .from_env_lossy();
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    info!("Enter epaper-hook: Version {VERSION}");
    info!("Load {args:?}");

    run(args).await.expect("epaper-hook must complete upload");
}

async fn run(cli: Args) -> Result<()> {
    if cli.since >= cli.until {
        return Err(Error::UploadFailed(
            "--since must be earlier than --until".into(),
        ));
    }
    let creds = AwsCredentials::from_env().ok_or_else(|| {
        Error::AuthFailed("AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY missing".into())
    })?;
    let dirs: BTreeSet<LogDir> = if cli.dirs.is_empty() {
        default_log_dirs()
    } else {
        cli.dirs.into_iter().collect()
    };
    let aws_mqtt_client = cli
        .aws_mqtt_client
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("epaper-hook-{}", &Uuid::new_v4().simple().to_string()[..8]));

    let url = sign_iot_wss_url(
        &cli.aws_endpoint,
        &cli.aws_region,
        &creds,
        OffsetDateTime::now_utc(),
    );
    let (incoming_tx, mut incoming_rx) = mpsc::channel::<IncomingPublish>(64);
    info!("Connecting to AWS IoT endpoint {}", cli.aws_endpoint);
    let (mut session, mut poller) =
        AwsIotWsSession::connect(url, aws_mqtt_client, incoming_tx).await?;

    let filter = format!("{}/iov/remote-upload/vres/#", cli.sn);
    session.subscribe_batch(vec![filter], &mut poller).await?;
    let publisher = session.into_publisher();

    let request_id = Uuid::new_v4().to_string();
    let payload = build_upload_payload(
        cli.sn,
        cli.vin,
        &request_id,
        cli.since,
        cli.until,
        &dirs,
        OffsetDateTime::now_utc(),
    );
    publisher
        .publish_qos1(topic_upload_req(cli.sn), payload.into_bytes())
        .await?;
    info!(
        "Published upload hook for {} (vin={}, request_id={request_id})",
        cli.sn, cli.vin
    );

    let mut accepted = false;
    let mut deadline = Instant::now() + UPLOAD_ACCEPT_TIMEOUT;
    let shutdown = handle_shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            _ = &mut shutdown => {
                info!("Shutdown signal received, stopping");
                return Ok(());
            }
            res = poller.wait() => return res,
            _ = tokio::time::sleep_until(deadline) => {
                let kind = if accepted { "stall" } else { "accept" };
                return Err(Error::UploadFailed(format!(
                    "upload {kind} timeout for {} (request_id={request_id})",
                    cli.sn
                )));
            }
            Some(msg) = incoming_rx.recv() => {
                let Some(event) = parse_inbound_message(&msg.topic, &msg.payload) else {
                    continue;
                };
                match event {
                    InboundEvent::UploadProgress { sn, request_id: req }
                        if sn == cli.sn && req == request_id =>
                    {
                        accepted = true;
                        deadline = Instant::now() + UPLOAD_STALL_TIMEOUT;
                        info!("Upload in progress for {sn} (topic={})", msg.topic);
                    }
                    InboundEvent::UploadCompleted { sn, request_id: req }
                        if sn == cli.sn && req == request_id =>
                    {
                        info!("Upload completed for {sn} (request_id={request_id})");
                        return Ok(());
                    }
                    InboundEvent::UploadIncomplete {
                        sn,
                        request_id: req,
                        accepted: is_accepted,
                        reason,
                    } if sn == cli.sn && req == request_id => {
                        if is_accepted {
                            accepted = true;
                            deadline = Instant::now() + UPLOAD_STALL_TIMEOUT;
                            warn!("Upload reported {reason} for {sn}, ignored");
                        } else {
                            return Err(Error::UploadFailed(format!(
                                "upload incomplete for {sn}: {reason}"
                            )));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
