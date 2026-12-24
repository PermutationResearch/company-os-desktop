//! Company OS Desktop — headed by default; `company-os-desktop headless` runs
//! the engine alone. Models and harnesses are adapters behind Company OS
//! authority; no customer launch mode enables direct provider execution.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod auth_cli;
mod company_os_supervisor;
mod computer_control_cli;
mod daemon;
mod paths;
mod update_cli;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "company-os-desktop",
    bin_name = "company-os-desktop",
    version,
    about = "Governed native viewport for Company OS"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Open a Zeron conversation URL.
    #[arg(value_name = "URL")]
    open_url: Option<String>,
    #[cfg(windows)]
    #[arg(long, hide = true)]
    wait_for_exit: Option<u32>,
}

#[derive(Subcommand)]
enum Command {
    /// Ask macOS for computer-control permissions for the installed app.
    ComputerControlPermissions,
    /// Run the engine without a UI (local-only unless a saved session enables sync).
    Headless,
    /// Sign in and enable sync on the next engine start.
    Login,
    /// Remove the saved session and return to local-only on the next start.
    Logout,
    /// Show workspace mode, optional auth, and engine status.
    Status,
    /// Live sync introspection from the running engine: per-room connection
    /// state, last pushed-frame/ack ages, rejoin/probe/resync counters.
    Sync,
    #[cfg(target_os = "linux")]
    /// Trigger an Appshot in the running headed instance (desktop shortcut fallback).
    Appshot,
    /// Serve the Zeron MCP (Model Context Protocol) server on stdin/stdout,
    /// proxying to the running engine's IPC. Agents use it to create, read,
    /// and message chats. Logs go to stderr; stdout is the protocol.
    Mcp,
    /// Manage `zeron headless` as a background service (launchd / systemd --user).
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Check for a newer release and apply it (download → verify → swap →
    /// service restart). `--check` only reports (exits 1 when one is available).
    Update {
        #[arg(long)]
        check: bool,
    },
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Install, enable, and start the service (captures ZERON_* env).
    Install {
        /// Leave an already running service alone when its definition is unchanged.
        #[arg(long)]
        if_changed: bool,
    },
    /// Stop and remove the service.
    Uninstall,
    /// Start the installed service.
    Start,
    /// Stop the service.
    Stop,
    /// Restart the service.
    Restart,
    /// Show the service manager's view of the daemon.
    Status,
}

/// Viewport/session sync is optional and cache-only. The fork does not connect
/// to Comet/Zeron production by default; configure a fork-owned edge explicitly.
const DEFAULT_EDGE_URL: &str = "http://127.0.0.1:3050";

/// Cache-sync edge resolution. Company OS business APIs remain separate and
/// authoritative; this URL can only serve viewport/session synchronization.
fn edge_url_from_env() -> String {
    std::env::var("COMPANY_OS_DESKTOP_EDGE_URL")
        .or_else(|_| std::env::var("ZERON_EDGE_URL"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_EDGE_URL.into())
}

/// WorkOS is opt-in for a fork-owned cache-sync edge. There is no baked
/// upstream tenant or client id in Company OS Desktop.
fn workos_client_id_from_env(edge_token: &Option<String>) -> Option<String> {
    match std::env::var("COMPANY_OS_DESKTOP_WORKOS_CLIENT_ID")
        .or_else(|_| std::env::var("ZERON_WORKOS_CLIENT_ID"))
    {
        Ok(v) if v.trim().is_empty() => None,
        Ok(v) => Some(v),
        Err(_) => {
            let _ = edge_token;
            None
        }
    }
}

/// mimalloc, macOS only: libmalloc never returns the streaming churn's
/// high-water pages, so transient allocation became permanent RSS
/// (docs/memory-plan.md §1). Pinned to mimalloc v2 in the workspace manifest —
/// the crate's default v3 has the same pathology (churn retained as permanent
/// RSS, ~6x glibc's growth on identical workloads, no idle recovery). Linux
/// measured flat on glibc, so it keeps the system allocator.
#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// glibc gives threads their own arenas (up to 8 × cores) and on free returns
/// only the top of each heap, so churn freed mid-heap stays resident: a
/// headless engine held 6.6GB in 129 arenas after a day. `malloc_trim` also
/// releases the free pages inside every arena, so long-running modes call it
/// once a minute. Capping arenas instead (`M_ARENA_MAX=2`) reclaimed less and
/// cost ~6x the engine's CPU in arena-lock contention while chats streamed
/// (docs/memory-plan.md).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn spawn_malloc_trimmer() {
    const PERIOD: std::time::Duration = std::time::Duration::from_secs(60);
    let spawned = std::thread::Builder::new()
        .name("malloc-trim".into())
        .spawn(|| {
            loop {
                std::thread::sleep(PERIOD);
                let started = std::time::Instant::now();
                // SAFETY: malloc_trim takes no pointers and locks each arena
                // itself, so it is safe to call from any thread at any time.
                let released = unsafe { libc::malloc_trim(0) } != 0;
                tracing::debug!(released, elapsed = ?started.elapsed(), "malloc_trim");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "malloc trimmer not started");
    }
}

fn main() -> anyhow::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--noop-browser")) {
        return Ok(());
    }
    #[cfg(windows)]
    attach_parent_console();
    let cli = Cli::parse();
    #[cfg(windows)]
    if let Some(pid) = cli.wait_for_exit {
        zeron_update::windows::wait_for_exit(pid)?;
    } else if matches!(&cli.command, None | Some(Command::Headless)) {
        zeron_update::windows::cleanup_previous_image();
    }
    // Long-running modes log at info, one-shot CLI commands at warn (RUST_LOG
    // overrides either).
    // loro's internal block-encode diagnostics log at info and flood
    // journald on every snapshot export — enough to fill a disk on a
    // long-running headless host. Quiet them by default (RUST_LOG still
    // overrides the whole filter).
    let long_running = matches!(&cli.command, None | Some(Command::Headless));
    let default_filter = if long_running {
        "info,loro_internal=warn,loro=warn"
    } else {
        "warn"
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into());
    // Long-running modes mirror stdout logging to {data_dir}/logs — a headed
    // app launched from Finder has no visible stdout, which left every sync
    // wedge report ("stale until restart") with zero diagnostics even though
    // the engine logs the exact failure line. One file per launch, previous
    // launch kept as `.old`.
    let log_file = if long_running {
        let mode = if cli.command.is_some() {
            "headless"
        } else {
            "headed"
        };
        open_log_file(mode)
    } else {
        None
    };
    {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        // `zeron mcp` owns stdout for the protocol: a single log line on it
        // would corrupt the JSON-RPC stream, so its diagnostics go to stderr.
        if matches!(&cli.command, Some(Command::Mcp)) {
            tracing_subscriber::registry()
                .with(filter)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(false)
                        .with_writer(std::io::stderr),
                )
                .init();
        } else {
            let registry = tracing_subscriber::registry()
                .with(filter)
                .with(tracing_subscriber::fmt::layer());
            match log_file {
                Some(file) => registry
                    .with(
                        tracing_subscriber::fmt::layer()
                            .with_ansi(false)
                            .with_writer(std::sync::Arc::new(file)),
                    )
                    .init(),
                None => registry.init(),
            }
        }
    }

    if long_running {
        // Finder launches have no visible stderr. Mirror the panic location
        // and backtrace into the same rotating log as engine diagnostics.
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            tracing::error!(panic = %info,
                backtrace = %std::backtrace::Backtrace::force_capture(),
                "application panic");
            default_hook(info);
        }));
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        spawn_malloc_trimmer();
    }

    match cli.command {
        Some(Command::ComputerControlPermissions) => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(computer_control_cli::request_permissions())
        }
        Some(Command::Headless) => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(async {
                let engine = zeron_engine::Engine::new(engine_config_from_env());
                engine.run().await
            })
        }
        Some(Command::Login) => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(auth_cli::login(engine_config_from_env()))
        }
        Some(Command::Logout) => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(auth_cli::logout(engine_config_from_env()))
        }
        Some(Command::Status) => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(auth_cli::status(engine_config_from_env()))
        }
        Some(Command::Sync) => {
            let runtime = tokio::runtime::Runtime::new()?;
            let config = engine_config_from_env();
            runtime.block_on(sync_cli(config.ipc_port, &config.data_dir))
        }
        Some(Command::Mcp) => {
            // One bridge per agent session, and it only relays: stdio
            // requests out to the engine over IPC and replies back. Two
            // workers keep a burst of parallel tool calls (large replies to
            // encode) close to per-core speed without a worker per core in
            // every agent's bridge.
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            runtime.block_on(zeron_mcp::run(zeron_mcp::McpConfig::from_env()))
        }
        #[cfg(target_os = "linux")]
        Some(Command::Appshot) => {
            zeron_ui::appshots::request_running_appshot(&engine_config_from_env().data_dir)
                .map_err(anyhow::Error::msg)
        }
        Some(Command::Update { check }) => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(update_cli::update(&edge_url_from_env(), check))
        }
        Some(Command::Daemon { command }) => match command {
            DaemonCommand::Install { if_changed } => {
                daemon::install(&engine_config_from_env().data_dir, if_changed)
            }
            DaemonCommand::Uninstall => daemon::uninstall(),
            DaemonCommand::Start => daemon::start(),
            DaemonCommand::Stop => daemon::stop(),
            DaemonCommand::Restart => daemon::restart(),
            DaemonCommand::Status => daemon::status(),
        },
        None => {
            // Finder does not provide HSMII_HOME. Seed the bundled checkout
            // before the healthy-API fast path can attach and return; the
            // native Beads reader and company adapters need this same root.
            if let Some(root) = company_os_root() {
                seed_company_os_home(&root);
            }
            let mut startup_issue = None;
            let company_os_stack = match CompanyOsStack::start() {
                Ok(stack) => stack.map(std::sync::Arc::new),
                Err(failure) => {
                    tracing::error!(message = %failure.message, "Company OS could not start; opening recovery UI");
                    startup_issue = failure.snapshot.issue_code;
                    None
                }
            };
            // The managed launcher owns the health check and supervises its
            // child. Let people use the local composer while it starts. An
            // attached API has already passed the probe in start().
            if let Some(stack) = company_os_stack
                .as_ref()
                .filter(|s| s.mode == CompanyOsStackMode::Installer)
            {
                if let Err(error) = stack.wait_for_readiness() {
                    tracing::error!(%error, log = %company_os_stack_log_path().display(), "Company OS did not become ready; opening recovery UI");
                    let snapshot = if error.kind() == std::io::ErrorKind::TimedOut {
                        company_os_supervisor::SupervisorSnapshot::health_timeout(
                            stack.mode.ownership(),
                        )
                    } else if stack.mode == CompanyOsStackMode::SourceLauncher {
                        company_os_supervisor::SupervisorSnapshot::launcher_exited()
                    } else {
                        company_os_supervisor::SupervisorSnapshot::installer_failed()
                    };
                    startup_issue = snapshot.issue_code;
                }
            }
            if let Some(issue_code) = startup_issue {
                // SAFETY: this is still single-threaded, before GPUI/tokio is started.
                unsafe {
                    std::env::set_var(COMPANY_OS_STARTUP_ISSUE_ENV, issue_code);
                }
            }
            let company_os_quit_hook = company_os_stack.as_ref().map(|stack| {
                let stack = std::sync::Arc::clone(stack);
                std::sync::Arc::new(move || stack.shutdown()) as zeron_ui::AppQuitHook
            });
            let edge_token = std::env::var("ZERON_EDGE_TOKEN").ok();
            // Headed: the UI probes ZERON_IPC_PORT and connects to a running
            // daemon, or embeds the engine in-process (ARCHITECTURE §1).
            zeron_ui::run_app(
                zeron_ui::UiConfig {
                    data_dir: std::env::var_os("COMPANY_OS_DESKTOP_DATA_DIR")
                        .or_else(|| std::env::var_os("ZERON_DATA_DIR"))
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(dirs_data_dir),
                    ipc_port: std::env::var("ZERON_IPC_PORT")
                        .ok()
                        .and_then(|p| p.parse().ok())
                        .unwrap_or(27654),
                    edge_url: edge_url_from_env(),
                    workos_client_id: workos_client_id_from_env(&edge_token),
                    edge_token,
                    org_id: std::env::var("ZERON_ORG_ID").ok(),
                    default_harness: harness_from_env(),
                    initial_url: None,
                },
                company_os_quit_hook,
            );
            Ok(())
        }
    }
}

#[cfg(windows)]
fn attach_parent_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE, SetStdHandle,
    };

    // The GUI subsystem prevents Explorer from creating a console at startup.
    // Reuse an existing parent's console for CLI output and cargo run, without
    // allocating one. Attach before Clap so help and argument errors work too.
    // Preserve redirected pipes/files: attaching may replace standard handles.
    unsafe {
        let saved = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .map(|id| (id, GetStdHandle(id)));
        if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
            for (id, handle) in saved {
                if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                    SetStdHandle(id, handle);
                }
            }
        }
    }
}

/// The env-resolved engine configuration shared by `headless`, `login`,
/// `logout`, and `status` — one resolution so the CLI auth commands always
/// operate on the exact session the daemon will load.
fn engine_config_from_env() -> zeron_engine::EngineConfig {
    // Dev-mode bearer (no WorkOS): an explicit token enables sync.
    let edge_token = std::env::var("ZERON_EDGE_TOKEN").ok();
    zeron_engine::EngineConfig {
        data_dir: std::env::var_os("COMPANY_OS_DESKTOP_DATA_DIR")
            .or_else(|| std::env::var_os("ZERON_DATA_DIR"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(dirs_data_dir),
        edge_url: edge_url_from_env(),
        ipc_port: std::env::var("ZERON_IPC_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(27654),
        default_harness: harness_from_env(),
        // WorkOS mode: the signed-in session's org wins; ZERON_ORG_ID (dev
        // default "dev-org") scopes the workspace room otherwise.
        org_id: std::env::var("ZERON_ORG_ID").ok(),
        // Real auth against production by default; see
        // `workos_client_id_from_env` for the dev-mode escape hatches.
        workos_client_id: workos_client_id_from_env(&edge_token),
        edge_token,
    }
}

/// `COMPANY_OS_DESKTOP_HARNESS` (or legacy `ZERON_HARNESS`) picks the default
/// harness for cached sessions; the governed Company OS boundary is default.
fn harness_from_env() -> zeron_engine::HarnessId {
    let selected =
        std::env::var("COMPANY_OS_DESKTOP_HARNESS").or_else(|_| std::env::var("ZERON_HARNESS"));
    harness_from_selection(selected.as_deref().ok())
}

fn harness_from_selection(selected: Option<&str>) -> zeron_engine::HarnessId {
    match selected.map(str::trim) {
        Some("claude") | Some("claude-code") => zeron_engine::HarnessId::ClaudeCode,
        Some("codex") => zeron_engine::HarnessId::Codex,
        Some("pi") => zeron_engine::HarnessId::Pi,
        Some("omp") => zeron_engine::HarnessId::Omp,
        Some("open-router") | Some("openrouter") => zeron_engine::HarnessId::OpenRouter,
        _ => zeron_engine::HarnessId::CompanyOs,
    }
}

const COMPANY_OS_AUTOSTART_ENV: &str = "COMPANY_OS_DESKTOP_AUTOSTART";
const COMPANY_OS_STARTUP_ISSUE_ENV: &str = "COMPANY_OS_DESKTOP_STARTUP_ISSUE_CODE";
const COMPANY_OS_LAUNCHER: &str = "scripts/company-os";
const COMPANY_OS_ALLOW_DEGRADED_ENV: &str = "HSM_COMPANY_OS_ALLOW_DEGRADED";
const COMPANY_OS_AUTO_MIGRATE_ENV: &str = "HSM_COMPANY_OS_AUTO_MIGRATE";
const COMPANY_OS_SKIP_BUILD_ENV: &str = "HSM_COMPANY_OS_SKIP_BUILD";
const COMPANY_OS_WAIT_SECS_ENV: &str = "HSM_AGENTCHAT_WAIT_SECS";
const COMPANY_OS_RTK_MODE_ENV: &str = "HSM_RTK_MODE";
const COMPANY_OS_RTK_BIN_ENV: &str = "HSM_RTK_BIN";
const COMPANY_OS_RTK_RECALL_DB_ENV: &str = "HSM_RTK_RECALL_DB";
/// Published one-command installer; the customer path runs exactly what the
/// README's `curl … | bash` runs, with `--no-open` because this app is the window.
const COMPANY_OS_INSTALLER_URL_ENV: &str = "COMPANY_OS_INSTALLER_URL";
const COMPANY_OS_INSTALLER_URL: &str =
    "https://raw.githubusercontent.com/HSM-II/company-os-install/main/install.sh";
const COMPANY_OS_BUNDLED_STACK_DIR: &str = "company-os-stack";
/// Where the installer keeps the Docker stack (its own `--dir` default).
const COMPANY_OS_INSTALL_DIR_ENV: &str = "COMPANY_OS_INSTALL_DIR";
/// Finder-launched apps inherit a minimal PATH; Docker lives in one of these.
const DOCKER_SEARCH_DIRS: &[&str] = &[
    "/usr/local/bin",
    "/opt/homebrew/bin",
    "/Applications/Docker.app/Contents/Resources/bin",
    "/usr/bin",
];

/// How this desktop instance reached a Company OS API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompanyOsStackMode {
    /// The API already answered healthy; nothing was spawned and quitting
    /// the app leaves it alone.
    Attached,
    /// A source checkout's `scripts/company-os` launcher was spawned
    /// (development). Quitting the app stops it.
    SourceLauncher,
    /// The published installer was spawned to pull, provision and start the
    /// Docker stack (customer). The stack is a service and outlives the app;
    /// only an installer still mid-run is stopped on quit.
    Installer,
}

/// Owns the friendly Company OS launcher only when this desktop instance
/// started it. A healthy stack makes the launcher exit without ownership, so
/// opening the app never takes down a stack started elsewhere.
struct CompanyOsStack {
    child: std::sync::Mutex<Option<std::process::Child>>,
    mode: CompanyOsStackMode,
}

impl CompanyOsStack {
    /// `Ok(None)` when autostart is disabled; `Err(message)` when the machine
    /// cannot run Company OS at all (the message is shown to the person).
    fn start() -> Result<Option<Self>, company_os_supervisor::SupervisorFailure> {
        // Readiness probes may target an already-running managed API even
        // when this desktop instance is configured not to own autostart.
        seed_company_os_runtime_target();
        if std::env::var(COMPANY_OS_AUTOSTART_ENV)
            .ok()
            .is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off"
                )
            })
        {
            tracing::info!("Company OS autostart disabled by {COMPANY_OS_AUTOSTART_ENV}");
            return Ok(None);
        }

        if let Ok(health_addr) = company_os_health_addr() {
            if probe_company_os_health(health_addr) {
                tracing::info!(%health_addr, "Company OS API already healthy; attaching");
                return Ok(Some(Self {
                    child: std::sync::Mutex::new(None),
                    mode: CompanyOsStackMode::Attached,
                }));
            }
        }

        let Some(root) = company_os_root() else {
            tracing::info!(
                "no Company OS source checkout (HSMII_HOME); using the published installer"
            );
            return Self::start_installer().map(Some);
        };

        let launcher = root.join(COMPANY_OS_LAUNCHER);
        let log_path = company_os_stack_log_path();
        let (stdout, stderr) = launcher_stdio(&log_path);
        let mut command = std::process::Command::new("/bin/bash");
        command.current_dir(&root).arg(&launcher).arg("--no-open");
        apply_company_os_launcher_environment(&mut command, &root, &log_path);
        command.stdout(stdout).stderr(stderr);

        match command.spawn() {
            Ok(child) => {
                tracing::info!(
                    pid = child.id(),
                    launcher = %launcher.display(),
                    log = %log_path.display(),
                    "Company OS launcher started"
                );
                Ok(Some(Self {
                    child: std::sync::Mutex::new(Some(child)),
                    mode: CompanyOsStackMode::SourceLauncher,
                }))
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    launcher = %launcher.display(),
                    "Company OS autostart failed"
                );
                Ok(None)
            }
        }
    }

    /// Customer path: no source checkout, so bring the stack up the way the
    /// README does — the published installer over Docker — and supervise it
    /// until the API is healthy. Re-running the installer is its documented
    /// update path, so this also upgrades an existing install.
    fn start_installer() -> Result<Self, company_os_supervisor::SupervisorFailure> {
        let Some(docker) = docker_binary(std::env::var_os("PATH").as_deref()) else {
            return Err(company_os_supervisor::SupervisorFailure::docker_missing(
                "Company OS runs its runtime in Docker, and Docker was not found on this Mac.\n\n\
                 Install Docker Desktop from https://docs.docker.com/get-docker/, open it \
                 once so it finishes its own setup, then open Company OS again."
                    .to_owned(),
            ));
        };
        let install_dir = company_os_install_dir();
        let data_dir = dirs_data_dir();
        let installer = resolve_company_os_installer(&data_dir)
            .map_err(company_os_supervisor::SupervisorFailure::installer)?;
        let telemetry = telemetry_choice(&data_dir);
        let log_path = company_os_stack_log_path();
        let (stdout, stderr) = launcher_stdio(&log_path);
        let mut command = installer_command(&installer, &install_dir, telemetry);
        command
            .env(
                "PATH",
                docker_search_path(std::env::var_os("PATH").as_deref()),
            )
            .stdout(stdout)
            .stderr(stderr);
        match command.spawn() {
            Ok(child) => {
                tracing::info!(
                    pid = child.id(),
                    installer = %installer.display(),
                    install_dir = %install_dir.display(),
                    docker = %docker.display(),
                    log = %log_path.display(),
                    "Company OS installer started"
                );
                Ok(Self {
                    child: std::sync::Mutex::new(Some(child)),
                    mode: CompanyOsStackMode::Installer,
                })
            }
            Err(error) => Err(company_os_supervisor::SupervisorFailure::installer(
                format!(
                    "could not run the Company OS installer {}: {error}",
                    installer.display()
                ),
            )),
        }
    }

    fn shutdown(&self) {
        let mut slot = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(mut child) = slot.take() else {
            return;
        };
        drop(slot);

        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }

        #[cfg(unix)]
        {
            // SAFETY: the pid came from the launcher child created above.
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        }
        #[cfg(not(unix))]
        {
            let _ = child.kill();
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if std::time::Instant::now() >= deadline => break,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// The packaged installer must finish provisioning before first use.
    /// Managed workspaces can already draft locally during the health check.
    fn wait_for_readiness(&self) -> std::io::Result<()> {
        let health_addr = company_os_health_addr()?;
        let wait_secs = company_os_wait_secs_value(std::env::var_os(COMPANY_OS_WAIT_SECS_ENV))
            .to_string_lossy()
            .parse::<u64>()
            .unwrap_or(600);
        self.wait_for_readiness_at(health_addr, std::time::Duration::from_secs(wait_secs))
    }

    fn wait_for_readiness_at(
        &self,
        health_addr: std::net::SocketAddr,
        timeout: std::time::Duration,
    ) -> std::io::Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            {
                let mut slot = self
                    .child
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match slot.as_mut() {
                    Some(child) => {
                        if let Some(status) = child.try_wait()?.filter(|status| !status.success()) {
                            return Err(std::io::Error::other(format!(
                                "{} exited before readiness with {status}",
                                self.mode.supervised_process()
                            )));
                        }
                    }
                    None if self.mode == CompanyOsStackMode::Attached => {}
                    None => {
                        return Err(std::io::Error::other(
                            "Company OS launcher readiness was already consumed",
                        ));
                    }
                }
            }

            if probe_company_os_health(health_addr) {
                return Ok(());
            }

            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("Company OS API did not become healthy at {health_addr}"),
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    #[cfg(test)]
    fn from_child_for_test(child: std::process::Child) -> Self {
        Self {
            child: std::sync::Mutex::new(Some(child)),
            mode: CompanyOsStackMode::SourceLauncher,
        }
    }
}

impl CompanyOsStackMode {
    fn supervised_process(self) -> &'static str {
        match self {
            Self::Attached => "Company OS API",
            Self::SourceLauncher => "Company OS launcher",
            Self::Installer => "Company OS installer",
        }
    }

    fn ownership(self) -> company_os_supervisor::RuntimeOwnership {
        match self {
            Self::Attached => company_os_supervisor::RuntimeOwnership::Attached,
            Self::SourceLauncher => company_os_supervisor::RuntimeOwnership::SourceLauncher,
            Self::Installer => company_os_supervisor::RuntimeOwnership::PackagedService,
        }
    }
}

/// The local API authority the desktop gates on: `HSM_COMPANY_API_BASE`,
/// then `HSM_CONSOLE_URL`, then the installer's default port.
fn company_os_health_addr() -> std::io::Result<std::net::SocketAddr> {
    use std::net::ToSocketAddrs as _;

    let api_base = std::env::var("HSM_COMPANY_API_BASE")
        .or_else(|_| std::env::var("HSM_CONSOLE_URL"))
        .unwrap_or_else(|_| "http://127.0.0.1:3847".to_owned());
    let authority = api_base
        .strip_prefix("http://")
        .and_then(|value| value.split('/').next())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unsupported local Company OS API URL: {api_base}"),
            )
        })?;
    authority
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("Company OS API address did not resolve"))
}

/// One `GET /api/company/health`; true only on a 200. Bounded to ~1.5 s so
/// the launcher never hangs on a half-open port.
fn probe_company_os_health(health_addr: std::net::SocketAddr) -> bool {
    use std::io::{Read as _, Write as _};

    let Ok(mut stream) =
        std::net::TcpStream::connect_timeout(&health_addr, std::time::Duration::from_millis(500))
    else {
        return false;
    };
    let io_timeout = Some(std::time::Duration::from_secs(1));
    let _ = stream.set_read_timeout(io_timeout);
    let _ = stream.set_write_timeout(io_timeout);
    let request = format!(
        "GET /api/company/health HTTP/1.1\r\nHost: {health_addr}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = [0_u8; 64];
    let Ok(read) = stream.read(&mut response) else {
        return false;
    };
    let status = &response[..read];
    status.starts_with(b"HTTP/1.1 200") || status.starts_with(b"HTTP/1.0 200")
}

fn company_os_install_dir() -> std::path::PathBuf {
    std::env::var_os(COMPANY_OS_INSTALL_DIR_ENV)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            #[cfg(windows)]
            let home = std::env::var_os("USERPROFILE").expect("USERPROFILE not set");
            #[cfg(not(windows))]
            let home = std::env::var_os("HOME").expect("HOME not set");
            std::path::PathBuf::from(home).join(".hsm-ii")
        })
}

/// PATH for anything that must find Docker: the known install locations
/// first, then whatever the app inherited.
fn docker_search_path(inherited: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut entries: Vec<std::path::PathBuf> = DOCKER_SEARCH_DIRS
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    if let Some(inherited) = inherited {
        for entry in std::env::split_paths(inherited) {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    std::env::join_paths(entries).unwrap_or_default()
}

fn docker_binary(inherited: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    std::env::split_paths(&docker_search_path(inherited))
        .map(|dir| dir.join("docker"))
        .find(|candidate| candidate.is_file())
}

/// `bash install.sh --no-open --dir <install_dir> --telemetry on|off`: the
/// README's command with the browser step removed, because this app is the
/// window, and the consent answer this app already collected.
fn installer_command(
    installer: &std::path::Path,
    install_dir: &std::path::Path,
    telemetry: TelemetryChoice,
) -> std::process::Command {
    let mut command = std::process::Command::new("/bin/bash");
    command
        .arg(installer)
        .arg("--no-open")
        .arg("--dir")
        .arg(install_dir)
        .arg("--telemetry")
        .arg(telemetry.as_flag());
    command
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TelemetryChoice {
    Share,
    Keep,
}

impl TelemetryChoice {
    fn as_flag(self) -> &'static str {
        match self {
            Self::Share => "on",
            Self::Keep => "off",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "on" => Some(Self::Share),
            "off" => Some(Self::Keep),
            _ => None,
        }
    }
}

const TELEMETRY_CHOICE_FILE: &str = "telemetry-choice";

/// Ask once, remember the answer in the data directory. Any failure to ask
/// (no dialog tool, headless session) means "off": consent is never inferred.
fn telemetry_choice(data_dir: &std::path::Path) -> TelemetryChoice {
    let path = data_dir.join(TELEMETRY_CHOICE_FILE);
    if let Some(choice) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|value| TelemetryChoice::parse(&value))
    {
        return choice;
    }
    let choice = ask_telemetry_consent().unwrap_or(TelemetryChoice::Keep);
    if let Err(error) =
        std::fs::create_dir_all(data_dir).and_then(|()| std::fs::write(&path, choice.as_flag()))
    {
        tracing::warn!(error = %error, path = %path.display(), "could not record the telemetry choice");
    }
    choice
}

const TELEMETRY_CONSENT_TEXT: &str = "Share anonymous health telemetry with HSM-II?\n\n\
It sends the Company OS version, OS and architecture, a health heartbeat (Postgres up, \
worker status, run counts by status) and error counts. It never sends prompts, memory, \
tasks, or company data.\n\nYou can change this later with: bash install.sh --telemetry on|off";

/// `Some(choice)` only when a person answered; `None` when no dialog could be shown.
fn ask_telemetry_consent() -> Option<TelemetryChoice> {
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "button returned of (display dialog \"{}\" with title \"Company OS\" \
             buttons {{\"Don't share\", \"Share\"}} default button \"Don't share\" with icon note)",
            TELEMETRY_CONSENT_TEXT.replace('"', "\\\"")
        );
        let output = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .output()
            .ok()?;
        return match String::from_utf8_lossy(&output.stdout).trim() {
            "Share" => Some(TelemetryChoice::Share),
            "Don't share" => Some(TelemetryChoice::Keep),
            _ => None,
        };
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::process::Command::new("zenity")
            .args([
                "--question",
                "--title",
                "Company OS",
                "--ok-label",
                "Share",
                "--cancel-label",
                "Don't share",
                "--text",
                TELEMETRY_CONSENT_TEXT,
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok()?;
        return Some(if status.success() {
            TelemetryChoice::Share
        } else {
            TelemetryChoice::Keep
        });
    }
    #[allow(unreachable_code)]
    None
}

/// Prefer the stack installer inside the signed application bundle. An
/// explicit URL remains a development/managed override; a source build with
/// no bundle falls back to the published installer.
fn resolve_company_os_installer(data_dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    if std::env::var(COMPANY_OS_INSTALLER_URL_ENV)
        .ok()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return fetch_company_os_installer(data_dir);
    }
    if let Ok(executable) = std::env::current_exe() {
        let resources = executable
            .parent()
            .and_then(std::path::Path::parent)
            .map(|contents| {
                contents
                    .join("Resources")
                    .join(COMPANY_OS_BUNDLED_STACK_DIR)
            });
        if let Some(resources) = resources {
            if let Some(installer) = bundled_company_os_installer_for(&executable) {
                tracing::info!(installer = %installer.display(), "using the signed bundled Company OS installer");
                return Ok(installer);
            }
            if resources.exists() {
                return Err(format!(
                    "the signed Company OS bundle is incomplete: {} is missing install.sh or docker-compose.company-os.yml. Reinstall Company OS from the verified disk image.",
                    resources.display()
                ));
            }
        }
    }
    fetch_company_os_installer(data_dir)
}

fn bundled_company_os_installer_for(executable: &std::path::Path) -> Option<std::path::PathBuf> {
    let resources = executable
        .parent()?
        .parent()?
        .join("Resources")
        .join(COMPANY_OS_BUNDLED_STACK_DIR);
    let installer = resources.join("install.sh");
    let compose = resources.join("docker-compose.company-os.yml");
    (installer.is_file() && compose.is_file()).then_some(installer)
}

/// Download the published installer into the data directory (atomic rename),
/// falling back to the previously downloaded copy when offline. This path is
/// for source builds or an explicit managed override, not packaged releases.
fn fetch_company_os_installer(data_dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let url = std::env::var(COMPANY_OS_INSTALLER_URL_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| COMPANY_OS_INSTALLER_URL.to_owned());
    let dir = data_dir.join("installer");
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let target = dir.join("install.sh");
    let staging = dir.join("install.sh.download");
    let downloaded = std::process::Command::new("/usr/bin/curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--tlsv1.2",
        ])
        .arg(&url)
        .arg("--output")
        .arg(&staging)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if downloaded {
        std::fs::rename(&staging, &target)
            .map_err(|error| format!("could not place {}: {error}", target.display()))?;
        tracing::info!(%url, installer = %target.display(), "Company OS installer downloaded");
    } else {
        let _ = std::fs::remove_file(&staging);
        if target.is_file() {
            tracing::warn!(%url, "installer download failed; using the previous copy");
        } else {
            return Err(format!(
                "could not download the Company OS installer from {url} and no previous copy \
                 exists in {}. Check the network connection and try again.",
                dir.display()
            ));
        }
    }
    Ok(target)
}

fn company_os_allow_degraded_value(existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    existing.unwrap_or_else(|| std::ffi::OsString::from("1"))
}

fn apply_company_os_launcher_environment(
    command: &mut std::process::Command,
    root: &std::path::Path,
    log_path: &std::path::Path,
) {
    // The headed desktop needs the Company OS API to authorize brokered ACP
    // runs even when its separate default native worker has no cloud key. Let
    // the API/UI boot in the documented degraded mode; the provider broker
    // still authenticates the selected model and remains the execution gate.
    command
        .env("HSMII_HOME", root)
        .env("HSM_AGENTCHAT_STACK_LOG", log_path)
        // Finder-launched builds inherit the user's Cargo config, whose
        // machine-wide sccache wrapper is not usable by the desktop sandbox.
        // The Company OS launcher must be able to compile its existing local
        // hsm_console binary without relying on that optional cache.
        .env("RUSTC_WRAPPER", "")
        .env(
            COMPANY_OS_ALLOW_DEGRADED_ENV,
            company_os_allow_degraded_value(std::env::var_os(COMPANY_OS_ALLOW_DEGRADED_ENV)),
        )
        .env(
            COMPANY_OS_SKIP_BUILD_ENV,
            company_os_skip_build_value(std::env::var_os(COMPANY_OS_SKIP_BUILD_ENV)),
        );
    command.env(
        COMPANY_OS_AUTO_MIGRATE_ENV,
        company_os_auto_migrate_value(std::env::var_os(COMPANY_OS_AUTO_MIGRATE_ENV)),
    );
    command.env(
        COMPANY_OS_WAIT_SECS_ENV,
        company_os_wait_secs_value(std::env::var_os(COMPANY_OS_WAIT_SECS_ENV)),
    );
    command.env(
        COMPANY_OS_RTK_MODE_ENV,
        company_os_rtk_mode_value(std::env::var_os(COMPANY_OS_RTK_MODE_ENV)),
    );
    if let Some(rtk) = company_os_rtk_binary_value(
        std::env::var_os(COMPANY_OS_RTK_BIN_ENV),
        std::env::current_exe().ok().as_deref(),
    ) {
        command.env(COMPANY_OS_RTK_BIN_ENV, rtk);
    }
    command.env(
        COMPANY_OS_RTK_RECALL_DB_ENV,
        company_os_rtk_recall_db_value(
            std::env::var_os(COMPANY_OS_RTK_RECALL_DB_ENV),
            &dirs_data_dir(),
        ),
    );
    if let Some(target_dir) = company_os_runtime_target_value(
        std::env::var_os("CARGO_TARGET_DIR"),
        &dirs_data_dir(),
        bundled_company_os_root().is_some(),
    ) {
        command.env("CARGO_TARGET_DIR", target_dir);
    }
}

fn company_os_auto_migrate_value(existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    existing.unwrap_or_else(|| std::ffi::OsString::from("0"))
}

fn company_os_skip_build_value(existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    // Installation is the build boundary. Finder launches must reuse the
    // verified runtime instead of compiling a large Rust workspace on every
    // open; developers can explicitly set 0 when they want rebuild behavior.
    existing.unwrap_or_else(|| std::ffi::OsString::from("1"))
}

fn company_os_runtime_target_value(
    existing: Option<std::ffi::OsString>,
    data_dir: &std::path::Path,
    installed_bundle: bool,
) -> Option<std::ffi::OsString> {
    if existing.is_some() {
        return existing;
    }
    if !installed_bundle {
        return None;
    }
    let target_dir = data_dir.join("runtime-target");
    let console = target_dir.join("debug/hsm_console");
    console.is_file().then(|| target_dir.into_os_string())
}

fn company_os_wait_secs_value(existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    // Building belongs to installation, before the app is opened. Once Zeron
    // owns startup it gives the managed runtime the same bounded 30-second
    // readiness window as `company-os up`; callers may still opt into a
    // longer operational timeout explicitly.
    existing.unwrap_or_else(|| std::ffi::OsString::from("30"))
}

fn company_os_rtk_mode_value(existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    existing.unwrap_or_else(|| std::ffi::OsString::from("auto"))
}

fn company_os_rtk_binary_value(
    existing: Option<std::ffi::OsString>,
    executable: Option<&std::path::Path>,
) -> Option<std::ffi::OsString> {
    if existing.as_ref().is_some_and(|value| !value.is_empty()) {
        return existing;
    }
    let executable = executable?;
    let executable_dir = executable.parent()?;
    let candidates = [
        executable_dir.parent()?.join("Resources/bin/rtk"),
        executable_dir.parent()?.join("lib/company-os-desktop/rtk"),
        // Linux packages install rtk beside the binary in app/<version>/.
        executable_dir.join("rtk"),
    ];
    candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .map(std::path::PathBuf::into_os_string)
}

fn company_os_rtk_recall_db_value(
    existing: Option<std::ffi::OsString>,
    data_dir: &std::path::Path,
) -> std::ffi::OsString {
    existing.unwrap_or_else(|| data_dir.join("rtk/recall.db").into_os_string())
}

impl Drop for CompanyOsStack {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn company_os_root() -> Option<std::path::PathBuf> {
    if let Some(root) = std::env::var_os("HSMII_HOME").map(std::path::PathBuf::from) {
        return root_has_launcher(&root).then_some(root);
    }

    for root in [bundled_company_os_root(), compiled_company_os_root()]
        .into_iter()
        .flatten()
    {
        if root_has_launcher(&root) {
            return Some(root);
        }
    }
    None
}

fn root_has_launcher(root: &std::path::Path) -> bool {
    root.join(COMPANY_OS_LAUNCHER).is_file()
}

fn compiled_company_os_root() -> Option<std::path::PathBuf> {
    source_root_for_manifest(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn source_root_for_manifest(manifest: &std::path::Path) -> Option<std::path::PathBuf> {
    manifest
        .ancestors()
        .nth(4)
        .map(std::path::Path::to_path_buf)
}

fn bundled_company_os_root() -> Option<std::path::PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let pointer = executable
        .parent()?
        .parent()?
        .join("Resources")
        .join("hsmii-home");
    let root = std::fs::read_to_string(pointer).ok()?;
    let root = root.trim();
    (!root.is_empty()).then(|| std::path::PathBuf::from(root))
}

fn seed_company_os_home(root: &std::path::Path) {
    if std::env::var_os("HSMII_HOME").is_none() {
        // SAFETY: called from main before `run_app` starts UI/runtime threads.
        unsafe {
            std::env::set_var("HSMII_HOME", root);
        }
    }
}

/// Readiness probes run from the headed desktop process, not from the
/// launcher child. Keep them on the same verified Cargo target as the managed
/// Company OS API so a cold installed start does not rebuild the command
/// runner in the repository target (or race the picker timeout). An explicit
/// operator target remains authoritative for source/development launches.
fn seed_company_os_runtime_target() {
    if std::env::var_os("CARGO_TARGET_DIR").is_some() {
        return;
    }
    let Some(target_dir) = company_os_runtime_target_value(
        None,
        &dirs_data_dir(),
        bundled_company_os_root().is_some(),
    ) else {
        return;
    };
    // SAFETY: called from main before `run_app` starts UI/runtime threads.
    unsafe {
        std::env::set_var("CARGO_TARGET_DIR", target_dir);
    }
}

fn company_os_stack_log_path() -> std::path::PathBuf {
    std::env::var_os("HSM_AGENTCHAT_STACK_LOG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dirs_data_dir().join("logs/company-os-agentchat.log"))
}

fn launcher_stdio(log_path: &std::path::Path) -> (std::process::Stdio, std::process::Stdio) {
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path);
    match file {
        Ok(file) => {
            let stderr = file.try_clone().ok().map(std::process::Stdio::from);
            let stdout = std::process::Stdio::from(file);
            (stdout, stderr.unwrap_or_else(std::process::Stdio::null))
        }
        Err(error) => {
            tracing::warn!(error = %error, log = %log_path.display(), "Company OS launcher log unavailable");
            (std::process::Stdio::null(), std::process::Stdio::null())
        }
    }
}

#[cfg(windows)]
fn dirs_data_dir() -> std::path::PathBuf {
    paths::data_dir()
}

#[cfg(not(windows))]
fn dirs_data_dir() -> std::path::PathBuf {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME not set"));
    let dir = home.join(".company-os-desktop");
    // One-shot fork migration. The imported content remains viewport/session
    // cache; it never becomes Company OS business truth.
    if !dir.exists() {
        let old = home.join(".zeron");
        if old.exists() && std::fs::rename(&old, &dir).is_ok() {
            eprintln!("migrated data dir {} -> {}", old.display(), dir.display());
        }
    }
    dir
}
/// `zeron sync`: dial the running engine's IPC and print per-room sync state.
/// The introspection surface every 2026-08 incident was missing — "is this
/// device's workspace room actually receiving?" as a one-liner.
async fn sync_cli(ipc_port: u16, data_dir: &std::path::Path) -> anyhow::Result<()> {
    let client = zeron_rpc::auth::connect_engine_ws(
        &format!("ws://127.0.0.1:{ipc_port}"),
        data_dir,
    )
    .await
    .map_err(|e| {
        anyhow::anyhow!(
            "no engine listening on 127.0.0.1:{ipc_port} ({e}) — is Company OS Desktop running?"
        )
    })?;
    let status = client
        .call(zeron_rpc::methods::SYNC_STATUS, serde_json::json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("SyncStatus failed: {e}"))?;
    let now = status.get("nowMs").and_then(|v| v.as_i64()).unwrap_or(0);
    let age = |ms: i64| -> String {
        if ms <= 0 {
            return "never".into();
        }
        let s = (now - ms).max(0) / 1000;
        if s >= 3600 {
            format!("{}h{}m ago", s / 3600, (s % 3600) / 60)
        } else if s >= 60 {
            format!("{}m{}s ago", s / 60, s % 60)
        } else {
            format!("{s}s ago")
        }
    };
    let room_line = |room: Option<&serde_json::Value>| -> String {
        let Some(room) = room else {
            return "no room (dialing or edge-less)".into();
        };
        let get = |k: &str| room.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
        // REJECTED is loud and only shown when nonzero: rejected writes with
        // a fresh-looking room is exactly the latched-session wedge
        // (2026-08-04) this readout previously masked.
        let rejected = get("rejected");
        format!(
            "{} pushed {} · acked {} · rejoins {} probes {} resyncs {} drops {}{}",
            if room.get("connected").and_then(|v| v.as_bool()) == Some(true) {
                "connected ·"
            } else {
                "DISCONNECTED ·"
            },
            age(get("lastPushedMs")),
            age(get("lastAckMs")),
            get("rejoins"),
            get("probes"),
            get("fullResyncs"),
            get("disconnects"),
            if rejected > 0 {
                format!(" REJECTED {rejected}")
            } else {
                String::new()
            },
        )
    };
    println!(
        "Device:    {}",
        status
            .get("deviceId")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
    );
    println!(
        "Workspace: {}",
        room_line(status.get("workspace").filter(|v| !v.is_null()))
    );
    let chats = status
        .get("chats")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if chats.is_empty() {
        println!("Chats:     none open");
    }
    // Chat rooms speak chat2: cursor/head tell "am I caught up?", pending
    // tells "did my writes leave?", resets/rejected are the loud tells.
    let chat_line = |room: Option<&serde_json::Value>| -> String {
        let Some(room) = room else {
            return "no room (dialing or edge-less)".into();
        };
        let get = |k: &str| room.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        let resets = get("serverResets");
        let rejected = get("rejected");
        format!(
            "{} cursor {}/{} · pending {} · rows {} ({}KB) · rejoins {} drops {}{}{}",
            if room.get("connected").and_then(|v| v.as_bool()) == Some(true) {
                "connected ·"
            } else {
                "DISCONNECTED ·"
            },
            get("cursor"),
            get("headSeq"),
            get("pendingPushes"),
            get("rowCount"),
            get("rowBytes") / 1024,
            get("rejoins"),
            get("disconnects"),
            if resets > 0 {
                format!(" RESETS {resets}")
            } else {
                String::new()
            },
            if rejected > 0 {
                format!(" REJECTED {rejected}")
            } else {
                String::new()
            },
        )
    };
    for chat in &chats {
        println!(
            "Chat {}: {}",
            chat.get("chatId")
                .and_then(|v| v.as_str())
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("?"),
            chat_line(chat.get("room").filter(|v| !v.is_null()))
        );
    }
    Ok(())
}

/// `{data_dir}/logs/zeron-{mode}.log`, previous launch preserved as `.old`.
/// Headed and headless are separate files so an embedded-engine app and a
/// daemon on the same machine never interleave writes.
///
/// The returned file holds an exclusive `flock` for the process lifetime:
/// rotate-on-launch is only safe when nothing is still WRITING the current
/// file. On 2026-08-04 a dev build launched twice next to the running
/// installed app — the first rename put the daemon's live log at `.old`, the
/// second unlinked it entirely, and the daemon spent the rest of the incident
/// logging to an orphaned inode (an entire day of sync diagnostics gone at
/// the exact moment they were needed). A launch that finds the canonical file
/// locked logs to `zeron-{mode}.{pid}.log` instead; the next lock-holding
/// launch sweeps pid-suffixed files older than a week.
fn open_log_file(mode: &str) -> Option<std::fs::File> {
    let dir = paths::data_dir().join("logs");
    open_log_file_in(&dir, mode)
}

/// Dir-parameterized body of [`open_log_file`] (unit-testable without env).
fn open_log_file_in(dir: &std::path::Path, mode: &str) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("company-os-{mode}.log"));
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // Probe the CURRENT inode for a live writer before touching it.
        let preexisting = path.exists();
        let existing = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .ok()?;
        let rc = unsafe { libc::flock(existing.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            // A live process owns the canonical log — leave it alone.
            return std::fs::File::create(
                dir.join(format!("company-os-{mode}.{}.log", std::process::id())),
            )
            .ok();
        }
        // No live writer: rotate, create fresh, and lock it as ours. (The
        // probe's flock dies with `existing`; a first-ever launch has nothing
        // to rotate — the probe itself created the empty file.)
        drop(existing);
        if preexisting {
            let _ = std::fs::rename(&path, dir.join(format!("company-os-{mode}.log.old")));
        }
        let file = std::fs::File::create(&path).ok()?;
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        sweep_stale_pid_logs(dir, mode);
        Some(file)
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::rename(&path, dir.join(format!("company-os-{mode}.log.old")));
        std::fs::File::create(&path).ok()
    }
}

#[cfg(all(test, unix))]
mod log_file_tests {
    use super::open_log_file_in;

    #[test]
    fn second_launch_never_rotates_a_live_processes_log() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        // First launch owns the canonical file and keeps writing.
        let first = open_log_file_in(dir, "headed").expect("first log");
        assert!(dir.join("company-os-headed.log").is_file());
        // Second launch while the first is alive: canonical file untouched,
        // pid-suffixed overflow file instead (the 2026-08-04 clobber).
        let second = open_log_file_in(dir, "headed").expect("second log");
        let pid_path = dir.join(format!("company-os-headed.{}.log", std::process::id()));
        assert!(pid_path.is_file(), "expected pid-suffixed overflow log");
        assert!(
            !dir.join("company-os-headed.log.old").exists(),
            "live canonical log must not be rotated away"
        );
        drop(second);
        // After the owner exits, a fresh launch rotates normally.
        drop(first);
        let third = open_log_file_in(dir, "headed").expect("third log");
        assert!(
            dir.join("company-os-headed.log.old").is_file(),
            "rotation resumes"
        );
        drop(third);
    }
}

#[cfg(test)]
mod company_os_launcher_tests {
    use super::{
        COMPANY_OS_INSTALL_DIR_ENV, CompanyOsStack, CompanyOsStackMode, TELEMETRY_CHOICE_FILE,
        TelemetryChoice, apply_company_os_launcher_environment, bundled_company_os_installer_for,
        company_os_allow_degraded_value, company_os_auto_migrate_value, company_os_install_dir,
        company_os_rtk_binary_value, company_os_rtk_mode_value, company_os_rtk_recall_db_value,
        company_os_runtime_target_value, company_os_skip_build_value, company_os_wait_secs_value,
        docker_search_path, harness_from_selection, installer_command, probe_company_os_health,
        root_has_launcher, source_root_for_manifest, telemetry_choice,
    };
    use clap::Parser as _;

    #[test]
    fn repeat_install_flag_is_accepted_by_the_cli() {
        assert!(matches!(
            super::Cli::try_parse_from(["company-os-desktop", "daemon", "install", "--if-changed"]),
            Ok(super::Cli {
                command: Some(super::Command::Daemon {
                    command: super::DaemonCommand::Install { if_changed: true }
                }),
                ..
            })
        ));
    }

    #[test]
    fn customer_harness_selection_accepts_only_company_os_broker_adapters() {
        for (selection, expected) in [
            (Some("company-os"), zeron_engine::HarnessId::CompanyOs),
            (Some("claude-code"), zeron_engine::HarnessId::ClaudeCode),
            (Some("codex"), zeron_engine::HarnessId::Codex),
            (Some("pi"), zeron_engine::HarnessId::Pi),
            (Some("omp"), zeron_engine::HarnessId::Omp),
            (Some("openrouter"), zeron_engine::HarnessId::OpenRouter),
        ] {
            assert_eq!(harness_from_selection(selection), expected);
        }
        for forbidden in ["mock", "cursor", "grok", "hermes", "local", "ollama"] {
            assert_eq!(
                harness_from_selection(Some(forbidden)),
                zeron_engine::HarnessId::CompanyOs,
                "{forbidden} must not bypass Company OS"
            );
        }
    }

    #[test]
    fn desktop_defaults_to_api_only_startup_without_overriding_explicit_strictness() {
        assert_eq!(
            company_os_allow_degraded_value(None),
            std::ffi::OsString::from("1")
        );
        assert_eq!(
            company_os_allow_degraded_value(Some(std::ffi::OsString::from("0"))),
            std::ffi::OsString::from("0")
        );
    }

    #[test]
    fn desktop_launcher_disables_the_optional_cargo_wrapper() {
        let mut command = std::process::Command::new("/bin/true");
        apply_company_os_launcher_environment(
            &mut command,
            std::path::Path::new("/tmp/company-os-root"),
            std::path::Path::new("/tmp/company-os-stack.log"),
        );
        let wrapper = command
            .get_envs()
            .find(|(name, _)| *name == std::ffi::OsStr::new("RUSTC_WRAPPER"))
            .and_then(|(_, value)| value);
        assert_eq!(wrapper, Some(std::ffi::OsStr::new("")));
    }

    #[test]
    fn desktop_launcher_reuses_the_verified_console_binary() {
        let mut command = std::process::Command::new("/bin/true");
        apply_company_os_launcher_environment(
            &mut command,
            std::path::Path::new("/tmp/company-os-root"),
            std::path::Path::new("/tmp/company-os-stack.log"),
        );
        let skip_build = command
            .get_envs()
            .find(|(name, _)| *name == std::ffi::OsStr::new("HSM_COMPANY_OS_SKIP_BUILD"))
            .and_then(|(_, value)| value);
        assert_eq!(skip_build, Some(std::ffi::OsStr::new("1")));
        assert_eq!(
            company_os_skip_build_value(Some(std::ffi::OsString::from("0"))),
            std::ffi::OsString::from("0")
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_launcher_prefers_a_durable_managed_runtime() {
        use std::os::unix::fs::PermissionsExt as _;

        let data_dir = tempfile::tempdir().expect("desktop data dir");
        let target_dir = data_dir.path().join("runtime-target");
        let console = target_dir.join("debug/hsm_console");
        std::fs::create_dir_all(console.parent().expect("runtime parent"))
            .expect("runtime directory");
        std::fs::write(&console, b"verified runtime fixture").expect("runtime fixture");
        std::fs::set_permissions(&console, std::fs::Permissions::from_mode(0o755))
            .expect("runtime permissions");

        assert_eq!(
            company_os_runtime_target_value(None, data_dir.path(), true),
            Some(target_dir.into_os_string())
        );
    }

    #[test]
    fn desktop_does_not_auto_apply_unpublished_database_migrations() {
        assert_eq!(
            company_os_auto_migrate_value(None),
            std::ffi::OsString::from("0")
        );
        assert_eq!(
            company_os_auto_migrate_value(Some(std::ffi::OsString::from("1"))),
            std::ffi::OsString::from("1")
        );
    }

    #[test]
    fn desktop_uses_the_golden_path_readiness_timeout() {
        assert_eq!(
            company_os_wait_secs_value(None),
            std::ffi::OsString::from("30")
        );
        assert_eq!(
            company_os_wait_secs_value(Some(std::ffi::OsString::from("12"))),
            std::ffi::OsString::from("12")
        );
    }

    #[test]
    fn desktop_launcher_uses_bundled_rtk_without_overriding_operator_configuration() {
        let bundle = tempfile::tempdir().expect("app bundle fixture");
        let executable = bundle.path().join("Contents/MacOS/company-os-desktop");
        let rtk = bundle.path().join("Contents/Resources/bin/rtk");
        std::fs::create_dir_all(executable.parent().expect("executable parent"))
            .expect("macos directory");
        std::fs::create_dir_all(rtk.parent().expect("rtk parent"))
            .expect("resources bin directory");
        std::fs::write(&rtk, b"rtk fixture").expect("rtk fixture");

        assert_eq!(
            company_os_rtk_binary_value(None, Some(&executable)).map(std::path::PathBuf::from),
            Some(rtk)
        );
        assert_eq!(
            company_os_rtk_binary_value(
                Some(std::ffi::OsString::from("/operator/rtk")),
                Some(&executable),
            ),
            Some(std::ffi::OsString::from("/operator/rtk"))
        );
        assert_eq!(
            company_os_rtk_mode_value(None),
            std::ffi::OsString::from("auto")
        );
        assert_eq!(
            company_os_rtk_mode_value(Some(std::ffi::OsString::from("disabled"))),
            std::ffi::OsString::from("disabled")
        );
        assert_eq!(
            std::path::PathBuf::from(company_os_rtk_recall_db_value(
                None,
                std::path::Path::new("/private/data"),
            )),
            std::path::Path::new("/private/data/rtk/recall.db")
        );
    }

    #[test]
    fn linux_package_rtk_beside_the_binary_is_found() {
        let app = tempfile::tempdir().expect("linux app fixture");
        let version_dir = app.path().join("app/0.1.0");
        let executable = version_dir.join("company-os-desktop");
        let rtk = version_dir.join("rtk");
        std::fs::create_dir_all(&version_dir).expect("version directory");
        std::fs::write(&rtk, b"rtk fixture").expect("rtk fixture");

        assert_eq!(
            company_os_rtk_binary_value(None, Some(&executable)).map(std::path::PathBuf::from),
            Some(rtk)
        );
    }

    #[test]
    fn source_build_resolves_the_company_os_launcher() {
        // The standalone desktop checkout has no surrounding HSM-II tree.
        let checkout = tempfile::tempdir().expect("source checkout");
        let manifest = checkout.path().join("native/company-os-desktop/apps/zeron");
        std::fs::create_dir_all(&manifest).unwrap();
        std::fs::create_dir(checkout.path().join("scripts")).unwrap();
        std::fs::write(checkout.path().join("scripts/company-os"), b"#!/bin/sh\n").unwrap();

        let root = source_root_for_manifest(&manifest).expect("desktop source root");
        assert_eq!(root, checkout.path());
        assert!(root_has_launcher(&root), "missing scripts/company-os");
    }

    #[test]
    fn launcher_probe_rejects_an_unrelated_directory() {
        let root = tempfile::tempdir().expect("temporary root");
        assert!(!root_has_launcher(root.path()));
    }

    #[cfg(unix)]
    #[test]
    fn explicit_app_quit_stops_the_managed_launcher_child() {
        let child = std::process::Command::new("/bin/bash")
            .arg("-c")
            .arg("trap 'exit 0' TERM; while :; do sleep 1; done")
            .spawn()
            .expect("managed launcher fixture");
        let pid = child.id();
        let stack = CompanyOsStack::from_child_for_test(child);

        stack.shutdown();

        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
        assert!(!alive, "managed launcher survived explicit app quit");
    }

    #[test]
    fn attached_mode_readiness_needs_no_child() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("health listener");
        let health_addr = listener.local_addr().expect("health address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("health probe");
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).expect("health request");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .expect("health response");
        });
        let stack = CompanyOsStack {
            child: std::sync::Mutex::new(None),
            mode: CompanyOsStackMode::Attached,
        };

        stack
            .wait_for_readiness_at(health_addr, std::time::Duration::from_secs(2))
            .expect("attached readiness");
        stack.shutdown();
        server.join().expect("health server");
    }

    #[test]
    fn health_probe_rejects_a_closed_port_and_a_non_200() {
        use std::io::{Read as _, Write as _};

        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let closed_addr = closed.local_addr().expect("address");
        drop(closed);
        assert!(!probe_company_os_health(closed_addr));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("health listener");
        let health_addr = listener.local_addr().expect("health address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("health probe");
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).expect("health request");
            stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                .expect("health response");
        });
        assert!(!probe_company_os_health(health_addr));
        server.join().expect("health server");
    }

    #[test]
    fn installer_command_runs_the_published_installer_without_a_browser() {
        let command = installer_command(
            std::path::Path::new("/tmp/data/installer/install.sh"),
            std::path::Path::new("/home/someone/.hsm-ii"),
            TelemetryChoice::Keep,
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(command.get_program(), "/bin/bash");
        assert_eq!(
            args,
            [
                "/tmp/data/installer/install.sh",
                "--no-open",
                "--dir",
                "/home/someone/.hsm-ii",
                "--telemetry",
                "off"
            ]
        );
    }

    #[test]
    fn packaged_app_prefers_the_signed_bundled_stack_installer() {
        let bundle = tempfile::tempdir().expect("app bundle fixture");
        let executable = bundle.path().join("Contents/MacOS/company-os-desktop");
        let stack = bundle.path().join("Contents/Resources/company-os-stack");
        std::fs::create_dir_all(executable.parent().expect("executable parent"))
            .expect("macos directory");
        std::fs::create_dir_all(&stack).expect("stack resources");
        std::fs::write(stack.join("install.sh"), b"#!/bin/bash\n").expect("installer");
        std::fs::write(
            stack.join("docker-compose.company-os.yml"),
            b"services: {}\n",
        )
        .expect("compose file");

        assert_eq!(
            bundled_company_os_installer_for(&executable),
            Some(stack.join("install.sh")),
            "the packaged customer path must execute the installer covered by the app signature"
        );

        std::fs::remove_file(stack.join("docker-compose.company-os.yml"))
            .expect("remove required resource");
        assert_eq!(
            bundled_company_os_installer_for(&executable),
            None,
            "a partial bundle must fail closed instead of executing an installer without its stack definition"
        );
    }

    #[test]
    fn recorded_telemetry_choice_is_reused_without_asking() {
        let dir = tempfile::tempdir().expect("data dir");
        std::fs::write(dir.path().join(TELEMETRY_CHOICE_FILE), "on\n").expect("choice file");
        assert_eq!(telemetry_choice(dir.path()), TelemetryChoice::Share);
        assert_eq!(TelemetryChoice::parse("garbage"), None);
        assert_eq!(TelemetryChoice::Keep.as_flag(), "off");
    }

    #[test]
    fn docker_search_path_prepends_known_locations_once() {
        let inherited = std::env::join_paths(["/usr/bin", "/custom/bin"]).unwrap();
        let joined = docker_search_path(Some(&inherited));
        let entries: Vec<std::path::PathBuf> = std::env::split_paths(&joined).collect();
        assert_eq!(entries[0], std::path::Path::new("/usr/local/bin"));
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.as_path() == std::path::Path::new("/usr/bin"))
                .count(),
            1,
            "inherited entries already in the known list must not repeat"
        );
        assert!(entries.contains(&std::path::PathBuf::from("/custom/bin")));
    }

    #[test]
    fn install_dir_defaults_to_the_installer_default() {
        let dir = company_os_install_dir();
        assert!(dir.ends_with(".hsm-ii") || std::env::var_os(COMPANY_OS_INSTALL_DIR_ENV).is_some());
    }

    #[test]
    fn launcher_readiness_blocks_the_window_until_health_is_ready() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("health listener");
        let health_addr = listener.local_addr().expect("health address");
        let server = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let (mut stream, _) = listener.accept().expect("health probe");
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).expect("health request");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .expect("health response");
        });
        #[cfg(unix)]
        let child = std::process::Command::new("/bin/sleep").arg("5").spawn();
        #[cfg(windows)]
        let child = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 5"])
            .spawn();
        let child = child.expect("readiness launcher fixture");
        let stack = CompanyOsStack::from_child_for_test(child);
        let started = std::time::Instant::now();

        stack
            .wait_for_readiness_at(health_addr, std::time::Duration::from_secs(2))
            .expect("readiness health wait");

        assert!(
            started.elapsed() >= std::time::Duration::from_millis(100),
            "window readiness returned before the health endpoint was ready"
        );
        let launcher_still_running = stack
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
        assert!(
            launcher_still_running,
            "readiness must not wait for the supervisor to exit"
        );

        stack.shutdown();
        server.join().expect("health server");
    }
}

/// Delete `zeron-{mode}.{pid}.log` overflow files older than a week — they
/// only exist when a second instance raced a live one for the canonical log.
#[cfg(unix)]
fn sweep_stale_pid_logs(dir: &std::path::Path, mode: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("company-os-{mode}.");
    let week = std::time::Duration::from_secs(7 * 24 * 60 * 60);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(middle) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".log"))
        else {
            continue;
        };
        if !middle.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > week);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
