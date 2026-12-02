mod mcp;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use fxrender_core::batch::{self, ResolvedJob, State, StateJob};
use fxrender_core::files::{self, DownloadReport};
use fxrender_core::models::{
    EstimateRequest, EstimateResponse, Job, JobCreate, JobDetail, MovieRequest,
};
use fxrender_core::{is_terminal_status, store, Client, JobWait, LogEvent};
use serde_json::{json, Value};
use uuid::Uuid;

/// Exit status for a command that ran fine but whose job did not succeed.
/// The reason is printed before this is returned, so `main` prints nothing more.
#[derive(Debug)]
struct ExitWith(i32);

impl std::fmt::Display for ExitWith {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit {}", self.0)
    }
}

impl std::error::Error for ExitWith {}

/// A job that ended badly (`failed`, `cancelled`, ...): exit 1.
const EXIT_FAILED: i32 = 1;
/// `wait` ran out of time with the job still running: exit 2.
const EXIT_TIMEOUT: i32 = 2;

fn exit_with(code: i32) -> anyhow::Error {
    anyhow::Error::new(ExitWith(code))
}

/// Where output goes. stdout is for the answer, so a script can read it:
/// with `--json` it holds exactly one JSON document (or JSON Lines for
/// `--follow`) and every progress message goes to stderr instead.
#[derive(Clone, Copy)]
struct Out {
    json: bool,
    quiet: bool,
}

impl Out {
    /// Progress for a person: stdout normally, stderr when stdout is reserved
    /// for a script (`--json`), nothing under `--quiet`.
    fn progress(&self, msg: impl std::fmt::Display) {
        if self.quiet {
            return;
        }
        if self.json {
            eprintln!("{msg}");
        } else {
            println!("{msg}");
        }
    }

    /// Status lines that never belong on stdout. Silent under `--quiet`.
    fn log(&self, msg: impl std::fmt::Display) {
        if !self.quiet {
            eprintln!("{msg}");
        }
    }

    /// Something worth knowing even when quiet (for example a substituted Blender version).
    fn warn(&self, msg: impl std::fmt::Display) {
        eprintln!("warning: {msg}");
    }
}

#[derive(Parser)]
#[command(name = "fxr", version, about = "FXRender from the command line")]
struct Cli {
    /// Print JSON instead of a human-readable summary (for scripting). stdout
    /// carries exactly one JSON document; progress messages go to stderr.
    /// With `render --follow` it is JSON Lines instead.
    #[arg(long, global = true)]
    json: bool,

    /// Print only the id (job or asset) and nothing else on stdout, for
    /// `id=$(fxr render ... --quiet)`. Progress messages are hidden.
    /// Ignored when --json is also given.
    #[arg(short, long, global = true)]
    quiet: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Save an API token (from the FXRender dashboard's API Tokens page).
    Login {
        /// Paste the token directly; omit to be prompted (not echoed).
        #[arg(long)]
        token: Option<String>,
        /// Override the API base URL (defaults to https://api.fxrender.com/v1).
        #[arg(long)]
        api_url: Option<String>,
    },
    /// Remove the saved API token.
    Logout,
    /// Show the signed-in account: name, email, plan, GPU-time balance.
    Whoami,
    /// GPU-second ledger — grants and spend.
    Usage {
        #[arg(long, default_value_t = 1)]
        page: i64,
        #[arg(long, default_value_t = 20)]
        page_size: i64,
    },
    /// Upload a .blend/.zip file and register it (does not render it).
    Upload {
        file: PathBuf,
        /// Keep it on the shelf like a web upload (10 days after its last
        /// render). Without --keep the upload is temporary: not listed, and
        /// deleted 24 hours after the last render that used it finishes.
        #[arg(long)]
        keep: bool,
    },
    /// Cost/time estimate before spending GPU time.
    Estimate {
        /// An already-uploaded asset id (see `fxr assets list`).
        #[arg(long)]
        asset: Uuid,
        #[arg(long, default_value_t = 1)]
        frame_start: i64,
        #[arg(long, default_value_t = 1)]
        frame_end: i64,
        #[arg(long, default_value_t = 1920)]
        resolution_x: i64,
        #[arg(long, default_value_t = 1080)]
        resolution_y: i64,
        #[arg(long, default_value_t = 128)]
        samples: i64,
    },
    /// Upload (if given a file) and render it.
    Render {
        /// A local file to upload first, or an existing asset id.
        source: String,
        #[arg(long, default_value_t = 1)]
        frame_start: i64,
        #[arg(long, default_value_t = 1)]
        frame_end: i64,
        #[arg(long, default_value_t = 1)]
        frame_step: i64,
        #[arg(long, default_value_t = 1920)]
        resolution_x: i64,
        #[arg(long, default_value_t = 1080)]
        resolution_y: i64,
        #[arg(long, default_value_t = 128)]
        samples: i64,
        #[arg(long, default_value = "cycles")]
        engine: String,
        /// `4.2`, `4.5`, `5.0`, `5.3`, or `auto` (read the file header).
        #[arg(long, default_value = "auto", visible_alias = "blender-version")]
        blender: String,
        #[arg(long, default_value = "exr")]
        output_format: String,
        #[arg(long, default_value_t = 24)]
        fps: i64,
        /// Encode a movie from the stills once rendering finishes (free).
        #[arg(long)]
        movie: bool,
        /// Stream logs until the job reaches a terminal status.
        #[arg(long)]
        follow: bool,
        /// Keep the uploaded source on the shelf (10 days after its last
        /// render) instead of the default temporary upload, which is deleted
        /// 24 hours after its last render finishes. Render output is kept 10
        /// days from job creation either way. No effect when `source` is
        /// already an asset id.
        #[arg(long)]
        keep: bool,
        /// Upload and estimate, then stop without creating a job. Nothing is
        /// billed. (The upload is temporary and deleted after 24 hours.)
        #[arg(long)]
        dry_run: bool,
    },
    /// Submit several jobs from one manifest file, and track them together.
    #[command(subcommand)]
    Batch(BatchCmd),
    /// Manage uploaded source files.
    #[command(subcommand)]
    Assets(AssetsCmd),
    /// Manage render jobs.
    #[command(subcommand)]
    Jobs(JobsCmd),
    /// View or change local settings (API URL).
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Run as a local MCP server on stdio (for Cursor, Claude Desktop, etc.).
    /// Uses the same login as `fxr login`. Do not type into this — a host process starts it.
    Mcp,
}

#[derive(Subcommand)]
enum AssetsCmd {
    List {
        #[arg(long, default_value_t = 1)]
        page: i64,
        #[arg(long, default_value_t = 20)]
        page_size: i64,
    },
    Show {
        id: Uuid,
    },
    Rm {
        id: Uuid,
    },
}

#[derive(Subcommand)]
enum JobsCmd {
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 1)]
        page: i64,
        #[arg(long, default_value_t = 20)]
        page_size: i64,
    },
    Show {
        id: Uuid,
    },
    Cancel {
        id: Uuid,
    },
    /// Print recent log lines, or stream live with --follow.
    Logs {
        id: Uuid,
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value_t = 400)]
        n: u32,
    },
    /// List output files (each with a short-lived signed download URL).
    Files {
        id: Uuid,
        /// Download matching files into this directory instead of just listing them.
        #[arg(long)]
        download: Option<PathBuf>,
        /// `original` = the frames the job was rendered as: EXR masters, or
        /// the PNG/JPEG/TIFF/WebP stills when the job was not rendered as EXR.
        /// Never includes the source .blend or zip.
        /// `all` includes those sidecars.
        #[arg(long, default_value = "original", value_parser = ["original", "exr", "converted", "movie", "all"])]
        kind: String,
        /// Name downloaded files, for example `s5_{frame:04}.{ext}`.
        /// Placeholders: {frame} {index} {name} {stem} {ext} {filename}.
        /// `{name}` is the source file's name without its extension.
        #[arg(long)]
        name_template: Option<String>,
        /// Downloads at once.
        #[arg(long, default_value_t = files::DEFAULT_PARALLEL)]
        parallel: usize,
    },
    /// Wait for a job to finish; exit 0 only if it completed.
    /// Exit 1 if it failed or was cancelled, 2 if --timeout passed first.
    Wait {
        id: Uuid,
        /// Seconds between checks.
        #[arg(long, default_value_t = 10)]
        interval: u64,
        /// Give up after this many seconds (0 = wait as long as it takes).
        #[arg(long, default_value_t = 0)]
        timeout: u64,
        /// When the job completes, download its frames into this directory.
        #[arg(long)]
        download: Option<PathBuf>,
        #[arg(long, default_value = "original", value_parser = ["original", "exr", "converted", "movie", "all"])]
        kind: String,
        /// Name downloaded files, for example `s5_{frame:04}.{ext}`.
        #[arg(long)]
        name_template: Option<String>,
        /// Downloads at once.
        #[arg(long, default_value_t = files::DEFAULT_PARALLEL)]
        parallel: usize,
    },
    /// Encode a movie from a completed job's stills (free, no GPU time billed).
    Movie {
        id: Uuid,
        #[arg(long, default_value = "mp4")]
        format: String,
        #[arg(long)]
        fps: Option<i64>,
    },
}

#[derive(Subcommand)]
enum BatchCmd {
    /// Upload and submit every job in a manifest (see the CLI manual).
    /// Re-running skips jobs already submitted, so it never bills twice.
    Submit {
        /// A TOML manifest.
        manifest: PathBuf,
        /// Upload and estimate each job, print the total, and stop.
        #[arg(long)]
        dry_run: bool,
        /// Most jobs allowed in one manifest.
        #[arg(long, default_value_t = batch::DEFAULT_MAX_JOBS)]
        max_jobs: usize,
        /// Submit even if the estimate is more than your remaining render time.
        #[arg(short, long)]
        yes: bool,
        /// Submit again jobs that were already submitted (and edited jobs).
        #[arg(long)]
        force: bool,
        /// Also resubmit jobs that ended failed or cancelled.
        #[arg(long)]
        retry_failed: bool,
    },
    /// Show where every job in the manifest stands.
    Status { manifest: PathBuf },
    /// Wait for every job; exit 0 only if all completed (1 if any did not, 2 on timeout).
    Wait {
        manifest: PathBuf,
        #[arg(long, default_value_t = 10)]
        interval: u64,
        /// Give up after this many seconds (0 = wait as long as it takes).
        #[arg(long, default_value_t = 0)]
        timeout: u64,
        /// Download each job's frames into this directory once all have finished.
        #[arg(long)]
        download: Option<PathBuf>,
        #[arg(long, default_value = "original", value_parser = ["original", "exr", "converted", "movie", "all"])]
        kind: String,
        /// Overrides the manifest's `name_template`. Default `{name}_{frame:04}.{ext}`.
        #[arg(long)]
        name_template: Option<String>,
        #[arg(long, default_value_t = files::DEFAULT_PARALLEL)]
        parallel: usize,
    },
    /// Download frames of every completed job in the manifest.
    Fetch {
        manifest: PathBuf,
        #[arg(long)]
        download: PathBuf,
        #[arg(long, default_value = "original", value_parser = ["original", "exr", "converted", "movie", "all"])]
        kind: String,
        #[arg(long)]
        name_template: Option<String>,
        #[arg(long, default_value_t = files::DEFAULT_PARALLEL)]
        parallel: usize,
    },
}

#[derive(Subcommand)]
enum ConfigCmd {
    Show,
    SetUrl { url: String },
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        // A job that failed has already been reported; only its exit code is left.
        if let Some(ExitWith(code)) = e.downcast_ref::<ExitWith>() {
            std::process::exit(*code);
        }
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();

    // `login`/`logout`/`config`/`mcp` don't need a client up front
    // (MCP builds one per tool call so `tools/list` works before auth).
    match &cli.command {
        Command::Login { token, api_url } => return cmd_login(token.clone(), api_url.clone()),
        Command::Logout => return cmd_logout(),
        Command::Config(sub) => return cmd_config(sub),
        Command::Mcp => return mcp::run().await,
        _ => {}
    }

    let api_url = store::resolve_api_url()?;
    let token = store::resolve_token()?.ok_or_else(|| {
        anyhow!("not logged in — run `fxr login` first, or set FXRENDER_TOKEN")
    })?;
    let client = Client::with_product(api_url, token, "fxr")?;
    let out = Out { json: cli.json, quiet: cli.quiet && !cli.json };

    match cli.command {
        Command::Whoami => cmd_whoami(&client, cli.json).await,
        Command::Usage { page, page_size } => cmd_usage(&client, page, page_size, cli.json).await,
        Command::Upload { file, keep } => cmd_upload(&client, &file, keep, out).await,
        Command::Estimate {
            asset,
            frame_start,
            frame_end,
            resolution_x,
            resolution_y,
            samples,
        } => {
            let req = EstimateRequest {
                asset_id: Some(asset),
                frame_start,
                frame_end,
                frame_step: 1,
                resolution_x,
                resolution_y,
                samples,
                engine: "cycles".to_string(),
            };
            cmd_estimate(&client, req, cli.json).await
        }
        Command::Render {
            source,
            frame_start,
            frame_end,
            frame_step,
            resolution_x,
            resolution_y,
            samples,
            engine,
            blender,
            output_format,
            fps,
            movie,
            follow,
            keep,
            dry_run,
        } => {
            cmd_render(
                &client,
                source,
                frame_start,
                frame_end,
                frame_step,
                resolution_x,
                resolution_y,
                samples,
                engine,
                blender,
                output_format,
                fps,
                movie,
                follow,
                keep,
                dry_run,
                out,
            )
            .await
        }
        Command::Batch(sub) => cmd_batch(&client, sub, out).await,
        Command::Assets(sub) => cmd_assets(&client, sub, cli.json).await,
        Command::Jobs(sub) => cmd_jobs(&client, sub, out).await,
        Command::Login { .. } | Command::Logout | Command::Config(_) | Command::Mcp => {
            unreachable!()
        }
    }
}

// ---- login / logout / config -------------------------------------------

fn cmd_login(token: Option<String>, api_url: Option<String>) -> Result<()> {
    let token = match token {
        Some(t) => t,
        None => {
            print!("Paste your FXRender API token (fxr_live_...): ");
            std::io::stdout().flush()?;
            rpassword_read()?
        }
    };
    let token = token.trim().to_string();
    if token.is_empty() {
        bail!("no token provided");
    }
    store::set_token(&token)?;
    if let Some(api_url) = api_url {
        let mut cfg = store::load_config()?;
        cfg.api_url = api_url;
        store::save_config(&cfg)?;
    }
    println!("Saved. Try `fxr whoami` to confirm it works.");
    Ok(())
}

/// Minimal no-echo stdin read so we don't need to pull in a whole crate just
/// for this — good enough for a one-time paste at login.
fn rpassword_read() -> Result<String> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line)
}

fn cmd_logout() -> Result<()> {
    store::delete_token()?;
    println!("Logged out.");
    Ok(())
}

fn cmd_config(sub: &ConfigCmd) -> Result<()> {
    match sub {
        ConfigCmd::Show => {
            let cfg = store::load_config()?;
            println!("api_url = {}", cfg.api_url);
        }
        ConfigCmd::SetUrl { url } => {
            let mut cfg = store::load_config()?;
            cfg.api_url = url.clone();
            store::save_config(&cfg)?;
            println!("api_url = {url}");
        }
    }
    Ok(())
}

// ---- account -------------------------------------------------------------

async fn cmd_whoami(client: &Client, json: bool) -> Result<()> {
    let me = client.me().await?;
    if json {
        print_json(&me)?;
    } else {
        println!("{}  <{}>", me.name, me.email);
        println!(
            "render time remaining: {}s ({:.1}% used)",
            me.time.remaining_seconds, me.time.percent_used
        );
        if let Some(storage) = &me.storage {
            println!(
                "storage: {} / {} GB used ({:.1}%)",
                storage.used_bytes / 1_000_000_000,
                storage.quota_gb,
                storage.percent
            );
        }
    }
    Ok(())
}

async fn cmd_usage(client: &Client, page: i64, page_size: i64, json: bool) -> Result<()> {
    let ledger = client.usage(page, page_size).await?;
    if json {
        return print_json(&ledger);
    }
    for item in &ledger.items {
        let note = item.note.as_deref().unwrap_or("");
        println!(
            "{}  {:>+6}s  remaining={}s  {}",
            item.created_at.format("%Y-%m-%d %H:%M"),
            -item.seconds,
            item.remaining_after,
            note
        );
    }
    println!("({} of {} total)", ledger.items.len(), ledger.total);
    Ok(())
}

// ---- assets ----------------------------------------------------------------

async fn cmd_upload(client: &Client, file: &PathBuf, keep: bool, out: Out) -> Result<()> {
    let asset = upload_file(client, file, keep).await?;
    if out.json {
        return print_json(&asset);
    }
    if out.quiet {
        println!("{}", asset.id);
        return Ok(());
    }
    println!("uploaded: {} ({})", asset.filename, asset.id);
    println!("status: {}", asset.status);
    Ok(())
}

async fn upload_file(client: &Client, file: &PathBuf, keep: bool) -> Result<fxrender_core::models::Asset> {
    let filename = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("not a valid file path: {}", file.display()))?
        .to_string();
    let content_type = if filename.to_lowercase().ends_with(".zip") {
        "application/zip"
    } else {
        "application/octet-stream"
    };
    let bytes = tokio::fs::read(file)
        .await
        .with_context(|| format!("reading {}", file.display()))?;
    let uploaded = client.upload_asset(&filename, content_type, bytes, keep).await?;
    if uploaded.reused {
        eprintln!("already uploaded — reusing asset {} (no bytes sent)", uploaded.asset.id);
    }
    Ok(uploaded.asset)
}

async fn cmd_assets(client: &Client, sub: AssetsCmd, json: bool) -> Result<()> {
    match sub {
        AssetsCmd::List { page, page_size } => {
            let list = client.list_assets(page, page_size).await?;
            if json {
                return print_json(&list);
            }
            for a in &list.items {
                println!("{}  {:<10}  {}", a.id, a.status, a.filename);
            }
            println!("({} of {} total)", list.items.len(), list.total);
        }
        AssetsCmd::Show { id } => {
            let a = client.get_asset(id).await?;
            if json {
                return print_json(&a);
            }
            println!("{}  {}", a.id, a.filename);
            println!("status: {}", a.status);
            if let (Some(fs), Some(fe)) = (a.frame_start, a.frame_end) {
                println!("frames: {fs}-{fe}");
            }
            if let (Some(rx), Some(ry)) = (a.resolution_x, a.resolution_y) {
                println!("resolution: {rx}x{ry}");
            }
        }
        AssetsCmd::Rm { id } => {
            client.delete_asset(id).await?;
            println!("removed {id}");
        }
    }
    Ok(())
}

// ---- estimate / render ---------------------------------------------------

fn print_estimate(est: &EstimateResponse, out: Out) {
    out.progress(format_args!(
        "{} frame(s), ~{}s ({}-{}s), ${:.2} (${:.2}-${:.2})",
        est.frames, est.seconds, est.seconds_low, est.seconds_high, est.cost_usd, est.cost_low_usd, est.cost_high_usd
    ));
    out.progress(&est.note);
    if est.sufficient == Some(false) {
        out.progress(format_args!(
            "insufficient balance — short by {}s",
            est.shortfall_seconds.unwrap_or(0)
        ));
    }
}

async fn cmd_estimate(client: &Client, req: EstimateRequest, json: bool) -> Result<()> {
    let est = client.estimate(&req).await?;
    if json {
        return print_json(&est);
    }
    print_estimate(&est, Out { json: false, quiet: false });
    Ok(())
}

/// Choose the farm's Blender version for a scene. `auto` reads the file (or
/// the stored scene) and picks the nearest build that can open it; when that
/// isn't the version the scene was saved in, say so instead of switching quietly.
async fn resolve_blender(client: &Client, blender: &str, source: &str, out: Out) -> Result<String> {
    use fxrender_core::blender::{
        normalize_blender_version, pick_from_saved, sniff_blend_file_detail, Picked,
    };
    let choice = normalize_blender_version(blender).map_err(|e| anyhow!(e))?;
    if choice != "auto" {
        return Ok(choice);
    }
    let say = |p: &Picked| {
        if !p.exact {
            if let Some(saved) = &p.saved {
                out.warn(format_args!(
                    "{source} was saved in Blender {saved}, which the farm doesn't run. Using {} (the nearest version that can open it). Pass --blender to choose another.",
                    p.version
                ));
            }
        }
    };
    let unknown = |why: &str| {
        out.warn(format_args!(
            "couldn't read the Blender version from {source} ({why}); using 4.5. Pass --blender to choose."
        ));
    };
    let path = PathBuf::from(source);
    if path.is_file() {
        return Ok(match sniff_blend_file_detail(&path) {
            Some(p) => {
                say(&p);
                p.version
            }
            None => {
                // A .zip holds the .blend inside, so there is no header to read.
                if !source.to_ascii_lowercase().ends_with(".zip") {
                    unknown("not a recognised .blend header");
                }
                "4.5".into()
            }
        });
    }
    if let Ok(id) = Uuid::parse_str(source) {
        if let Ok(asset) = client.get_asset(id).await {
            let p = pick_from_saved(asset.blender_saved.as_deref());
            if p.saved.is_none() {
                unknown("the farm didn't report one");
            }
            say(&p);
            return Ok(p.version);
        }
    }
    Ok("4.5".into())
}

struct RenderSettings {
    engine: String,
    output_format: String,
    samples: i64,
    resolution_x: i64,
    resolution_y: i64,
    frame_start: i64,
    frame_end: i64,
    frame_step: i64,
    fps: i64,
    movie: bool,
}

fn job_create(asset_id: Uuid, blender_version: String, s: &RenderSettings) -> JobCreate {
    JobCreate {
        asset_id: Some(asset_id),
        source_key: None,
        blender_version,
        engine: s.engine.clone(),
        device: "gpu".to_string(),
        output_format: s.output_format.clone(),
        samples: s.samples,
        resolution_x: s.resolution_x,
        resolution_y: s.resolution_y,
        frame_start: s.frame_start,
        frame_end: s.frame_end,
        frame_step: s.frame_step,
        fps: s.fps,
        camera: None,
        make_movie: s.movie,
    }
}

fn estimate_request(asset_id: Uuid, s: &RenderSettings) -> EstimateRequest {
    EstimateRequest {
        asset_id: Some(asset_id),
        frame_start: s.frame_start,
        frame_end: s.frame_end,
        frame_step: s.frame_step,
        resolution_x: s.resolution_x,
        resolution_y: s.resolution_y,
        samples: s.samples,
        engine: s.engine.clone(),
    }
}

/// Upload `source` (or accept an asset id) and wait until the farm has inspected it.
async fn prepare_asset(client: &Client, source: &str, keep: bool, out: Out) -> Result<Uuid> {
    let asset_id = match Uuid::parse_str(source) {
        Ok(id) => id,
        Err(_) => {
            let path = PathBuf::from(source);
            if !path.is_file() {
                bail!("`{source}` is neither an asset id nor an existing file");
            }
            out.progress(format_args!("uploading {}…", path.display()));
            let asset = upload_file(client, &path, keep).await?;
            out.progress(format_args!("uploaded as {}", asset.id));
            asset.id
        }
    };
    // The camera list is written by inspect. Creating the job before that
    // finishes is rejected as "no camera" even when the file has one.
    out.progress("checking the file…");
    client.wait_for_asset(asset_id).await?;
    Ok(asset_id)
}

#[allow(clippy::too_many_arguments)]
async fn cmd_render(
    client: &Client,
    source: String,
    frame_start: i64,
    frame_end: i64,
    frame_step: i64,
    resolution_x: i64,
    resolution_y: i64,
    samples: i64,
    engine: String,
    blender: String,
    output_format: String,
    fps: i64,
    movie: bool,
    follow: bool,
    keep: bool,
    dry_run: bool,
    out: Out,
) -> Result<()> {
    let asset_id = prepare_asset(client, &source, keep, out).await?;
    let settings = RenderSettings {
        engine,
        output_format,
        samples,
        resolution_x,
        resolution_y,
        frame_start,
        frame_end,
        frame_step,
        fps,
        movie,
    };

    if dry_run {
        let est = client.estimate(&estimate_request(asset_id, &settings)).await?;
        if out.json {
            return print_json(&json!({ "dry_run": true, "asset_id": asset_id, "estimate": est }));
        }
        if out.quiet {
            println!("{}", est.seconds);
            return Ok(());
        }
        print_estimate(&est, out);
        println!("dry run: no job was created (asset {asset_id})");
        return Ok(());
    }

    let blender_version = resolve_blender(client, &blender, &source, out).await?;
    let job = client.create_job(&job_create(asset_id, blender_version, &settings)).await?;

    if out.json {
        // `type` only appears in --follow's JSON Lines, where it tells the lines apart.
        let mut v = serde_json::to_value(&job)?;
        v["job_id"] = json!(job.id);
        if follow {
            v["type"] = json!("job");
            fxrender_core::models::strip_internal(&mut v);
            println!("{}", serde_json::to_string(&v)?);
        } else {
            return print_json(&v);
        }
    } else if out.quiet {
        println!("{}", job.id);
    } else {
        println!("job {} created (status: {})", job.id, job.status);
    }

    if follow {
        follow_logs(client, job.id, out).await;
        let detail = match client.wait_for_job(job.id, Duration::from_secs(3), None, |_| {}).await? {
            JobWait::Finished(d) | JobWait::TimedOut(d) => d,
        };
        report_finished(&detail, out);
        if detail.job.status != "completed" {
            return Err(exit_with(EXIT_FAILED));
        }
    }
    Ok(())
}

// ---- jobs ------------------------------------------------------------------

async fn cmd_jobs(client: &Client, sub: JobsCmd, out: Out) -> Result<()> {
    let json = out.json;
    match sub {
        JobsCmd::List { status, page, page_size } => {
            let list = client.list_jobs(page, page_size, status.as_deref()).await?;
            if json {
                return print_json(&list);
            }
            for j in &list.items {
                println!("{}  {:<16}  {}", j.id, j.status, j.filename);
            }
            println!("({} of {} total)", list.items.len(), list.total);
        }
        JobsCmd::Show { id } => {
            let detail = client.get_job(id).await?;
            if json {
                return print_json(&detail);
            }
            let j = &detail.job;
            println!("{}  {}", j.id, j.filename);
            println!("status: {}", j.status);
            if let Some(p) = &detail.progress {
                println!("frames: {}/{}", p.frames_done, p.frames_total);
                if let Some(eta) = p.eta_seconds {
                    println!("eta: {eta}s");
                }
            }
            println!("billed: {}s", j.billed_seconds);
        }
        JobsCmd::Cancel { id } => {
            let job = client.cancel_job(id).await?;
            if json {
                return print_json(&job);
            }
            println!("job {} status: {}", job.id, job.status);
        }
        JobsCmd::Logs { id, follow, n } => {
            if follow {
                follow_logs(client, id, out).await;
            } else {
                let lines = client.job_logs(id, n, None).await?;
                if json {
                    return print_json(&lines);
                }
                for line in lines {
                    print_log_line(&line);
                }
            }
        }
        JobsCmd::Files { id, download, kind, name_template, parallel } => {
            let all = client.job_files(id).await?;
            let chosen = files::select_files(&all, &kind).map_err(|e| anyhow!(e))?;
            if chosen.is_empty() {
                if json && download.is_none() {
                    return print_json(&chosen);
                }
                if kind == "original" {
                    out.log("No output files on this job yet. If it is still rendering, try again when it finishes.");
                } else {
                    out.log(format_args!("No files matching --kind {kind} on this job."));
                }
                return Ok(());
            }
            let Some(dir) = download else {
                if json {
                    return print_json(&chosen);
                }
                for f in &chosen {
                    println!(
                        "{:<8} {:<24} {}",
                        f.kind,
                        f.filename,
                        f.size_bytes.map(|b| format!("{b} bytes")).unwrap_or_default()
                    );
                }
                return Ok(());
            };
            let report =
                download_job_files(client, id, &chosen, &dir, name_template.as_deref(), parallel, out).await?;
            if json {
                print_json(&report)?;
            }
            if !report.failed.is_empty() {
                return Err(exit_with(EXIT_FAILED));
            }
        }
        JobsCmd::Wait { id, interval, timeout, download, kind, name_template, parallel } => {
            let detail = match wait_one(client, id, interval, timeout, out).await? {
                JobWait::Finished(d) => d,
                JobWait::TimedOut(d) => {
                    report_timeout(&d, out);
                    return Err(exit_with(EXIT_TIMEOUT));
                }
            };
            let mut report = job_report(&detail);
            report_finished(&detail, Out { json: false, quiet: out.quiet });
            let completed = detail.job.status == "completed";
            let mut download_failed = false;
            if let (true, Some(dir)) = (completed, &download) {
                let all = client.job_files(id).await?;
                let chosen = files::select_files(&all, &kind).map_err(|e| anyhow!(e))?;
                if chosen.is_empty() {
                    bail!("the job completed but has no files matching --kind {kind}");
                }
                let r = download_job_files(
                    client,
                    id,
                    &chosen,
                    dir,
                    name_template.as_deref(),
                    parallel,
                    Out { json: false, quiet: out.quiet },
                )
                .await?;
                download_failed = !r.failed.is_empty();
                report["download"] = serde_json::to_value(&r)?;
            }
            if json {
                print_json(&report)?;
            }
            if !completed || download_failed {
                return Err(exit_with(EXIT_FAILED));
            }
        }
        JobsCmd::Movie { id, format, fps } => {
            let conv = client.job_movie(id, &MovieRequest { format, fps }).await?;
            if json {
                return print_json(&conv);
            }
            println!("queued {} conversion (status: {})", conv.format, conv.status);
        }
    }
    Ok(())
}

/// One short line describing where a job is: `rendering 37/104 frames, eta 120s`.
fn progress_line(d: &JobDetail) -> String {
    let mut s = d.job.status.clone();
    if let Some(p) = &d.progress {
        if p.frames_total > 0 {
            s.push_str(&format!(" {}/{} frames", p.frames_done, p.frames_total));
        }
        if let Some(eta) = p.eta_seconds {
            if !is_terminal_status(&d.job.status) {
                s.push_str(&format!(", eta {eta}s"));
            }
        }
    }
    s
}

fn job_report(d: &JobDetail) -> Value {
    let (done, total) = d.progress.as_ref().map_or((0, 0), |p| (p.frames_done, p.frames_total));
    json!({
        "job_id": d.job.id,
        "status": d.job.status,
        "message": d.job.message,
        "frames_done": done,
        "frames_total": total,
        "billed_seconds": d.job.billed_seconds,
    })
}

/// Say how a finished job ended. In `--json` mode the final line is the JSON Lines result.
fn report_finished(d: &JobDetail, out: Out) {
    if out.json {
        let mut v = job_report(d);
        v["type"] = json!("result");
        println!("{v}");
        return;
    }
    let msg = d.job.message.as_deref().filter(|m| !m.is_empty());
    match (d.job.status.as_str(), msg) {
        ("completed", _) => out.log(format_args!("job {} completed ({}s billed)", d.job.id, d.job.billed_seconds)),
        (status, Some(m)) => out.warn(format_args!("job {} {status}: {m}", d.job.id)),
        (status, None) => out.warn(format_args!("job {} {status}", d.job.id)),
    }
}

fn report_timeout(d: &JobDetail, out: Out) {
    out.warn(format_args!(
        "timed out waiting for job {} — still {}. It keeps running on the farm; run the command again to keep waiting.",
        d.job.id,
        progress_line(d)
    ));
    if out.json {
        let mut v = job_report(d);
        v["timed_out"] = json!(true);
        println!("{v}");
    }
}

async fn wait_one(client: &Client, id: Uuid, interval: u64, timeout: u64, out: Out) -> Result<JobWait> {
    let interval = Duration::from_secs(interval.max(2));
    let timeout = (timeout > 0).then(|| Duration::from_secs(timeout));
    let mut last = String::new();
    Ok(client
        .wait_for_job(id, interval, timeout, |d| {
            let line = progress_line(d);
            if line != last {
                out.log(format_args!("job {id}: {line}"));
                last = line;
            }
        })
        .await?)
}

/// Print a log stream. A dropped connection is reported and ends the stream;
/// the caller still learns the job's real status by asking for it.
/// `--json` prints one `{"type":"log",...}` object per line.
async fn follow_logs(client: &Client, job_id: Uuid, out: Out) {
    let stream = match client.stream_job_logs(job_id).await {
        Ok(s) => s,
        Err(e) => {
            out.warn(format_args!("couldn't open the log stream ({e}); polling for status instead"));
            return;
        }
    };
    let mut stream = Box::pin(stream);
    while let Some(event) = stream.next().await {
        let lines = match event {
            Ok(LogEvent::Backlog(lines)) => lines,
            Ok(LogEvent::Line(line)) => vec![line],
            Ok(LogEvent::Other) => continue,
            Err(e) => {
                out.warn(format_args!("log stream dropped ({e}); polling for status instead"));
                return;
            }
        };
        for line in &lines {
            if out.json {
                let mut v = serde_json::to_value(line).unwrap_or(Value::Null);
                v["type"] = json!("log");
                println!("{v}");
            } else if !out.quiet {
                print_log_line(line);
            }
        }
    }
}

fn print_log_line(line: &fxrender_core::models::LogLine) {
    println!("[{}] {} {}", line.ts, line.stream, line.line);
}

/// Download `chosen` for one job, narrating on stderr in `--json`/`--quiet`
/// mode and on stdout otherwise. Returns the report; the caller decides what
/// a failed file means.
async fn download_job_files(
    client: &Client,
    job_id: Uuid,
    chosen: &[&fxrender_core::models::JobFile],
    dir: &Path,
    template: Option<&str>,
    parallel: usize,
    out: Out,
) -> Result<DownloadReport> {
    let name = match template {
        Some(t) if t.contains("{name}") => {
            let job = client.get_job(job_id).await?;
            job.job.filename.rsplit_once('.').map_or(job.job.filename.clone(), |(s, _)| s.to_string())
        }
        _ => String::new(),
    };
    download_named(client, job_id, chosen, dir, template, &name, parallel, out).await
}

#[allow(clippy::too_many_arguments)]
async fn download_named(
    client: &Client,
    job_id: Uuid,
    chosen: &[&fxrender_core::models::JobFile],
    dir: &Path,
    template: Option<&str>,
    name: &str,
    parallel: usize,
    out: Out,
) -> Result<DownloadReport> {
    // Sort by frame so `{index}` follows the render order whatever order the API lists them in.
    let mut chosen: Vec<&fxrender_core::models::JobFile> = chosen.to_vec();
    chosen.sort_by_key(|f| (files::frame_of(f).unwrap_or(i64::MAX), f.filename.clone()));
    let names = files::plan_names(&chosen, template, name).map_err(|e| anyhow!(e))?;
    out.log(format_args!(
        "Downloading {} {} file{} to {}…",
        chosen.len(),
        files::output_format_label(&chosen),
        if chosen.len() == 1 { "" } else { "s" },
        dir.display()
    ));
    let shown = |d: &files::Downloaded| {
        let how = if d.skipped { "have" } else { "got " };
        out.progress(format_args!("  {how} {}", d.path.display()));
    };
    let report = files::download_files(client, job_id, &chosen, &names, dir, parallel, &shown).await?;
    let skipped = report.downloaded.iter().filter(|d| d.skipped).count();
    out.log(format_args!(
        "{} file{} in place ({skipped} already there), {} failed",
        report.downloaded.len(),
        if report.downloaded.len() == 1 { "" } else { "s" },
        report.failed.len()
    ));
    for (file, err) in &report.failed {
        out.warn(format_args!("{file}: {err}"));
    }
    Ok(report)
}

// ---- batch -----------------------------------------------------------------

/// What `batch submit` did with one manifest entry.
#[derive(serde::Serialize)]
struct BatchRow {
    name: String,
    /// `submitted`, `skipped` (already submitted), `would_submit` (dry run), `error`.
    status: &'static str,
    job_id: Option<Uuid>,
    asset_id: Option<Uuid>,
    estimate_seconds: Option<i64>,
    message: Option<String>,
}

struct Prepared {
    job: ResolvedJob,
    asset_id: Uuid,
    req: JobCreate,
    est: EstimateResponse,
}

async fn cmd_batch(client: &Client, sub: BatchCmd, out: Out) -> Result<()> {
    match sub {
        BatchCmd::Submit { manifest, dry_run, max_jobs, yes, force, retry_failed } => {
            batch_submit(client, &manifest, dry_run, max_jobs, yes, force, retry_failed, out).await
        }
        BatchCmd::Status { manifest } => batch_status(client, &manifest, out).await,
        BatchCmd::Wait { manifest, interval, timeout, download, kind, name_template, parallel } => {
            batch_wait(client, &manifest, interval, timeout, download, &kind, name_template, parallel, out).await
        }
        BatchCmd::Fetch { manifest, download, kind, name_template, parallel } => {
            let state = load_state(&manifest)?;
            let ok = batch_fetch(client, &state, &download, &kind, name_template.as_deref(), parallel, out).await?;
            if ok { Ok(()) } else { Err(exit_with(EXIT_FAILED)) }
        }
    }
}

fn load_state(manifest: &Path) -> Result<State> {
    let state = State::load(manifest).map_err(|e| anyhow!(e))?;
    if state.jobs.is_empty() {
        bail!(
            "nothing submitted yet for {} (no jobs in {}). Run `fxr batch submit` first.",
            manifest.display(),
            batch::state_path(manifest).display()
        );
    }
    Ok(state)
}

#[allow(clippy::too_many_arguments)]
async fn batch_submit(
    client: &Client,
    manifest: &Path,
    dry_run: bool,
    max_jobs: usize,
    yes: bool,
    force: bool,
    retry_failed: bool,
    out: Out,
) -> Result<()> {
    // Everything that can be checked offline is checked first, so a typo or a
    // 500-job file fails before a single byte is uploaded.
    let jobs = batch::load(manifest, max_jobs).map_err(|e| anyhow!(e))?;
    let mut state = State::load(manifest).map_err(|e| anyhow!(e))?;

    let mut rows: Vec<BatchRow> = Vec::new();
    let mut todo: Vec<ResolvedJob> = Vec::new();
    let mut changed: Vec<String> = Vec::new();
    for job in jobs {
        let Some(prev) = state.jobs.get(&job.name).cloned().filter(|_| !force) else {
            todo.push(job);
            continue;
        };
        if prev.fingerprint != job.fingerprint() {
            changed.push(format!("{} (job {})", job.name, prev.job_id));
            continue;
        }
        let mut resubmit = false;
        if retry_failed {
            let status = client.get_job(prev.job_id).await?.job.status;
            resubmit = matches!(status.as_str(), "failed" | "cancelled" | "insufficient_quota");
        }
        if resubmit {
            todo.push(job);
        } else {
            rows.push(BatchRow {
                name: job.name,
                status: "skipped",
                job_id: Some(prev.job_id),
                asset_id: Some(prev.asset_id),
                estimate_seconds: None,
                message: Some("already submitted".into()),
            });
        }
    }
    if !changed.is_empty() {
        bail!(
            "changed since they were submitted: {}.\nSubmitting them again would bill twice. \
             Re-run with --force to submit anyway, or give them a new name.",
            changed.join(", ")
        );
    }

    // Upload, wait for inspect and estimate every job that is still to be submitted.
    let mut assets: std::collections::HashMap<String, Uuid> = std::collections::HashMap::new();
    let mut prepared: Vec<Prepared> = Vec::new();
    let total = todo.len();
    for (i, job) in todo.into_iter().enumerate() {
        out.progress(format_args!("[{}/{total}] {}", i + 1, job.name));
        let prep: Result<Prepared> = async {
            let asset_id = match assets.get(&job.source) {
                Some(id) => *id,
                None => {
                    let id = prepare_asset(client, &job.source, job.keep, out).await?;
                    assets.insert(job.source.clone(), id);
                    id
                }
            };
            let s = RenderSettings {
                engine: job.engine.clone(),
                output_format: job.output_format.clone(),
                samples: job.samples,
                resolution_x: job.resolution_x,
                resolution_y: job.resolution_y,
                frame_start: job.frame_start,
                frame_end: job.frame_end,
                frame_step: job.frame_step,
                fps: job.fps,
                movie: job.movie,
            };
            let blender = resolve_blender(client, &job.blender, &job.source, out).await?;
            let est = client.estimate(&estimate_request(asset_id, &s)).await?;
            Ok(Prepared { req: job_create(asset_id, blender, &s), asset_id, est, job: job.clone() })
        }
        .await;
        match prep {
            Ok(p) => prepared.push(p),
            Err(e) => rows.push(BatchRow {
                name: job.name,
                status: "error",
                job_id: None,
                asset_id: None,
                estimate_seconds: None,
                message: Some(format!("{e:#}")),
            }),
        }
    }

    // What this batch will cost, against what the account has.
    let need: i64 = prepared.iter().map(|p| p.est.seconds).sum();
    let need_high: i64 = prepared.iter().map(|p| p.est.seconds_high).sum();
    let remaining = if prepared.is_empty() { None } else { Some(client.me().await?.remaining_seconds) };
    for p in &prepared {
        out.progress(format_args!(
            "  {:<20} {:>5} frames  ~{}s ({}-{}s)",
            p.job.name, p.est.frames, p.est.seconds, p.est.seconds_low, p.est.seconds_high
        ));
    }
    if !prepared.is_empty() {
        out.progress(format_args!("  total ~{need}s (up to {need_high}s)"));
    }
    let short = remaining.is_some_and(|r| need > r);
    if let (true, Some(r)) = (short, remaining) {
        out.warn(format_args!(
            "estimated {need}s is more than the {r}s of render time you have left (short by {}s). \
             Jobs would stop with insufficient_quota partway.",
            need - r
        ));
    }

    if dry_run {
        for p in &prepared {
            rows.push(BatchRow {
                name: p.job.name.clone(),
                status: "would_submit",
                job_id: None,
                asset_id: Some(p.asset_id),
                estimate_seconds: Some(p.est.seconds),
                message: None,
            });
        }
        out.progress("dry run: nothing was submitted");
        return finish_batch(rows, Some((need, need_high, remaining)), out);
    }

    if short && !yes {
        if std::io::stdin().is_terminal() {
            eprint!("Submit anyway? [y/N] ");
            std::io::stderr().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                bail!("cancelled — nothing was submitted");
            }
        } else {
            bail!("not enough render time for this batch; pass --yes to submit anyway");
        }
    }

    let n = prepared.len();
    for (i, p) in prepared.into_iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(batch::SUBMIT_INTERVAL).await;
        }
        match client.create_job(&p.req).await {
            Ok(job) => {
                out.progress(format_args!("submitted {} ({}/{n}) job {}", p.job.name, i + 1, job.id));
                state.jobs.insert(
                    p.job.name.clone(),
                    StateJob {
                        job_id: job.id,
                        asset_id: p.asset_id,
                        fingerprint: p.job.fingerprint(),
                        submitted_at: chrono_now(&job),
                        name_template: p.job.name_template.clone(),
                    },
                );
                // saved per job, so an interrupted run never loses a submitted id
                state.version = 1;
                state.save(manifest).map_err(|e| anyhow!(e))?;
                rows.push(BatchRow {
                    name: p.job.name,
                    status: "submitted",
                    job_id: Some(job.id),
                    asset_id: Some(p.asset_id),
                    estimate_seconds: Some(p.est.seconds),
                    message: None,
                });
            }
            Err(e) => rows.push(BatchRow {
                name: p.job.name,
                status: "error",
                job_id: None,
                asset_id: Some(p.asset_id),
                estimate_seconds: Some(p.est.seconds),
                message: Some(e.to_string()),
            }),
        }
    }
    finish_batch(rows, Some((need, need_high, remaining)), out)
}

/// The job's own creation timestamp, in RFC 3339.
fn chrono_now(job: &Job) -> String {
    job.created_at.to_rfc3339()
}

/// Print the result of `batch submit` and set the exit status: 1 if any job errored.
fn finish_batch(rows: Vec<BatchRow>, est: Option<(i64, i64, Option<i64>)>, out: Out) -> Result<()> {
    let failed = rows.iter().filter(|r| r.status == "error").count();
    if out.json {
        let (need, need_high, remaining) = est.unwrap_or((0, 0, None));
        print_json(&json!({
            "jobs": rows,
            "estimate_seconds": need,
            "estimate_seconds_high": need_high,
            "remaining_seconds": remaining,
        }))?;
    } else if out.quiet {
        for r in &rows {
            if let Some(id) = r.job_id {
                println!("{id}");
            }
        }
    } else {
        for r in &rows {
            let id = r.job_id.map(|i| i.to_string()).unwrap_or_default();
            println!("{:<20} {:<13} {} {}", r.name, r.status, id, r.message.as_deref().unwrap_or(""));
        }
    }
    if failed > 0 {
        out.warn(format_args!("{failed} job(s) did not submit"));
        return Err(exit_with(EXIT_FAILED));
    }
    Ok(())
}

/// Current status of every job in the state file, by manifest name.
async fn batch_statuses(client: &Client, state: &State) -> Result<Vec<(String, JobDetail)>> {
    let mut out = Vec::new();
    for (name, j) in &state.jobs {
        out.push((name.clone(), client.get_job(j.job_id).await?));
    }
    Ok(out)
}

async fn batch_status(client: &Client, manifest: &Path, out: Out) -> Result<()> {
    let state = load_state(manifest)?;
    let rows = batch_statuses(client, &state).await?;
    if out.json {
        let jobs: Vec<Value> = rows
            .iter()
            .map(|(name, d)| {
                let mut v = job_report(d);
                v["name"] = json!(name);
                v
            })
            .collect();
        return print_json(&json!({ "jobs": jobs }));
    }
    for (name, d) in &rows {
        println!("{:<20} {}  {}", name, d.job.id, progress_line(d));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn batch_wait(
    client: &Client,
    manifest: &Path,
    interval: u64,
    timeout: u64,
    download: Option<PathBuf>,
    kind: &str,
    name_template: Option<String>,
    parallel: usize,
    out: Out,
) -> Result<()> {
    let state = load_state(manifest)?;
    let interval = Duration::from_secs(interval.max(5));
    let deadline = (timeout > 0).then(|| tokio::time::Instant::now() + Duration::from_secs(timeout));
    let mut last = String::new();
    let rows = loop {
        let rows = batch_statuses(client, &state).await?;
        let line = {
            let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
            for (_, d) in &rows {
                *counts.entry(d.job.status.as_str()).or_default() += 1;
            }
            counts.iter().map(|(s, n)| format!("{n} {s}")).collect::<Vec<_>>().join(", ")
        };
        if line != last {
            out.log(format_args!("{} jobs: {line}", rows.len()));
            last = line;
        }
        if rows.iter().all(|(_, d)| is_terminal_status(&d.job.status)) {
            break rows;
        }
        if deadline.is_some_and(|d| tokio::time::Instant::now() + interval > d) {
            out.warn("timed out waiting; the jobs keep running. Run the command again to keep waiting.");
            if out.json {
                let jobs: Vec<Value> = rows.iter().map(|(n, d)| {
                    let mut v = job_report(d);
                    v["name"] = json!(n);
                    v
                }).collect();
                println!("{}", json!({ "jobs": jobs, "timed_out": true }));
            }
            return Err(exit_with(EXIT_TIMEOUT));
        }
        tokio::time::sleep(interval).await;
    };

    let all_ok = rows.iter().all(|(_, d)| d.job.status == "completed");
    for (name, d) in &rows {
        if d.job.status != "completed" {
            out.warn(format_args!(
                "{name}: {} {}",
                d.job.status,
                d.job.message.as_deref().unwrap_or("")
            ));
        }
    }
    let mut fetched_ok = true;
    if let Some(dir) = download {
        // JSON stays one document: the fetch narrates on stderr and this prints the result.
        fetched_ok = batch_fetch(
            client,
            &state,
            &dir,
            kind,
            name_template.as_deref(),
            parallel,
            Out { json: false, quiet: out.quiet },
        )
        .await?;
    }
    if out.json {
        let jobs: Vec<Value> = rows.iter().map(|(n, d)| {
            let mut v = job_report(d);
            v["name"] = json!(n);
            v
        }).collect();
        print_json(&json!({ "jobs": jobs, "all_completed": all_ok }))?;
    }
    if all_ok && fetched_ok { Ok(()) } else { Err(exit_with(EXIT_FAILED)) }
}

/// Download every completed job's frames, named per its template. Returns
/// false if any job was not completed or any file failed.
async fn batch_fetch(
    client: &Client,
    state: &State,
    dir: &Path,
    kind: &str,
    name_template: Option<&str>,
    parallel: usize,
    out: Out,
) -> Result<bool> {
    let mut ok = true;
    let mut results: Vec<Value> = Vec::new();
    for (name, j) in &state.jobs {
        let status = client.get_job(j.job_id).await?.job.status;
        if status != "completed" {
            out.warn(format_args!("{name}: {status} — skipping download"));
            ok = false;
            results.push(json!({ "name": name, "job_id": j.job_id, "status": status }));
            continue;
        }
        let all = client.job_files(j.job_id).await?;
        let chosen = files::select_files(&all, kind).map_err(|e| anyhow!(e))?;
        if chosen.is_empty() {
            out.warn(format_args!("{name}: no files matching --kind {kind}"));
            ok = false;
            continue;
        }
        let template = name_template
            .map(str::to_string)
            .or_else(|| j.name_template.clone())
            .unwrap_or_else(|| batch::DEFAULT_NAME_TEMPLATE.to_string());
        out.log(format_args!("{name}:"));
        let r = download_named(client, j.job_id, &chosen, dir, Some(&template), name, parallel, out).await?;
        ok &= r.failed.is_empty();
        results.push(json!({ "name": name, "job_id": j.job_id, "status": status, "download": r }));
    }
    if out.json {
        print_json(&json!({ "jobs": results }))?;
    }
    Ok(ok)
}

/// Print a value as JSON, without scheduler internals (worker, provider, GPU,
/// chunk counts). Every JSON the CLI prints goes through here.
fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    let mut v = serde_json::to_value(value)?;
    fxrender_core::models::strip_internal(&mut v);
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}
