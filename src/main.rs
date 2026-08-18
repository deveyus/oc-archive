use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use oc_archive::config;
use oc_archive::intake::opencode::OpencodeIntake;
use oc_archive::intake::pi::PiIntake;
use oc_archive::intake::Intake;

#[derive(Parser)]
#[command(
    name = "oc-archive",
    about = "Tantivy BM25 archive over opencode conversations"
)]
struct Cli {
    /// Override the data directory containing the source *.db files.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Override the pi session journal directory.
    #[arg(long)]
    pi_dir: Option<PathBuf>,
    /// Override where the tantivy index lives. Defaults to data_dir/index.
    #[arg(long)]
    index_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Full rebuild of the index from every source DB.
    Index,
    /// One incremental sync pass.
    Sync,
    /// Validate the effective config (file + defaults) and exit.
    CheckConfig,
    /// Serve the web UI + OpenAPI on a loopback address.
    ServeWeb {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8620)]
        port: u16,
        /// Seconds between internal sync passes. Overrides the config file.
        #[arg(long)]
        sync_interval: Option<u64>,
    },
    /// Serve the MCP stdio server (spawned by an MCP client).
    ServeMcp {
        /// Seconds between internal sync passes. Overrides the config file.
        #[arg(long)]
        sync_interval: Option<u64>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()))
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let sync_override = match &cli.cmd {
        Cmd::ServeWeb { sync_interval, .. } | Cmd::ServeMcp { sync_interval } => *sync_interval,
        _ => None,
    };
    let resolved = config::resolve(
        cli.data_dir.clone(),
        cli.index_dir.clone(),
        cli.pi_dir.clone(),
        sync_override,
    )?;

    if let Cmd::CheckConfig = &cli.cmd {
        println!("data_dir    = {}", resolved.engine().data_dir.display());
        println!("index_dir   = {}", resolved.engine().index_dir.display());
        println!("pi_dir      = {}", resolved.pi_dir.display());
        println!("sync_interval = {}s", resolved.sync_interval);
        return Ok(());
    }
    let engine_config = resolved.engine();
    let intakes: Vec<Arc<dyn Intake>> = vec![
        Arc::new(
            OpencodeIntake::new(&engine_config.data_dir).context("discover opencode databases")?,
        ),
        Arc::new(PiIntake::new(&resolved.pi_dir).context("discover pi journals")?),
    ];
    let archive = Arc::new(oc_archive::engine::Archive::open(engine_config, intakes)?);
    let reader = Arc::new(archive.reader()?);

    match cli.cmd {
        Cmd::Index => {
            let n = archive.reindex()?;
            let _ = reader.reload();
            println!("indexed {n} documents");
        }
        Cmd::Sync => {
            let report = archive.sync()?;
            let _ = reader.reload();
            println!("added {} skipped {}", report.added, report.skipped);
        }
        Cmd::ServeWeb { host, port, .. } => {
            oc_archive::spawn_sync(archive.clone(), reader.clone(), resolved.sync_interval);
            let state = oc_archive::web::WebState { archive, reader };
            oc_archive::web::run(state, &host, port).await?;
        }
        Cmd::ServeMcp { .. } => {
            oc_archive::spawn_sync(archive.clone(), reader.clone(), resolved.sync_interval);
            let service = oc_archive::mcp::ArchiveMcp::new(archive, reader);
            service.run().await?;
        }
        Cmd::CheckConfig => unreachable!("handled before archive construction"),
    }
    Ok(())
}
