use clap::{Parser, Subcommand};
use obs_rig::{machine, state, unit, Config, Service};
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "obs-rig",
    version,
    about = "The forked OBS's rig service (rig-service contract v2)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve the contract's /api/status and /api/state.
    Serve {
        /// Address and port to listen on, e.g. 0.0.0.0:8897.
        #[arg(long)]
        listen: SocketAddr,
        /// The OBS user unit this service switches.
        #[arg(long)]
        unit: String,
        /// Where the on/off is kept.
        #[arg(long)]
        state_file: PathBuf,
        /// The machine identity file mediabox writes.
        #[arg(
            long,
            default_value = "/etc/mediabox/machine.json",
            conflicts_with = "machine_name"
        )]
        machine_file: PathBuf,
        /// The machine's rig name, on a box mediabox does not set up (needs --machine-address).
        #[arg(long, requires = "machine_address")]
        machine_name: Option<String>,
        /// One of the machine's rig IPv4 addresses (repeat it for each).
        #[arg(long, requires = "machine_name")]
        machine_address: Vec<String>,
        /// A root-only file holding the bearer token a PUT must carry.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// The systemctl to drive the unit with.
        #[arg(long, default_value = "systemctl")]
        systemctl: PathBuf,
    },
    /// Exit 0 when OBS is on and 1 when it is off: the OBS unit's ExecCondition=.
    Allowed {
        #[arg(long)]
        state_file: PathBuf,
    },
}

fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Allowed { state_file } => {
            let (code, warn) = state::allowed_exit_code(&state_file);
            if let Some(w) = warn {
                eprintln!("obs-rig allowed: {w}");
            }
            std::process::exit(code);
        }
        Cmd::Serve {
            listen,
            unit,
            state_file,
            machine_file,
            machine_name,
            machine_address,
            token_file,
            systemctl,
        } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "debug".into()),
                )
                // The journal keeps plain text: colour codes only on a terminal.
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
                .init();
            let machine = match machine_name {
                Some(name) => machine::Source::Config {
                    name,
                    addresses: machine_address,
                },
                None => machine::Source::File(machine_file),
            };
            let token = match token_file {
                Some(p) => match std::fs::read_to_string(&p) {
                    Ok(t) if !t.trim().is_empty() => Some(t.trim().to_string()),
                    Ok(_) => {
                        eprintln!("obs-rig: token file {} is empty", p.display());
                        std::process::exit(2);
                    }
                    Err(e) => {
                        eprintln!("obs-rig: token file {}: {e}", p.display());
                        std::process::exit(2);
                    }
                },
                None => None,
            };
            let cfg = Config {
                machine,
                state_file,
                unit: unit::Unit {
                    systemctl,
                    name: unit,
                    limit: unit::SYSTEMCTL_LIMIT,
                },
                token,
            };
            tracing::info!(
                version = obs_rig::VERSION,
                %listen,
                unit = %cfg.unit.name,
                state_file = %cfg.state_file.display(),
                machine = ?cfg.machine,
                systemctl = %cfg.unit.systemctl.display(),
                token = cfg.token.is_some(),
                "obs-rig starting"
            );
            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            rt.block_on(async move {
                let svc = Service::new(cfg);
                // Listen first: a slow systemctl in the first reconcile must not keep the API down.
                let listener = match tokio::net::TcpListener::bind(listen).await {
                    Ok(l) => l,
                    Err(e) => {
                        tracing::error!(%listen, error = %e, "cannot listen");
                        // Off must hold even when the API cannot run. Bounded by the systemctl
                        // limit (at most two calls); no HTTP is served, so this process never
                        // reaches the change path. Next to a live obs-rig, reconcile reads the
                        // state again right before its stop, so it never stops an OBS the live one
                        // has just switched on (a sub-millisecond window remains).
                        let did = obs_rig::reconcile(&svc).await;
                        tracing::warn!("reconcile before exit: {}", did.text);
                        std::process::exit(1);
                    }
                };
                // While the first reconcile runs, the status may briefly show `off` with OBS still
                // active (health bad) for the length of one systemctl call.
                tracing::info!(run_id = %svc.run_id, %listen, "listening");
                let bg = svc.clone();
                tokio::spawn(async move {
                    // The first tick is at once: the start check. Then every RECONCILE_EVERY; a
                    // round that ran long is not made up with a burst.
                    let mut tick = tokio::time::interval(obs_rig::RECONCILE_EVERY);
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tick.tick().await;
                        let did = obs_rig::reconcile(&bg).await;
                        if did.acted {
                            tracing::warn!("reconcile: {}", did.text);
                        } else {
                            tracing::debug!("reconcile: {}", did.text);
                        }
                    }
                });
                let app = obs_rig::router(svc).into_make_service_with_connect_info::<SocketAddr>();
                if let Err(e) = axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        // systemd stops the unit with SIGTERM; a change in flight finishes first.
                        let mut term = tokio::signal::unix::signal(
                            tokio::signal::unix::SignalKind::terminate(),
                        )
                        .expect("SIGTERM handler");
                        tokio::select! {
                            _ = tokio::signal::ctrl_c() => tracing::info!("SIGINT: stopping"),
                            _ = term.recv() => tracing::info!("SIGTERM: stopping"),
                        }
                    })
                    .await
                {
                    tracing::error!(error = %e, "server stopped");
                    std::process::exit(1);
                }
            });
        }
    }
}
