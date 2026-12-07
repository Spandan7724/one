//! The TUI's view of the outside world: sessions, providers, auth.

use futures::FutureExt;
use futures::future::BoxFuture;
use one_core::config::{Config, Paths};
use one_core::session::Session;
use one_core::{Engine, EngineConfig, EngineHandle, Provider};
use one_providers::{AuthKind, BuildOptions, models::Catalog};
use one_tui::{Host, ModelChoice, SessionChoice};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

pub struct CliHost {
    pub cfg: Config,
    pub catalog: Arc<Catalog>,
    pub cwd: PathBuf,
    pub max_turns: Option<u64>,
    /// The provider/model the app started with (used for /new).
    pub default: (String, String),
}

impl CliHost {
    pub fn engine_config(&self, cwd: PathBuf) -> EngineConfig {
        EngineConfig {
            cwd,
            bash_timeout_s: self.cfg.bash_timeout_s,
            output_limit: self.cfg.output_limit,
            max_turns: self.max_turns.or(self.cfg.max_turns),
            prompt_override: Config::prompt_override(),
            ..Default::default()
        }
    }
}

async fn build(
    cfg: Config,
    catalog: Arc<Catalog>,
    provider: String,
    model: String,
) -> anyhow::Result<Arc<dyn Provider>> {
    one_providers::build(
        &cfg,
        BuildOptions {
            provider: Some(&provider),
            model: Some(&model),
        },
        &catalog,
    )
    .await
}

impl Host for CliHost {
    fn new_session(
        &self,
        provider: Option<Arc<dyn Provider>>,
    ) -> BoxFuture<'static, anyhow::Result<EngineHandle>> {
        let (cfg, catalog) = (self.cfg.clone(), self.catalog.clone());
        let (p, m) = self.default.clone();
        let ecfg = self.engine_config(self.cwd.clone());
        let cwd = self.cwd.clone();
        async move {
            let provider = match provider {
                Some(p) => p,
                None => build(cfg, catalog, p, m).await?,
            };
            let info = provider.info();
            let session = Session::create(
                &Paths::get().sessions_dir(),
                &cwd,
                &info.provider,
                &info.model,
            )?;
            Engine::spawn(ecfg, provider, session)
        }
        .boxed()
    }

    fn resume(&self, id: String) -> BoxFuture<'static, anyhow::Result<EngineHandle>> {
        let (cfg, catalog) = (self.cfg.clone(), self.catalog.clone());
        let dir = Paths::get().sessions_dir();
        let host_cfg = self.engine_config(self.cwd.clone());
        async move {
            let matches: Vec<_> = Session::list(&dir)
                .into_iter()
                .filter(|m| m.id.starts_with(&id))
                .collect();
            let meta = match matches.as_slice() {
                [m] => m.clone(),
                [] => anyhow::bail!("no session matches `{id}`"),
                _ => anyhow::bail!("`{id}` matches several sessions"),
            };
            let session = Session::open(&dir.join(&meta.id))?;
            let provider = build(cfg, catalog, meta.provider.clone(), meta.model.clone()).await?;
            let ecfg = EngineConfig {
                cwd: meta.cwd.clone(),
                ..host_cfg
            };
            Engine::spawn(ecfg, provider, session)
        }
        .boxed()
    }

    fn sessions(&self) -> Vec<SessionChoice> {
        Session::list(&Paths::get().sessions_dir())
            .into_iter()
            .map(|m| {
                let here = if m.cwd == self.cwd {
                    String::new()
                } else {
                    format!(" · {}", m.cwd.display())
                };
                SessionChoice {
                    id: m.id.clone(),
                    title: if m.title.is_empty() {
                        "(empty)".into()
                    } else {
                        m.title.lines().next().unwrap_or("").to_string()
                    },
                    detail: format!(
                        "{} · {}/{} · {} turns{here}",
                        m.updated
                            .with_timezone(&chrono::Local)
                            .format("%b %d %H:%M"),
                        m.provider,
                        m.model,
                        m.meter.turns
                    ),
                }
            })
            .collect()
    }

    fn models(&self) -> BoxFuture<'static, anyhow::Result<Vec<ModelChoice>>> {
        let (cfg, catalog) = (self.cfg.clone(), self.catalog.clone());
        async move {
            let store = one_providers::auth_store();
            let mut out = Vec::new();
            for spec in one_providers::all_specs(&cfg) {
                match spec.auth {
                    AuthKind::ChatGpt => {
                        let auth = one_auth::chatgpt::ChatGptAuth::new(store.clone());
                        if auth.credentials().ok().flatten().is_none() {
                            continue;
                        }
                        let Ok(token) = auth.access_token().await else {
                            continue;
                        };
                        if let Ok(list) =
                            one_providers::openai::list_plan_models(&spec.base_url, &token).await
                        {
                            for m in list {
                                let ctx = m.context_window.or_else(|| {
                                    catalog
                                        .find(&spec.catalog_id, &m.slug)
                                        .and_then(|e| e.context_window())
                                });
                                out.push(ModelChoice {
                                    provider: spec.id.clone(),
                                    model: m.slug,
                                    detail: format!("{} · plan{}", m.display_name, fmt_ctx(ctx)),
                                });
                            }
                        }
                    }
                    AuthKind::ApiKey => {
                        if !one_providers::has_credentials(&store, &spec) {
                            continue;
                        }
                        let listed = catalog.tool_models(&spec.catalog_id);
                        if listed.is_empty() {
                            for m in cfg
                                .providers
                                .iter()
                                .filter(|p| p.id == spec.id)
                                .flat_map(|p| p.models.iter())
                            {
                                out.push(ModelChoice {
                                    provider: spec.id.clone(),
                                    model: m.clone(),
                                    detail: String::new(),
                                });
                            }
                        }
                        for m in listed {
                            let price = m
                                .cost
                                .map(|c| format!(" · ${}/{} per M", c.input, c.output))
                                .unwrap_or_default();
                            out.push(ModelChoice {
                                provider: spec.id.clone(),
                                model: m.id.clone(),
                                detail: format!("{}{}{price}", m.name, fmt_ctx(m.context_window())),
                            });
                        }
                    }
                }
            }
            if out.is_empty() {
                anyhow::bail!("no provider has credentials; use /login");
            }
            Ok(out)
        }
        .boxed()
    }

    fn provider(
        &self,
        provider: String,
        model: String,
    ) -> BoxFuture<'static, anyhow::Result<Arc<dyn Provider>>> {
        build(self.cfg.clone(), self.catalog.clone(), provider, model).boxed()
    }

    fn login(
        &self,
        args: String,
        progress: mpsc::UnboundedSender<String>,
    ) -> BoxFuture<'static, anyhow::Result<String>> {
        let cfg = self.cfg.clone();
        async move {
            let store = one_providers::auth_store();
            let mut parts = args.split_whitespace();
            let provider = parts.next().unwrap_or("").to_string();
            if provider == "chatgpt" {
                let creds = one_auth::chatgpt::login(&store, |m| {
                    let _ = progress.send(m.to_string());
                })
                .await?;
                return Ok(format!(
                    "signed in with ChatGPT{} · /model to choose a plan model",
                    creds.email.map(|e| format!(" as {e}")).unwrap_or_default()
                ));
            }
            let specs = one_providers::all_specs(&cfg);
            let spec = specs
                .iter()
                .find(|s| s.id == provider)
                .ok_or_else(|| anyhow::anyhow!("unknown provider `{provider}`"))?;
            let key = parts
                .next()
                .ok_or_else(|| anyhow::anyhow!("usage: /login {provider} <api key>"))?;
            store.set_api_key(&spec.id, key)?;
            Ok(format!("saved the {} key · /model to switch", spec.name))
        }
        .boxed()
    }

    fn export(&self, session_dir: PathBuf, html: bool) -> anyhow::Result<PathBuf> {
        export_session(&session_dir, &self.cwd, html)
    }
}

/// Write a session as Markdown or HTML into `out_dir`; returns the file path.
pub fn export_session(
    session_dir: &std::path::Path,
    out_dir: &std::path::Path,
    html: bool,
) -> anyhow::Result<PathBuf> {
    let session = Session::open(session_dir)?;
    let text = std::fs::read_to_string(session.transcript_path())?;
    let items = one_core::transcript::parse(&text)
        .map_err(|e| anyhow::anyhow!("transcript does not parse: {}", e[0]))?;
    let title = if session.meta.title.is_empty() {
        session.meta.id.clone()
    } else {
        session.meta.title.clone()
    };
    let (body, ext) = if html {
        (one_core::export::html(&title, &items), "html")
    } else {
        (one_core::export::markdown(&title, &items), "md")
    };
    let path = out_dir.join(format!("one-{}.{ext}", session.meta.id));
    std::fs::write(&path, body)?;
    Ok(path)
}

fn fmt_ctx(c: Option<u64>) -> String {
    c.map(|c| format!(" · {}", one_core::meter::fmt_tokens(c)))
        .unwrap_or_default()
}
