//! Binary entry point for `epaper`.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tracing::{info, Level};
use tracing_subscriber::EnvFilter;

use epaper_status::display::Display;
use epaper_status::error::Result;
use epaper_status::frame::Rotation;
use epaper_status::screens::remote_upload::hook::load_hooks;
use epaper_status::screens::remote_upload::roster::Roster;
use epaper_status::screens::remote_upload::sigv4::AwsCredentials;
use epaper_status::screens::{offline_update, remote_upload};
use epaper_status::vehicle::SerialNumber;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Parser)]
#[command(name = "epaper", about = "Raspberry Pi 5 e-paper status display")]
struct Args {
    #[arg(long, value_enum, default_value_t = Rotation::Deg90, global = true)]
    rotate: Rotation,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    OfflineUpdate(OfflineUpdateArgs),
    RemoteUpload(RemoteUploadArgs),
}

#[derive(Debug, clap::Args)]
struct OfflineUpdateArgs {
    #[arg(long, default_value = "192.168.225.1")]
    target_ip: Ipv4Addr,
    #[arg(long, default_value = "/massdata/ota/update-report-pending.toml.tmp")]
    ota_report: PathBuf,
    #[arg(long, default_value = "eth0")]
    iface: String,
}

#[derive(Debug, clap::Args)]
struct RemoteUploadArgs {
    #[arg(long, default_value = "data.iot.cloud.foxtronev.com")]
    aws_endpoint: String,
    #[arg(long, default_value = "ap-northeast-1")]
    aws_region: String,
    #[arg(long, default_value = "infra-ops-rcs-user-Reginald.ck.hung")]
    aws_mqtt_client: String,
    #[arg(long = "vehicle", required = true)]
    vehicles: Vec<SerialNumber>,
    #[arg(long)]
    hooks: Option<PathBuf>,
    #[arg(long, default_value = "roster.toml")]
    roster: PathBuf,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();

    let env_filter = EnvFilter::builder()
        .with_default_directive(Level::DEBUG.into())
        .from_env_lossy();
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    info!("Enter Epaper: Version {VERSION}");
    info!("Load {args:?}");

    let result = match args.command {
        Command::OfflineUpdate(cmd) => run_offline_update(args.rotate, cmd).await,
        Command::RemoteUpload(cmd) => run_remote_upload(args.rotate, cmd).await,
    };
    result.expect("epaper must run without error");
}

async fn run_offline_update(rotate: Rotation, args: OfflineUpdateArgs) -> Result<()> {
    let display = Display::open(rotate)?;
    let builder = offline_update::runtime::RuntimeBuilder {
        display,
        target_ip: args.target_ip,
        ota_report: args.ota_report,
        iface: args.iface,
    };
    let runtime = builder.build();
    runtime.run().await;
    Ok(())
}

async fn run_remote_upload(rotate: Rotation, args: RemoteUploadArgs) -> Result<()> {
    let hooks = match &args.hooks {
        Some(path) => load_hooks(path, &args.vehicles)?.uploads,
        None => Vec::new(),
    };
    let roster = Roster::try_load(&args.roster)?;
    let display = Display::open(rotate)?;
    let builder = remote_upload::runtime::RuntimeBuilder {
        display,
        aws_endpoint: args.aws_endpoint,
        aws_mqtt_client: args.aws_mqtt_client,
        aws_region: args.aws_region,
        aws_creds: AwsCredentials::from_env(),
        vehicles: args.vehicles,
        hooks,
        roster,
    };
    let runtime = builder.build()?;
    runtime.run().await;
    Ok(())
}
