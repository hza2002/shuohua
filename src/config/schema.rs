use crate::config::asr::instance::AsrKind;
use crate::config::spec::{ConfigSpec, FieldSpec};

use crate::config::asr::options::{
    values, APPLE_LANGUAGE_VALUES, DOUBAO_LANGUAGE_VALUES, LOCAL_VAD_VALUES,
    TENCENT_ENGINE_MODEL_TYPE_VALUES,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaId {
    Main,
    AsrApple,
    AsrAliyun,
    AsrDoubao,
    AsrTencent,
    Profile,
    PostRule,
    PostLlm,
    Theme,
}

pub fn spec_for(id: SchemaId) -> ConfigSpec {
    match id {
        SchemaId::Main => main_spec(),
        SchemaId::AsrApple => asr_apple_spec(),
        SchemaId::AsrAliyun => asr_aliyun_spec(),
        SchemaId::AsrDoubao => asr_doubao_spec(),
        SchemaId::AsrTencent => asr_tencent_spec(),
        SchemaId::Profile => profile_spec(),
        SchemaId::PostRule => post_rule_spec(),
        SchemaId::PostLlm => post_llm_spec(),
        SchemaId::Theme => theme_spec(),
    }
}

pub fn spec_for_path(path: &str) -> Option<ConfigSpec> {
    if path == "config.toml" {
        return Some(spec_for(SchemaId::Main));
    }
    if path.starts_with("profile/") && path.ends_with(".toml") {
        return Some(spec_for(SchemaId::Profile));
    }
    match path {
        _ if path.starts_with("theme/") && path.ends_with(".toml") => {
            Some(spec_for(SchemaId::Theme))
        }
        _ => None,
    }
}

pub fn asr_spec_for_value(
    id: &str,
    path: &std::path::Path,
    value: &toml::Value,
) -> anyhow::Result<ConfigSpec> {
    let kind = crate::config::asr::instance::kind_from_value(id, path, value)?;
    Ok(spec_for(kind.schema_id()))
}

pub fn post_spec_for_value(
    id: &str,
    path: &std::path::Path,
    value: &toml::Value,
) -> anyhow::Result<ConfigSpec> {
    let kind = crate::config::post::kind_from_value(id, path, value)?;
    Ok(spec_for(kind.schema_id()))
}

/// Value-aware spec for a real config file.
///
/// - `source` is the real filesystem path.  It is used to detect whether the
///   file lives inside an `asr/` or `post/` directory (case-sensitive match on
///   the parent component) and to read and parse the file contents when
///   selecting the provider/type-specific spec.
/// - `rel` is the logical config-relative path (e.g. `"asr/doubao.toml"`).  It
///   is only used for the non-value-aware `spec_for_path` fallback; asr/post
///   resolution ignores it.
///
/// Returns:
/// - `None` → not a spec-managed file
/// - `Some(Err(e))` → IS an asr/post file but its `type` field is missing or
///   invalid (`e` carries a user-facing message from `kind_from_value`)
/// - `Some(Ok(spec))` → resolved spec
///
/// Note: the `asr/`/`post/` directory match is case-sensitive.
pub fn spec_for_config_file(
    source: &std::path::Path,
    rel: &str,
) -> Option<anyhow::Result<ConfigSpec>> {
    let is_toml = source.extension().and_then(|e| e.to_str()) == Some("toml");
    let parent = source
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str());
    if is_toml && matches!(parent, Some("asr") | Some("post")) {
        let stem = source.file_stem().and_then(|s| s.to_str())?;
        let value = match std::fs::read_to_string(source)
            .map_err(|e| anyhow::anyhow!("read {}: {e}", source.display()))
            .and_then(|body| {
                toml::from_str::<toml::Value>(&body)
                    .map_err(|e| anyhow::anyhow!("parse {}: {e}", source.display()))
            }) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        return Some(match parent {
            Some("asr") => asr_spec_for_value(stem, source, &value),
            _ => post_spec_for_value(stem, source, &value),
        });
    }
    spec_for_path(rel).map(Ok)
}

// 字段路径同时决定 i18n key。少数 provider 和 theme 字段使用独立命名空间。
macro_rules! field {
    ($kind:ident, $name:literal $(, $prefix:literal)?) => {
        FieldSpec::$kind($name).description_key(concat!("config.field.", $($prefix,)? $name, ".description"))
    };
}

fn asr_spec(kind: AsrKind, options: impl IntoIterator<Item = FieldSpec>) -> ConfigSpec {
    let (vad, timeout) = match kind {
        AsrKind::Apple => ("off", "5000"),
        AsrKind::Aliyun | AsrKind::Doubao | AsrKind::Tencent => ("auto", "12000"),
    };
    ConfigSpec::new(format!("asr.{}", kind.as_str()))
        .field(
            field!(string, "type")
                .required()
                .allowed_values([kind.as_str()]),
        )
        .field(field!(string, "name"))
        .with_fields(options)
        .field(
            field!(string, "local_vad")
                .allowed_values(values(LOCAL_VAD_VALUES))
                .default(vad),
        )
        .field(
            field!(integer, "open_timeout_ms")
                .range(1000.0, 120_000.0)
                .default(timeout),
        )
        .field(
            field!(integer, "finalize_timeout_ms")
                .range(1000.0, 60_000.0)
                .default(timeout),
        )
}

pub fn main_spec() -> ConfigSpec {
    ConfigSpec::new("config").with_fields([
        field!(table, "hotkey").required(),
        field!(string, "hotkey.trigger").required().keycapture(),
        field!(string, "hotkey.cancel")
            .default("escape")
            .keycapture(),
        field!(string, "hotkey.resume")
            .default("shift+right_option:double")
            .keycapture(),
        field!(table, "voice"),
        field!(integer, "voice.stop_delay_ms")
            .range(0.0, 5000.0)
            .default("800"),
        field!(string, "voice.record_audio")
            .allowed_values(["off", "lossless", "compact"])
            .default("off"),
        field!(bool, "voice.auto_paste").default("true"),
        field!(table, "voice.preprocess"),
        field!(string, "voice.preprocess.backend")
            .allowed_values(["off", "apple", "webrtc"])
            .default("webrtc"),
        field!(table, "voice.vad"),
        field!(string, "voice.vad.backend")
            .allowed_values(["off", "silero"])
            .default("silero"),
        field!(float, "voice.vad.threshold")
            .range(0.0, 1.0)
            .default("0.5"),
        field!(integer, "voice.vad.pause_silence_ms")
            .range(200.0, 10_000.0)
            .default("1500"),
        field!(integer, "voice.vad.pre_roll_ms")
            .range(0.0, 2000.0)
            .default("300"),
        field!(integer, "voice.vad.max_overlap_ms")
            .range(0.0, 2000.0)
            .default("200"),
        field!(integer, "voice.vad.min_start_voiced_frames")
            .range(1.0, 20.0)
            .default("2"),
        field!(table, "dev"),
        field!(bool, "dev.vad_trace").default("false"),
        field!(bool, "dev.apple_backend_trace").default("false"),
        field!(table, "post"),
        field!(integer, "post.timeout_ms")
            .range(100.0, 60_000.0)
            .default("30000"),
        field!(table, "profile").free_table(),
        field!(table, "ui"),
        field!(string, "ui.language").default("auto"),
        field!(string, "ui.theme").default(crate::config::theme::DEFAULT_THEME_NAME),
        field!(string, "ui.theme_tui").default(""),
        field!(string, "ui.theme_overlay").default(""),
        field!(table, "overlay"),
        field!(string, "overlay.position")
            .allowed_values(["top", "middle", "bottom"])
            .default("bottom"),
        field!(integer, "overlay.width")
            .range(480.0, 900.0)
            .default(crate::config::DEFAULT_OVERLAY_WIDTH_PX.to_string()),
        field!(integer, "overlay.max_text_lines")
            .min(1.0)
            .default("5"),
    ])
}

pub fn asr_apple_spec() -> ConfigSpec {
    asr_spec(
        AsrKind::Apple,
        [
            field!(string, "language").allowed_values(values(APPLE_LANGUAGE_VALUES)),
            field!(bool, "install_assets").default("true"),
        ],
    )
}

pub fn asr_doubao_spec() -> ConfigSpec {
    asr_spec(
        AsrKind::Doubao,
        [
            field!(string, "app_key").required().secret(),
            field!(string, "access_key").required().secret(),
            // 保持 String（非闭合 Enum）：curated 两个 .duration id 走 field_view 的
            // EditableSelect 控件，同时允许并发版等其它合法 id 自由填写，零破坏。
            field!(string, "resource_id").default("volc.seedasr.sauc.duration"),
            field!(string, "language")
                .allowed_values(values(DOUBAO_LANGUAGE_VALUES))
                .default("auto"),
            field!(bool, "enable_itn").default("true"),
            field!(bool, "enable_punc").default("true"),
            field!(bool, "enable_ddc").default("true"),
            field!(integer, "stream_mode").range(0.0, 2.0).default("2"),
            field!(bool, "ai_vad").default("false"),
        ],
    )
}

pub fn asr_aliyun_spec() -> ConfigSpec {
    asr_spec(
        AsrKind::Aliyun,
        [
            // 基础：先让用户完成鉴权和选模。
            field!(string, "api_key", "aliyun.").required().secret(),
            field!(string, "workspace_id").required(),
            field!(string, "region")
                .allowed_values(["beijing", "singapore"])
                .default("beijing"),
            field!(string, "model", "aliyun.").default("fun-asr-realtime"),
            // 识别效果：语言和领域词。
            field!(array, "language_hints").default("zh"),
            field!(string, "vocabulary_id"),
            // 断句：交互场景默认采用低延迟 VAD 分句。
            field!(bool, "semantic_punctuation_enabled").default("false"),
            field!(integer, "max_sentence_silence")
                .range(200.0, 6000.0)
                .default("1300"),
            field!(bool, "multi_threshold_mode_enabled").default("false"),
            // 连接稳定性。
            field!(bool, "heartbeat").default("true"),
            // 模型专属高级参数（Fun-ASR 噪声阈值；官方无默认，未设则不发送）。
            field!(float, "speech_noise_threshold").range(-1.0, 1.0),
        ],
    )
}

pub fn asr_tencent_spec() -> ConfigSpec {
    asr_spec(
        AsrKind::Tencent,
        [
            field!(string, "app_id").required(),
            field!(string, "secret_id").required().secret(),
            field!(string, "secret_key").required().secret(),
            field!(string, "engine_model_type")
                .allowed_values(values(TENCENT_ENGINE_MODEL_TYPE_VALUES))
                .default("16k_zh"),
            field!(integer, "convert_num_mode")
                .range(0.0, 3.0)
                .default("1"),
            field!(integer, "filter_modal").range(0.0, 2.0).default("1"),
            field!(bool, "filter_punc").default("false"),
            field!(integer, "filter_dirty").range(0.0, 2.0).default("0"),
            field!(bool, "need_vad").default("false"),
            field!(integer, "vad_silence_time")
                .range(500.0, 2000.0)
                .default("1000"),
            field!(integer, "max_speak_time")
                .range(5000.0, 90_000.0)
                .default("60000"),
            field!(integer, "sentence_strategy")
                .range(0.0, 1.0)
                .default("0"),
            field!(float, "noise_threshold")
                .range(-2.0, 2.0)
                .default("0"),
            field!(integer, "hotword_weight")
                .range(1.0, 100.0)
                .default("10"),
            field!(string, "hotword_id"),
            field!(string, "customization_id"),
            field!(string, "replace_text_id"),
        ],
    )
}

pub fn profile_spec() -> ConfigSpec {
    ConfigSpec::new("profile").with_fields([
        field!(string, "name"),
        field!(table, "asr").required().free_table(),
        field!(string, "asr.instance").required(),
        field!(array, "asr.hotwords"),
        field!(table, "post"),
        field!(array, "post.chain"),
        field!(table, "post.overrides").free_table(),
    ])
}

pub fn post_rule_spec() -> ConfigSpec {
    ConfigSpec::new("post.rule").with_fields([
        field!(string, "name"),
        field!(string, "type").required().allowed_values(["rule"]),
        field!(array, "patterns").required(),
    ])
}

pub fn post_llm_spec() -> ConfigSpec {
    ConfigSpec::new("post.llm").with_fields([
        field!(string, "type").required().allowed_values(["llm"]),
        field!(string, "format")
            .default("openai")
            .allowed_values(["openai", "anthropic"]),
        field!(string, "name"),
        field!(string, "base_url").required(),
        field!(string, "api_key").required().secret(),
        field!(string, "model").required(),
        field!(string, "system_prompt").multiline(),
        field!(string, "prompt").required().multiline(),
        field!(table, "extra_body").free_table(),
    ])
}

pub fn theme_spec() -> ConfigSpec {
    // tui.* 沿用原来的通用说明，避免误用根级颜色字段的 key。
    const TUI_DESCRIPTION: &str = "config.field.unknown.description";
    ConfigSpec::new("theme").with_fields([
        field!(string, "name"),
        field!(table, "palette", "theme.").free_table(),
        FieldSpec::table("tui").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.foreground").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.muted").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.accent").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.success").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.warning").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.error").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.info").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.highlight").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.border").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.border_focus").description_key(TUI_DESCRIPTION),
        FieldSpec::color("tui.segment").description_key(TUI_DESCRIPTION),
        field!(table, "overlay"),
        field!(table, "overlay.macos", "theme."),
        field!(integer, "overlay.macos.glass_variant", "theme."),
        field!(string, "overlay.macos.glass_style", "theme.").allowed_values(["clear", "blur"]),
        field!(integer, "overlay.macos.subdued", "theme."),
        field!(integer, "overlay.macos.background_blur_radius", "theme."),
        field!(table, "overlay.surface", "theme."),
        field!(color, "overlay.surface.background", "theme."),
        field!(float, "overlay.surface.background_alpha", "theme.").range(0.0, 1.0),
        field!(float, "overlay.surface.corner_radius", "theme.").range(0.0, 40.0),
        field!(table, "overlay.text", "theme."),
        field!(color, "overlay.text.primary", "theme."),
        field!(color, "overlay.text.secondary", "theme."),
        field!(color, "overlay.text.tertiary", "theme."),
        field!(color, "overlay.text.segment", "theme."),
        field!(color, "overlay.text.notice", "theme."),
        field!(color, "overlay.text.error", "theme."),
        field!(table, "overlay.state", "theme."),
        field!(color, "overlay.state.idle", "theme."),
        field!(color, "overlay.state.connecting", "theme."),
        field!(color, "overlay.state.recording", "theme."),
        field!(color, "overlay.state.thinking", "theme."),
        field!(color, "overlay.state.stopping", "theme."),
        field!(color, "overlay.state.error", "theme."),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::spec::validate_value;

    const ALL_SCHEMA_IDS: &[SchemaId] = &[
        SchemaId::Main,
        SchemaId::AsrApple,
        SchemaId::AsrAliyun,
        SchemaId::AsrDoubao,
        SchemaId::AsrTencent,
        SchemaId::Profile,
        SchemaId::PostRule,
        SchemaId::PostLlm,
        SchemaId::Theme,
    ];

    #[test]
    fn registry_resolves_known_paths() {
        assert!(spec_for_path("config.toml")
            .unwrap()
            .field_for_path("hotkey.trigger")
            .is_some());
        assert!(spec_for_path("profile/default.toml")
            .unwrap()
            .field_for_path("asr.instance")
            .is_some());
        // Flat post files no longer resolve by path; they need value-aware resolution.
        assert!(spec_for_path("post/openai.toml").is_none());
    }

    #[test]
    fn post_llm_requires_base_url_and_allows_optional_name() {
        let spec = spec_for(SchemaId::PostLlm);
        let missing_base: toml::Value = toml::from_str(
            "type=\"llm\"\nname=\"x\"\napi_key=\"k\"\nmodel=\"m\"\nprompt=\"{{text}}\"\n",
        )
        .unwrap();
        assert!(validate_value(&spec, &missing_base)
            .iter()
            .any(|d| d.path == "base_url"));
        let no_name: toml::Value = toml::from_str(
            "type=\"llm\"\nbase_url=\"https://a\"\napi_key=\"k\"\nmodel=\"m\"\nprompt=\"{{text}}\"\n",
        )
        .unwrap();
        assert!(!validate_value(&spec, &no_name)
            .iter()
            .any(|d| d.path == "name"));
    }

    #[test]
    fn optional_display_name_fields_declared_for_all_instance_types() {
        for id in [
            SchemaId::AsrApple,
            SchemaId::AsrAliyun,
            SchemaId::AsrDoubao,
            SchemaId::AsrTencent,
            SchemaId::PostRule,
            SchemaId::PostLlm,
            SchemaId::Profile,
        ] {
            let spec = spec_for(id);
            let field = spec
                .field_for_path("name")
                .unwrap_or_else(|| panic!("{id:?} should declare optional name"));
            assert!(!field.required_without_default(), "{id:?} name is optional");
        }
    }

    #[test]
    fn generated_template_fields_have_description_keys() {
        for &id in ALL_SCHEMA_IDS {
            for field in spec_for(id).fields() {
                assert!(
                    field.description_key_value().is_some(),
                    "{id:?} {} missing description key",
                    field.name()
                );
            }
        }
    }

    #[test]
    fn schema_description_keys_exist_in_base_locales() {
        for &id in ALL_SCHEMA_IDS {
            for field in spec_for(id).fields() {
                let key = field
                    .description_key_value()
                    .unwrap_or_else(|| panic!("{id:?} {} missing description key", field.name()));
                assert_ne!(
                    crate::i18n::tr_lang(crate::i18n::Lang::EnUS, key, &[]),
                    key,
                    "{id:?} {} missing en-US key {key}",
                    field.name()
                );
                assert_ne!(
                    crate::i18n::tr_lang(crate::i18n::Lang::ZhCN, key, &[]),
                    key,
                    "{id:?} {} missing zh-CN key {key}",
                    field.name()
                );
            }
        }
    }

    #[test]
    fn official_template_values_are_declared_in_schema() {
        for template in crate::config::template::registry() {
            let spec = template.spec();
            let value: toml::Value = toml::from_str(&crate::config::template::render(template))
                .unwrap_or_else(|error| panic!("{} rendered invalid TOML: {error}", template.id));
            let diagnostics = validate_value(&spec, &value)
                .into_iter()
                .filter(|diagnostic| {
                    !spec.field_for_path(&diagnostic.path).is_some_and(|field| {
                        field.is_secret()
                            && diagnostic.message.contains("secret field cannot be empty")
                    })
                })
                .collect::<Vec<_>>();
            assert!(
                diagnostics.is_empty(),
                "{} template does not match schema: {diagnostics:?}",
                template.id
            );
        }
    }

    #[test]
    fn main_schema_defaults_match_serde_effective_values() {
        use crate::config::main;

        let cfg = main::parse("[hotkey]\ntrigger = \"f16\"\n").expect("minimal config parses");

        let effective: &[(&str, String)] = &[
            ("hotkey.cancel", cfg.hotkey.cancel.clone()),
            ("hotkey.resume", cfg.hotkey.resume.clone()),
            ("voice.stop_delay_ms", cfg.voice.stop_delay_ms.to_string()),
            ("voice.record_audio", cfg.voice.record_audio.to_string()),
            ("voice.auto_paste", cfg.voice.auto_paste.to_string()),
            (
                "voice.preprocess.backend",
                format!("{:?}", cfg.voice.preprocess.backend).to_lowercase(),
            ),
            (
                "voice.vad.backend",
                format!("{:?}", cfg.voice.vad.backend).to_lowercase(),
            ),
            ("voice.vad.threshold", cfg.voice.vad.threshold.to_string()),
            (
                "voice.vad.pause_silence_ms",
                cfg.voice.vad.pause_silence_ms.to_string(),
            ),
            (
                "voice.vad.pre_roll_ms",
                cfg.voice.vad.pre_roll_ms.to_string(),
            ),
            (
                "voice.vad.max_overlap_ms",
                cfg.voice.vad.max_overlap_ms.to_string(),
            ),
            (
                "voice.vad.min_start_voiced_frames",
                cfg.voice.vad.min_start_voiced_frames.to_string(),
            ),
            ("dev.vad_trace", cfg.dev.vad_trace.to_string()),
            (
                "dev.apple_backend_trace",
                cfg.dev.apple_backend_trace.to_string(),
            ),
            ("post.timeout_ms", cfg.post.timeout_ms.to_string()),
            ("ui.language", cfg.ui.language.clone()),
            ("ui.theme", cfg.ui.theme.clone()),
            ("ui.theme_tui", cfg.ui.theme_tui.clone()),
            ("ui.theme_overlay", cfg.ui.theme_overlay.clone()),
            (
                "overlay.position",
                format!("{:?}", cfg.overlay.position).to_lowercase(),
            ),
            ("overlay.width", cfg.overlay.width.to_string()),
            (
                "overlay.max_text_lines",
                cfg.overlay.max_text_lines.to_string(),
            ),
        ];

        let spec = spec_for(SchemaId::Main);
        for (path, value) in effective {
            let declared = spec
                .field_for_path(path)
                .unwrap_or_else(|| panic!("{path} declared in schema"))
                .default_value()
                .unwrap_or_else(|| panic!("{path} has a schema default"));
            assert_eq!(declared, value, "schema default drift at {path}");
        }
    }

    #[test]
    fn main_schema_allows_webrtc_preprocess_backend() {
        let spec = spec_for(SchemaId::Main);
        let value = toml::Value::Table(toml::toml! {
            hotkey = { trigger = "f16" }
            voice = { preprocess = { backend = "webrtc" } }
        });

        assert!(validate_value(&spec, &value).is_empty());
    }

    #[test]
    fn main_schema_allows_large_overlay_text_viewport() {
        let spec = spec_for(SchemaId::Main);
        let value = toml::Value::Table(toml::toml! {
            hotkey = { trigger = "f16" }
            overlay = { max_text_lines = 200 }
        });

        assert!(validate_value(&spec, &value).is_empty());
    }

    #[test]
    fn main_hotkey_fields_are_keycapture() {
        let spec = spec_for(SchemaId::Main);

        for path in ["hotkey.trigger", "hotkey.cancel", "hotkey.resume"] {
            let field = spec
                .field_for_path(path)
                .unwrap_or_else(|| panic!("{path} declared in schema"));
            assert!(field.is_keycapture(), "{path} should use keycapture UI");
        }
    }

    #[test]
    fn asr_schema_defaults_match_serde_effective_values() {
        use crate::config::asr::apple::AppleConfig;

        let apple = AppleConfig::default();
        let apple_expected: &[(&str, String)] = &[
            ("install_assets", apple.install_assets.to_string()),
            ("local_vad", "off".to_string()),
            ("open_timeout_ms", apple.open_timeout_ms.to_string()),
            ("finalize_timeout_ms", apple.finalize_timeout_ms.to_string()),
        ];
        let apple_spec = spec_for(SchemaId::AsrApple);
        for (path, value) in apple_expected {
            let declared = apple_spec
                .field_for_path(path)
                .unwrap_or_else(|| panic!("{path} declared in apple schema"))
                .default_value()
                .unwrap_or_else(|| panic!("{path} has a schema default"));
            assert_eq!(declared, value, "apple schema default drift at {path}");
        }

        use crate::config::asr::doubao::{
            default_finalize_timeout_ms, default_open_timeout_ms, default_resource_id,
        };
        // enable_itn/enable_punc/enable_ddc have no pub accessor; they are trivial constants.
        let doubao_expected: &[(&str, String)] = &[
            ("resource_id", default_resource_id()),
            ("language", "auto".to_string()),
            ("enable_itn", "true".to_string()),
            ("enable_punc", "true".to_string()),
            ("enable_ddc", "true".to_string()),
            ("stream_mode", "2".to_string()),
            ("ai_vad", "false".to_string()),
            ("local_vad", "auto".to_string()),
            ("open_timeout_ms", default_open_timeout_ms().to_string()),
            (
                "finalize_timeout_ms",
                default_finalize_timeout_ms().to_string(),
            ),
        ];
        let doubao_spec = spec_for(SchemaId::AsrDoubao);
        for (path, value) in doubao_expected {
            let declared = doubao_spec
                .field_for_path(path)
                .unwrap_or_else(|| panic!("{path} declared in doubao schema"))
                .default_value()
                .unwrap_or_else(|| panic!("{path} has a schema default"));
            assert_eq!(
                declared,
                value.as_str(),
                "doubao schema default drift at {path}"
            );
        }

        use crate::config::asr::tencent::{
            default_engine_model_type, default_finalize_timeout_ms as tencent_finalize_timeout_ms,
            default_open_timeout_ms as tencent_open_timeout_ms,
        };
        let tencent_expected: &[(&str, String)] = &[
            ("engine_model_type", default_engine_model_type()),
            ("need_vad", "false".to_string()),
            ("filter_modal", "1".to_string()),
            ("filter_punc", "false".to_string()),
            ("convert_num_mode", "1".to_string()),
            ("hotword_weight", "10".to_string()),
            ("local_vad", "auto".to_string()),
            ("open_timeout_ms", tencent_open_timeout_ms().to_string()),
            (
                "finalize_timeout_ms",
                tencent_finalize_timeout_ms().to_string(),
            ),
        ];
        let tencent_spec = spec_for(SchemaId::AsrTencent);
        for (path, value) in tencent_expected {
            let declared = tencent_spec
                .field_for_path(path)
                .unwrap_or_else(|| panic!("{path} declared in tencent schema"))
                .default_value()
                .unwrap_or_else(|| panic!("{path} has a schema default"));
            assert_eq!(
                declared,
                value.as_str(),
                "tencent schema default drift at {path}"
            );
        }

        // Aliyun: 用最小合法 TOML 取 serde 默认，逐标量与 schema 默认比对。跳过
        // language_hints（Array，schema scalar 默认 "zh" 与 serde vec 形状不同）、
        // speech_noise_threshold / vocabulary_id（无 schema 默认）。
        use crate::config::asr::aliyun::{AliyunConfig, AliyunRegion};
        let aliyun_cfg: AliyunConfig =
            toml::from_str("api_key = \"x\"\nworkspace_id = \"y\"\n").unwrap();
        let aliyun_region = match aliyun_cfg.region {
            AliyunRegion::Beijing => "beijing",
            AliyunRegion::Singapore => "singapore",
        };
        let aliyun_expected: &[(&str, String)] = &[
            ("region", aliyun_region.to_string()),
            ("model", aliyun_cfg.model.clone()),
            (
                "semantic_punctuation_enabled",
                aliyun_cfg.semantic_punctuation_enabled.to_string(),
            ),
            (
                "max_sentence_silence",
                aliyun_cfg.max_sentence_silence.to_string(),
            ),
            (
                "multi_threshold_mode_enabled",
                aliyun_cfg.multi_threshold_mode_enabled.to_string(),
            ),
            ("heartbeat", aliyun_cfg.heartbeat.to_string()),
            ("open_timeout_ms", aliyun_cfg.open_timeout_ms.to_string()),
            (
                "finalize_timeout_ms",
                aliyun_cfg.finalize_timeout_ms.to_string(),
            ),
        ];
        let aliyun_spec = spec_for(SchemaId::AsrAliyun);
        for (path, value) in aliyun_expected {
            let declared = aliyun_spec
                .field_for_path(path)
                .unwrap_or_else(|| panic!("{path} declared in aliyun schema"))
                .default_value()
                .unwrap_or_else(|| panic!("{path} has a schema default"));
            assert_eq!(
                declared,
                value.as_str(),
                "aliyun schema default drift at {path}"
            );
        }
    }

    #[test]
    fn runtime_parsers_reject_unknown_fields_across_config_kinds() {
        assert!(crate::config::main::parse(
            "[hotkey]\ntrigger = \"f16\"\n[voice]\nstop_delay_mss = 1\n"
        )
        .unwrap_err()
        .to_string()
        .contains("voice.stop_delay_mss"));

        let apple = toml::toml! {
            idle_paus = true
        }
        .into();
        assert!(validate_value(&spec_for(SchemaId::AsrApple), &apple)
            .iter()
            .any(|diagnostic| diagnostic.path == "idle_paus"));

        let post = toml::toml! {
            type = "rule"
            patterns = []
            typo = true
        }
        .into();
        assert!(validate_value(&spec_for(SchemaId::PostRule), &post)
            .iter()
            .any(|diagnostic| diagnostic.path == "typo"));

        let theme = toml::toml! {
            [overlay.surface]
            background_alfa = 0.5
        }
        .into();
        assert!(validate_value(&spec_for(SchemaId::Theme), &theme)
            .iter()
            .any(|diagnostic| diagnostic.path == "overlay.surface.background_alfa"));
    }

    #[test]
    fn asr_specs_require_type_with_matching_allowed_value() {
        let apple = asr_apple_spec();
        let doubao = asr_doubao_spec();
        let tencent = asr_tencent_spec();
        // Missing type is an error
        assert!(
            validate_value(
                &apple,
                &toml::from_str::<toml::Value>("name = \"x\"\n").unwrap()
            )
            .iter()
            .any(|d| d.path == "type"),
            "apple spec should require type"
        );
        assert!(
            validate_value(
                &doubao,
                &toml::from_str::<toml::Value>("app_key=\"a\"\naccess_key=\"b\"\n").unwrap()
            )
            .iter()
            .any(|d| d.path == "type"),
            "doubao spec should require type"
        );
        assert!(
            validate_value(
                &tencent,
                &toml::from_str::<toml::Value>(
                    "app_id=\"1\"\nsecret_id=\"sid\"\nsecret_key=\"key\"\n",
                )
                .unwrap()
            )
            .iter()
            .any(|d| d.path == "type"),
            "tencent spec should require type"
        );
        // Wrong type value is rejected by apple spec
        assert!(
            validate_value(
                &apple,
                &toml::from_str::<toml::Value>("type = \"doubao\"\n").unwrap()
            )
            .iter()
            .any(|d| d.path == "type"),
            "apple spec should reject type=doubao"
        );
    }

    #[test]
    fn spec_for_config_file_selects_asr_spec_by_type() {
        let root = std::env::temp_dir().join(format!("shuohua-spec-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(root.join("asr")).unwrap();
        let path = root.join("asr/team.toml");
        std::fs::write(
            &path,
            "type = \"doubao\"\napp_key=\"a\"\naccess_key=\"b\"\n",
        )
        .unwrap();
        let spec = spec_for_config_file(&path, "asr/team.toml")
            .unwrap()
            .unwrap();
        // doubao-only field present, apple-only field absent => doubao spec selected
        assert!(
            spec.field_for_path("app_key").is_some(),
            "doubao spec should have app_key"
        );
        assert!(
            spec.field_for_path("install_assets").is_none(),
            "doubao spec should not have install_assets"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn spec_for_config_file_selects_post_spec_by_type() {
        let root = std::env::temp_dir().join(format!("shuohua-spec-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(root.join("post")).unwrap();
        let path = root.join("post/team.toml");
        std::fs::write(
            &path,
            "type = \"llm\"\nname = \"team\"\napi_key = \"k\"\nmodel = \"m\"\nprompt = \"{{text}}\"\n",
        )
        .unwrap();
        let spec = spec_for_config_file(&path, "post/team.toml")
            .unwrap()
            .unwrap();
        // llm-only field present, rule-only field absent => llm spec selected
        assert!(
            spec.field_for_path("api_key").is_some(),
            "llm spec should have api_key"
        );
        assert!(
            spec.field_for_path("patterns").is_none(),
            "llm spec should not have patterns"
        );

        let rule_path = root.join("post/zh_filter.toml");
        std::fs::write(&rule_path, "type = \"rule\"\npatterns = []\n").unwrap();
        let rule_spec = spec_for_config_file(&rule_path, "post/zh_filter.toml")
            .unwrap()
            .unwrap();
        assert!(
            rule_spec.field_for_path("patterns").is_some(),
            "rule spec should have patterns"
        );
        assert!(
            rule_spec.field_for_path("api_key").is_none(),
            "rule spec should not have api_key"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    proptest::proptest! {
        #[test]
        fn prop_theme_glass_fields_belong_under_macos(radius in 0u8..100, clear in proptest::bool::ANY) {
            let style = if clear { "clear" } else { "blur" };
            let current = format!("[overlay.macos]\nglass_style = '{style}'\nbackground_blur_radius = {radius}");
            let legacy = format!("[overlay.glass]\nstyle = '{style}'\nbackground_blur_radius = {radius}");
            let validate = |body: &str| crate::config::spec::validate_value(&theme_spec(), &toml::from_str(body).unwrap());
            assert!(validate(&current).is_empty());
            assert!(!validate(&legacy).is_empty());
        }
    }
}
