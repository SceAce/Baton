//! Baton V1 command line entrypoint.

use baton::config::AppConfig;
use baton::demo;
use baton::engine::AppState;
use baton::http;
use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "baton",
    version,
    about = "Baton V1 — 本地 CTF 协作 Agent（Workflow / Executor / Observer / Probe / Fingerprint / Search / Dialogue）"
)]
struct Cli {
    /// 监听地址（默认 127.0.0.1:8787，可用 BATON_BIND 配置）
    #[arg(long)]
    bind: Option<String>,
    /// 数据目录（默认 ./baton-data，可用 BATON_DATA_DIR 配置）
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// TOML 配置文件路径（默认 ~/.config/baton/config.toml，可用 BATON_CONFIG 覆盖）
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// 显式启用离线确定性 Mock 主决策模型（真实模式绝不静默回退）
    #[arg(long)]
    mock: bool,
    /// 运行 M1 离线演示并退出（自动使用 Mock 与临时数据目录）
    #[arg(long)]
    demo: bool,
    /// 运行完整验收（M2 与 EC 用例）并退出
    #[arg(long)]
    acceptance: bool,
}

fn init_logging() {
    let filter = std::env::var("BATON_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info,baton=info".to_string());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_target(true)
        .with_ansi(false)
        .try_init();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() {
    init_logging();
    let cli = Cli::parse();

    if cli.demo {
        let code = match demo::run_m1_demo().await {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("M1 演示失败：{err}");
                1
            }
        };
        std::process::exit(code);
    }
    if cli.acceptance {
        let code = match demo::run_acceptance().await {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("验收运行失败：{err}");
                1
            }
        };
        std::process::exit(code);
    }

    let mut config = match AppConfig::try_load(cli.config) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("加载配置失败：{err}");
            std::process::exit(1);
        }
    };
    if let Some(bind) = cli.bind {
        config.bind = bind;
    }
    if let Some(dir) = cli.data_dir {
        config.data_dir = dir;
    }
    if cli.mock {
        config.enable_mock();
    }

    let workflow_mode = config.workflow.mode_label();
    let fingerprint_mode = config.fingerprint.mode_label();
    let search_mode = config.search.mode_label();
    let dialogue_mode = config.dialogue.mode_label();
    match AppState::start(config.clone(), None).await {
        Ok(state) => {
            state.ensure_embedding_service().await;
            let app = http::router(state.clone());
            let listener = match tokio::net::TcpListener::bind(&config.bind).await {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("无法绑定 {}：{err}", config.bind);
                    std::process::exit(1);
                }
            };
            let addr = listener
                .local_addr()
                .map(|addr| addr.to_string())
                .unwrap_or_else(|_| config.bind.clone());
            println!("Baton V1 已启动：http://{addr}");
            println!("数据目录：{}", config.data_dir.display());
            println!("配置文件：{}", config.config_file_path().display());
            println!(
                "模块模式：workflow={workflow_mode} fingerprint={fingerprint_mode} search={search_mode} dialogue={dialogue_mode}"
            );
            if !config.workflow.is_configured() {
                println!("提示：主决策模型未配置。可编辑配置文件、设置 BATON_WORKFLOW_* 环境变量，或显式使用 --mock 运行离线演示。");
            }
            let serve_result = axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_signal())
                .await;
            state.shutdown().await;
            if let Err(err) = serve_result {
                eprintln!("HTTP 服务异常退出：{err}");
                std::process::exit(1);
            }
        }
        Err(err) => {
            eprintln!("启动失败：{}", err.message);
            std::process::exit(1);
        }
    }
}
