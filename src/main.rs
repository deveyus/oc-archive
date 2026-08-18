use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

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
    /// Override the pi session journal directory. Defaults to ~/.pi/agent/sessions.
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
    /// Serve the web UI + OpenAPI on a loopback address.
    ServeWeb {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8620)]
        port: u16,
        #[arg(
            long,
            default_value_t = 300,
            help = "seconds between internal sync passes"
        )]
        sync_interval: u64,
    },
    /// Serve the MCP stdio server (spawned by an MCP client).
    ServeMcp {
        #[arg(
            long,
            default_value_t = 300,
            help = "seconds between internal sync passes"
        )]
        sync_interval: u64,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()))
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let config = match cli.data_dir {
        Some(data_dir) => {
            let index_dir = cli
                .index_dir
                .clone()
                .unwrap_or_else(|| data_dir.join("index"));
            oc_archive::engine::Config::from_dirs(data_dir, index_dir)
        }
        None => {
            if let Some(index_dir) = cli.index_dir {
                let mut c = oc_archive::engine::Config::default_paths();
                c.index_dir = index_dir;
                c
            } else {
                oc_archive::engine::Config::default_paths()
            }
        }
    };
    let pi_dir = match cli.pi_dir {
        Some(dir) => dir,
        None => std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/serafina"))
            .join(".pi/agent/sessions"),
    };
    let intakes: Vec<Arc<dyn Intake>> = vec![
        Arc::new(OpencodeIntake::new(&config.data_dir).context("discover opencode databases")?),
        Arc::new(PiIntake::new(&pi_dir).context("discover pi journals")?),
    ];
    let archive = Arc::new(oc_archive::engine::Archive::open(config, intakes)?);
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
        Cmd::ServeWeb {
            host,
            port,
            sync_interval,
        } => {
            oc_archive::spawn_sync(archive.clone(), reader.clone(), sync_interval);
            let state = oc_archive::web::WebState { archive, reader };
            oc_archive::web::run(state, &host, port).await?;
        }
        Cmd::ServeMcp { sync_interval } => {
            oc_archive::spawn_sync(archive.clone(), reader.clone(), sync_interval);
            let service = oc_archive::mcp::ArchiveMcp::new(archive, reader);
            service.run().await?;
        }
    }
    Ok(())
}
