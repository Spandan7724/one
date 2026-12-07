//! `one`: a terminal coding agent with one tool (bash) and a transcript the model owns.

mod demo;
mod headless;
mod host;

use clap::{Parser, Subcommand};
use one_core::config::{Config, Paths};
use one_core::session::Session;
use one_core::{Engine, EngineConfig};
use one_providers::{BuildOptions, models};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "one",
    version,
    about = "A terminal coding agent: one tool (bash), a transcript the model owns."
)]
struct Cli {
    /// Run headless with this task: progress to stderr, the final reply to stdout.
    #[arg(short = 'p', long = "prompt")]
    prompt: Option<String>,
    /// Provider id (chatgpt, openai, anthropic, gemini, deepseek, …).
    #[arg(long)]
    provider: Option<String>,
    /// Model id.
    #[arg(short, long)]
    model: Option<String>,
    /// Reasoning effort for this run (e.g. low, medium, high), overriding config.toml.
    #[arg(long)]
    effort: Option<String>,
    /// Continue the most recent session in this directory.
    #[arg(short = 'c', long = "continue")]
    continue_last: bool,
    /// Resume a session by id.
    #[arg(short, long)]
    resume: Option<String>,
    /// Working directory (default: current).
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Stop after this many model calls per message.
    #[arg(long)]
    max_turns: Option<u64>,
    /// Use a scripted model (try the UI without a provider).
    #[arg(long, hide = true)]
    demo: bool,
    /// Benchmark baseline: don't offer or adopt transcript edits.
    #[arg(long, hide = true)]
    no_context_edits: bool,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sign in (`chatgpt`) or store an API key (`openai`, `anthropic`, …).
    Login { provider: String },
    /// Sign out / remove a stored key.
    Logout { provider: String },
    /// List models (from models.dev, or the plan's list for chatgpt).
    Models { provider: Option<String> },
    /// Export a session (default: the latest in this directory) as Markdown or HTML.
    Export {
        /// Session id (or prefix).
        session: Option<String>,
        #[arg(long)]
        html: bool,
    },
    /// List sessions.
    Sessions {
        /// Show sessions from every directory.
        #[arg(long)]
        all: bool,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli).await {
        eprintln!("one: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let mut cfg = Config::load()?;
    if let Some(e) = cli.effort.clone() {
        cfg.effort = Some(e);
    }
    match cli.command {
        Some(Cmd::Login { provider }) => return login(&provider).await,
        Some(Cmd::Logout { provider }) => return logout(&provider).await,
        Some(Cmd::Models { provider }) => return list_models(&cfg, provider.as_deref()).await,
        Some(Cmd::Sessions { all }) => return list_sessions(all),
        Some(Cmd::Export { session, html }) => {
            let cwd = std::env::current_dir()?;
            let dir = find_session(&cwd, session.is_none(), session.as_deref())?
                .ok_or_else(|| anyhow::anyhow!("no session to export"))?;
            let path = host::export_session(&dir, &cwd, html)?;
            println!("{}", path.display());
            return Ok(());
        }
        None => {}
    }

    let cwd = match &cli.cwd {
        Some(p) => std::fs::canonicalize(p)?,
        None => std::env::current_dir()?,
    };
    let session_dir = find_session(&cwd, cli.continue_last, cli.resume.as_deref())?;
    // On resume, default to the session's provider/model unless overridden.
    let resumed = session_dir.as_ref().map(|d| Session::open(d)).transpose()?;
    let provider_flag = cli
        .provider
        .clone()
        .or_else(|| resumed.as_ref().map(|s| s.meta.provider.clone()));
    let model_flag = cli.model.clone().or_else(|| {
        resumed
            .as_ref()
            .filter(|s| cli.provider.is_none() || cli.provider.as_deref() == Some(&s.meta.provider))
            .map(|s| s.meta.model.clone())
    });

    let catalog = std::sync::Arc::new(if cli.demo {
        models::Catalog::default()
    } else {
        models::load().await
    });
    let provider: std::sync::Arc<dyn one_core::Provider> = if cli.demo {
        std::sync::Arc::new(demo::DemoProvider::new())
    } else {
        one_providers::build(
            &cfg,
            BuildOptions {
                provider: provider_flag.as_deref(),
                model: model_flag.as_deref(),
            },
            &catalog,
        )
        .await?
    };
    let info = provider.info();
    let session = match resumed {
        Some(s) => s,
        None => Session::create(
            &Paths::get().sessions_dir(),
            &cwd,
            &info.provider,
            &info.model,
        )?,
    };
    let engine_cfg = EngineConfig {
        cwd: session.meta.cwd.clone(),
        bash_timeout_s: cfg.bash_timeout_s,
        output_limit: cfg.output_limit,
        max_turns: cli.max_turns.or(cfg.max_turns),
        prompt_override: Config::prompt_override(),
        context_edits: !cli.no_context_edits,
        ..Default::default()
    };
    let host = host::CliHost {
        cfg: cfg.clone(),
        catalog: catalog.clone(),
        cwd: cwd.clone(),
        max_turns: cli.max_turns,
        default: (info.provider.clone(), info.model.clone()),
    };
    let handle = Engine::spawn(engine_cfg, provider, session)?;

    match cli.prompt {
        Some(task) => {
            let task = if task == "-" {
                std::io::read_to_string(std::io::stdin())?
            } else {
                task
            };
            let ok = headless::run(handle, task).await;
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        None => one_tui::run(handle, std::sync::Arc::new(host)).await,
    }
}

fn find_session(
    cwd: &std::path::Path,
    continue_last: bool,
    resume: Option<&str>,
) -> anyhow::Result<Option<PathBuf>> {
    let dir = Paths::get().sessions_dir();
    if let Some(id) = resume {
        let matches: Vec<_> = Session::list(&dir)
            .into_iter()
            .filter(|m| m.id.starts_with(id))
            .collect();
        return match matches.as_slice() {
            [m] => Ok(Some(dir.join(&m.id))),
            [] => anyhow::bail!("no session matches `{id}`"),
            _ => anyhow::bail!(
                "`{id}` matches {} sessions; use more of the id",
                matches.len()
            ),
        };
    }
    if continue_last {
        let last = Session::list(&dir).into_iter().find(|m| m.cwd == cwd);
        return match last {
            Some(m) => Ok(Some(dir.join(m.id))),
            None => anyhow::bail!("no previous session in {}", cwd.display()),
        };
    }
    Ok(None)
}

async fn login(provider: &str) -> anyhow::Result<()> {
    let store = one_providers::auth_store();
    if provider == "chatgpt" {
        let creds = one_auth::chatgpt::login(&store, |m| eprintln!("{m}")).await?;
        eprintln!(
            "Signed in with ChatGPT{}. Credentials saved to {}.",
            creds.email.map(|e| format!(" as {e}")).unwrap_or_default(),
            store.path().display()
        );
        return Ok(());
    }
    let specs = one_providers::all_specs(&Config::load()?);
    let spec = specs.iter().find(|s| s.id == provider).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown provider `{provider}` (known: {})",
            specs
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    eprint!("API key for {}: ", spec.name);
    std::io::stderr().flush()?;
    let key = if std::io::stdin().is_terminal() {
        read_secret()?
    } else {
        read_line()?
    };
    if key.trim().is_empty() {
        anyhow::bail!("no key entered");
    }
    store.set_api_key(&spec.id, &key)?;
    eprintln!("Saved to {}.", store.path().display());
    Ok(())
}

fn read_line() -> anyhow::Result<String> {
    let mut s = String::new();
    std::io::stdin().lock().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

/// Read a line without echo (stty), restoring the terminal afterwards.
fn read_secret() -> anyhow::Result<String> {
    let stty = |arg: &str| {
        std::process::Command::new("stty")
            .arg(arg)
            .stdin(std::process::Stdio::inherit())
            .status()
    };
    let _ = stty("-echo");
    let r = read_line();
    let _ = stty("echo");
    eprintln!();
    r
}

async fn logout(provider: &str) -> anyhow::Result<()> {
    let store = one_providers::auth_store();
    let removed = if provider == "chatgpt" {
        one_auth::chatgpt::logout(&store).await?
    } else {
        store.remove_api_key(provider)?
    };
    eprintln!(
        "{}",
        if removed {
            "Signed out."
        } else {
            "Nothing to remove."
        }
    );
    Ok(())
}

async fn list_models(cfg: &Config, provider: Option<&str>) -> anyhow::Result<()> {
    let store = one_providers::auth_store();
    let specs = one_providers::all_specs(cfg);
    let id = provider
        .map(String::from)
        .or_else(|| cfg.provider.clone())
        .or_else(|| one_providers::default_provider(&specs, &store))
        .unwrap_or_else(|| "openai".into());
    let spec = specs
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| anyhow::anyhow!("unknown provider `{id}`"))?;
    let catalog = models::load().await;
    if spec.auth == one_providers::AuthKind::ChatGpt {
        let token = one_auth::chatgpt::ChatGptAuth::new(store)
            .access_token()
            .await?;
        for m in one_providers::openai::list_plan_models(&spec.base_url, &token).await? {
            let ctx = m.context_window.or_else(|| {
                catalog
                    .find(&spec.catalog_id, &m.slug)
                    .and_then(|e| e.context_window())
            });
            println!(
                "{:<32} {:<28} {}",
                m.slug,
                m.display_name,
                ctx.map(one_core::meter::fmt_tokens).unwrap_or_default()
            );
        }
        return Ok(());
    }
    for m in catalog.tool_models(&spec.catalog_id) {
        let ctx = m
            .context_window()
            .map(one_core::meter::fmt_tokens)
            .unwrap_or_default();
        let price = m
            .cost
            .map(|c| format!("${}/{} per M", c.input, c.output))
            .unwrap_or_default();
        println!("{:<40} {:>6}  {}", m.id, ctx, price);
    }
    Ok(())
}

fn list_sessions(all: bool) -> anyhow::Result<()> {
    let cwd = std::env::current_dir()?;
    for m in Session::list(&Paths::get().sessions_dir()) {
        if !all && m.cwd != cwd {
            continue;
        }
        println!(
            "{}  {}  {:<24}  {}",
            m.id,
            m.updated
                .with_timezone(&chrono_local())
                .format("%Y-%m-%d %H:%M"),
            format!("{}/{}", m.provider, m.model),
            m.title.lines().next().unwrap_or("")
        );
    }
    Ok(())
}

fn chrono_local() -> chrono::Local {
    chrono::Local
}
