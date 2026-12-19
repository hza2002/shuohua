pub mod app;
pub mod completions;
pub mod config_template;
pub mod doctor;
pub mod report;
pub mod service;

use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "shuo", version, about = "macOS voice input assistant")]
pub struct Cli {
    /// Run the long-lived daemon process.
    #[arg(long, hide = true)]
    pub daemon: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Doctor(doctor::DoctorArgs),
    Report(report::ReportArgs),
    /// Generate reference config templates from the built-in registry.
    ConfigTemplate(config_template::ConfigTemplateArgs),
    /// Generate shell completion scripts.
    Completions(completions::CompletionsArgs),
    #[command(subcommand)]
    Service(service::ServiceCommand),
    Update(app::UpdateArgs),
    Version,
}

pub fn parse() -> Cli {
    init_i18n_for_cli();
    let mut matches = localized_command().get_matches();
    Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|e| e.exit())
}

pub fn run_command(command: Command) -> Result<()> {
    init_i18n_for_cli();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("create CLI runtime")?;
    runtime.block_on(dispatch(command))
}

async fn dispatch(command: Command) -> Result<()> {
    match command {
        Command::Doctor(args) => doctor::run(args).await,
        Command::Report(args) => report::run(args),
        Command::ConfigTemplate(args) => config_template::run(args),
        Command::Completions(args) => completions::run(args),
        Command::Service(command) => service::run(command).await,
        Command::Update(args) => app::update(args).await,
        Command::Version => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    }
}

fn init_i18n_for_cli() {
    let language = crate::config::load_from(&crate::config::default_path())
        .map(|cfg| cfg.ui.language)
        .unwrap_or_else(|_| "auto".to_string());
    crate::i18n::init(&language);
}

fn format_duration(ms: u64) -> String {
    let secs = ms / 1000;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h{m}m{s}s")
    } else if m > 0 {
        format!("{m}m{s}s")
    } else {
        format!("{s}s")
    }
}

fn localized_command() -> clap::Command {
    let mut command = Cli::command().about(crate::t!("cli.help.about"));
    for (name, args) in [
        ("doctor", &["runtime", "apple_capture_smoke"][..]),
        ("config-template", &["out", "lang"]),
        ("report", &["recording", "out"]),
        ("completions", &["shell"]),
        ("service", &[]),
        ("update", &["check", "allow_major"]),
        ("version", &[]),
    ] {
        let prefix = format!("cli.help.{}", name.replace('-', "_"));
        command = command.mut_subcommand(name, |cmd| {
            let mut cmd = cmd.about(crate::t!(&format!("{prefix}.about")));
            for &key in args {
                cmd = cmd.mut_arg(key, |arg| arg.help(crate::t!(&format!("{prefix}.{key}"))));
            }
            if name == "service" {
                for action in ["install", "uninstall", "start", "stop", "restart", "status"] {
                    cmd = cmd.mut_subcommand(action, |sub| {
                        sub.about(crate::t!(&format!("{prefix}.{action}.about")))
                    });
                }
            }
            cmd
        });
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_flags_parse_runtime() {
        let cli = Cli::try_parse_from(["shuo", "doctor", "--runtime"]).unwrap();

        match cli.command {
            Some(Command::Doctor(args)) => {
                assert!(args.runtime);
            }
            other => panic!("expected doctor command, got {other:?}"),
        }
    }

    #[test]
    fn doctor_flags_parse_apple_capture_smoke() {
        let cli = Cli::try_parse_from(["shuo", "doctor", "--apple-capture-smoke"]).unwrap();

        match cli.command {
            Some(Command::Doctor(args)) => {
                assert!(args.apple_capture_smoke);
            }
            other => panic!("expected doctor command, got {other:?}"),
        }
    }

    #[test]
    fn completions_parse_shell() {
        let cli = Cli::try_parse_from(["shuo", "completions", "zsh"]).unwrap();

        match cli.command {
            Some(Command::Completions(args)) => {
                assert_eq!(args.shell, completions::Shell::Zsh);
            }
            other => panic!("expected completions command, got {other:?}"),
        }
    }

    #[test]
    fn service_subcommands_parse() {
        let cases = [
            ("install", service::ServiceCommand::Install),
            ("uninstall", service::ServiceCommand::Uninstall),
            ("start", service::ServiceCommand::Start),
            ("stop", service::ServiceCommand::Stop),
            ("restart", service::ServiceCommand::Restart),
            ("status", service::ServiceCommand::Status),
        ];

        for (name, expected) in cases {
            let cli = Cli::try_parse_from(["shuo", "service", name]).unwrap();
            match cli.command {
                Some(Command::Service(actual)) => assert_eq!(actual, expected),
                other => panic!("expected service {name}, got {other:?}"),
            }
        }
    }

    #[test]
    fn old_top_level_service_commands_are_removed() {
        for name in ["install", "uninstall", "start", "stop", "restart", "status"] {
            assert!(
                Cli::try_parse_from(["shuo", name]).is_err(),
                "{name} should no longer parse as a top-level service command"
            );
        }
    }

    #[test]
    fn update_parses_allow_major() {
        let cli = Cli::try_parse_from(["shuo", "update", "--allow-major"]).unwrap();

        match cli.command {
            Some(Command::Update(args)) => assert!(args.allow_major),
            other => panic!("expected update command, got {other:?}"),
        }
    }

    #[test]
    fn update_parses_check() {
        let cli = Cli::try_parse_from(["shuo", "update", "--check"]).unwrap();

        match cli.command {
            Some(Command::Update(args)) => assert!(args.check),
            other => panic!("expected update command, got {other:?}"),
        }
    }

    #[test]
    fn report_flags_parse_recording_and_out() {
        let cli = Cli::try_parse_from([
            "shuo",
            "report",
            "--recording",
            "01HXYZABCDEF0123456789ABCD",
            "--out",
            "/tmp/report.tar.gz",
        ])
        .unwrap();

        match cli.command {
            Some(Command::Report(args)) => {
                assert_eq!(
                    args.recording.as_deref(),
                    Some("01HXYZABCDEF0123456789ABCD")
                );
                assert_eq!(
                    args.out.as_deref(),
                    Some(std::path::Path::new("/tmp/report.tar.gz"))
                );
            }
            other => panic!("expected report command, got {other:?}"),
        }
    }

    #[test]
    fn report_rejects_runtime_and_include_history_flags() {
        assert!(Cli::try_parse_from(["shuo", "report", "--runtime"]).is_err());
        assert!(Cli::try_parse_from(["shuo", "report", "--include-history"]).is_err());
    }

    #[test]
    fn completions_generate_zsh_script() {
        crate::i18n::init("en-US");

        let mut out = Vec::new();
        completions::write(completions::Shell::Zsh, &mut out).unwrap();
        let script = String::from_utf8(out).unwrap();

        assert!(script.contains("#compdef shuo"), "{script}");
        assert!(script.contains("_shuo()"), "{script}");
    }

    #[test]
    fn doctor_rejects_removed_network_flag() {
        assert!(Cli::try_parse_from(["shuo", "doctor", "--network"]).is_err());
    }

    #[test]
    fn doctor_rejects_removed_full_flag() {
        assert!(Cli::try_parse_from(["shuo", "doctor", "--full"]).is_err());
    }

    #[test]
    fn cli_i18n_keys_are_available() {
        crate::i18n::init("en-US");

        assert_eq!(
            crate::i18n::tr("cli.service.started", &[("label", "x".to_string())]),
            "started x"
        );
    }

    #[test]
    fn help_uses_initialized_language() {
        crate::i18n::init("zh-CN");

        let err = localized_command()
            .try_get_matches_from(["shuo", "doctor", "--help"])
            .unwrap_err();
        let help = err.to_string();

        assert!(help.contains("检查本地环境和配置"), "{help}");
        assert!(
            help.contains("检查已配置的 ASR 和 LLM 组件运行路径"),
            "{help}"
        );

        let err = localized_command()
            .try_get_matches_from(["shuo", "--help"])
            .unwrap_err();
        let help = err.to_string();

        assert!(help.contains("管理后台服务"), "{help}");
        assert!(help.contains("生成 shell completion 脚本"), "{help}");
        assert!(help.contains("显示版本号"), "{help}");
    }
}
