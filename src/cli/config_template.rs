use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Args;

#[derive(Debug, Args)]
pub struct ConfigTemplateArgs {
    /// Directory to write generated templates into.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Comment language for generated templates: auto, en-US, zh-CN, zh-Hant, zh-TW, zh-HK, or pseudo.
    #[arg(long, default_value = "auto")]
    pub lang: String,
}

pub fn run(args: ConfigTemplateArgs) -> Result<()> {
    let out = args.out.unwrap_or_else(default_template_dir);
    let lang = template_lang(&args.lang);
    write_templates(&out, lang)?;
    println!(
        "{}",
        crate::i18n::tr(
            "cli.config_template.written",
            &[("path", out.display().to_string())]
        )
    );
    Ok(())
}

fn default_template_dir() -> PathBuf {
    crate::config::default_path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("templates")
}

fn template_lang(value: &str) -> crate::i18n::Lang {
    let configured = if value == "auto" {
        crate::config::load_from(&crate::config::default_path())
            .map(|cfg| cfg.ui.language)
            .unwrap_or_else(|_| "auto".to_string())
    } else {
        value.to_string()
    };
    crate::i18n::resolve_lang(&configured)
}

fn write_templates(out: &Path, lang: crate::i18n::Lang) -> Result<()> {
    std::fs::create_dir_all(out).with_context(|| create_dir_context(out))?;
    let templates = template_outputs(out, lang);
    let conflicts: Vec<_> = templates
        .iter()
        .filter(|(path, _)| path.exists())
        .map(|(path, _)| path.display().to_string())
        .collect();
    if !conflicts.is_empty() {
        anyhow::bail!(
            "{}\n{}",
            crate::i18n::tr("cli.config_template.refuse_overwrite", &[]),
            conflicts.join("\n")
        );
    }
    for (path, body) in templates {
        write_new_file(&path, body)?;
    }
    Ok(())
}

fn template_outputs(out: &Path, lang: crate::i18n::Lang) -> Vec<(PathBuf, String)> {
    crate::config::template::registry()
        .iter()
        .map(|template| {
            (
                out.join(template.path),
                crate::config::template::render_with_lang(template, lang),
            )
        })
        .chain(
            crate::config::template::theme_presets()
                .iter()
                .map(|preset| {
                    (
                        out.join(preset.path),
                        crate::config::template::render_theme_preset(preset),
                    )
                }),
        )
        .collect()
}

fn write_new_file(path: &Path, body: String) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| create_dir_context(parent))?;
    }
    std::fs::write(path, body).with_context(|| write_file_context(path))
}

fn create_dir_context(path: &Path) -> String {
    crate::i18n::tr(
        "cli.config_template.create_dir_failed",
        &[("path", path.display().to_string())],
    )
}

fn write_file_context(path: &Path) -> String {
    crate::i18n::tr(
        "cli.config_template.write_file_failed",
        &[("path", path.display().to_string())],
    )
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shuohua-template-export-{}",
            ulid::Ulid::generate()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_templates_from_registry_without_assets() {
        let dir = temp_dir();

        write_templates(&dir, crate::i18n::Lang::EnUS).unwrap();

        assert!(dir.join("config.toml").exists());
        assert!(dir.join("profile/default.toml").exists());
        assert!(dir.join("asr/apple.toml").exists());
        assert!(dir.join("asr/doubao.toml").exists());
        let tencent = std::fs::read_to_string(dir.join("asr/tencent.toml")).unwrap();
        assert!(tencent.contains("type = \"tencent\""));
        assert!(tencent.contains("engine_model_type = \"16k_zh\""));
        assert!(tencent.contains("filter_modal = 1"));
        assert!(tencent.contains("convert_num_mode = 1"));
        assert!(tencent.contains("need_vad = false"));
        assert!(dir.join("post/zh_filter.toml").exists());
        assert!(dir.join("post/openai.toml").exists());
        assert!(dir.join("theme/gruvbox-dark.toml").exists());
        assert!(dir.join("theme/catppuccin-latte.toml").exists());
        assert!(!dir.join("theme/light.toml").exists());
        assert!(!dir.join("theme/default.toml").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn refuses_to_overwrite_existing_templates() {
        let dir = temp_dir();
        std::fs::write(dir.join("config.toml"), "existing").unwrap();

        let error = write_templates(&dir, crate::i18n::Lang::EnUS)
            .unwrap_err()
            .to_string();

        assert!(error.contains("refusing to overwrite"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn refuses_all_conflicts_before_writing_any_template() {
        let dir = temp_dir();
        std::fs::write(dir.join("config.toml"), "existing").unwrap();
        std::fs::create_dir_all(dir.join("asr")).unwrap();
        std::fs::write(dir.join("asr/apple.toml"), "existing").unwrap();

        let error = write_templates(&dir, crate::i18n::Lang::EnUS)
            .unwrap_err()
            .to_string();

        assert!(error.contains("config.toml"), "{error}");
        assert!(error.contains("asr/apple.toml"), "{error}");
        assert!(!dir.join("profile/default.toml").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_template_language_arg() {
        let cli = crate::cli::Cli::try_parse_from([
            "shuo",
            "config-template",
            "--out",
            "/tmp/shuohua",
            "--lang",
            "zh-CN",
        ])
        .unwrap();

        match cli.command {
            Some(crate::cli::Command::ConfigTemplate(args)) => {
                assert_eq!(args.lang, "zh-CN");
            }
            other => panic!("expected config-template command, got {other:?}"),
        }
    }

    #[test]
    fn write_failure_context_is_localized() {
        crate::i18n::init("en-US");

        let path = Path::new("/tmp/shuohua/config.toml");

        assert_eq!(
            write_file_context(path),
            "failed to write template file /tmp/shuohua/config.toml"
        );
    }

    #[test]
    fn prop_template_conflict_leaves_export_untouched() {
        use crate::config::template::{registry, theme_presets};
        let paths: Vec<_> = registry()
            .iter()
            .map(|t| t.path)
            .chain(theme_presets().iter().map(|t| t.path))
            .collect();
        for &conflict in &paths {
            let dir = temp_dir();
            let file = dir.join(conflict);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "existing").unwrap();
            // Use a compiled catalog to avoid reparsing the locale for every field.
            let result = write_templates(&dir, crate::i18n::Lang::ZhTW);
            let contents = std::fs::read_to_string(&file).unwrap();
            let written: Vec<_> = paths
                .iter()
                .copied()
                .filter(|&p| dir.join(p).exists())
                .collect();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(result.is_err());
            assert_eq!(contents, "existing");
            assert_eq!(written, [conflict]);
        }
    }
}
