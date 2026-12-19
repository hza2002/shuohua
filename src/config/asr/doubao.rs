use serde::Deserialize;
use toml::value::Table;

use super::instance::AsrKind;
pub(crate) use super::{default_finalize_timeout_ms, default_open_timeout_ms};
use crate::config::asr::LocalVadMode;

#[derive(Debug, Clone, Deserialize)]
pub struct DoubaoConfig {
    #[serde(default)]
    #[serde(rename = "name")]
    pub _name: Option<String>,
    pub app_key: String,
    pub access_key: String,
    #[serde(default = "default_resource_id")]
    pub resource_id: String,
    /// 留空 = bigmodel_async 自动中英混合识别（默认推荐，中英混杂技术词汇友好）。
    /// 设置 `"zh-CN"` / `"en-US"` 等强制单语，换更高单语 confidence。
    /// 优先级：本字段 > `SessionCtx.language`（voice 层目前固定 Multilingual）。
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default = "super::default_true")]
    pub enable_itn: bool,
    #[serde(default = "super::default_true")]
    pub enable_punc: bool,
    /// 服务端去口语词。我们本地 PostProcessor 也做一遍，双重保险。
    #[serde(default = "super::default_true")]
    pub enable_ddc: bool,
    /// 实验：StreamMode。0=流式 I/O，1=流式输入一次性输出，2=双向流式优化（火山推荐）。
    /// `None` = 不发字段走服务端默认。直连 WS 是否支持未文档化，实测中。
    #[serde(default)]
    pub stream_mode: Option<u8>,
    /// 实验：启用服务端 AI VAD（语义级句末检测）。理论上减少"半句被切成 definite"。
    /// `None` / `false` = 不发字段。字段名按 RTC 文档结构映射 `vad_config.ai_vad`，
    /// 直连 WS 不接受会触发 server protocol error，到时换名重试。
    #[serde(default)]
    pub ai_vad: Option<bool>,
    /// 本 provider 对本地 VAD 的覆盖策略。`auto` 跟随全局 `[voice.vad].backend`。
    #[serde(default = "super::default_cloud_vad")]
    pub local_vad: LocalVadMode,
    /// 打开 ASR session（WebSocket 建连/鉴权/初始化）的最长等待时间（毫秒）。
    /// 这是 voice 层消费的 provider runtime option，不是豆包协议字段。
    #[serde(default = "default_open_timeout_ms")]
    pub open_timeout_ms: u64,
    /// 已打开 session 后，voice 发出 `is_last=true` 后最多等多久 provider 收口（毫秒）。
    /// 这是 voice 层消费的 provider runtime option，不是豆包协议字段。
    #[serde(default = "default_finalize_timeout_ms")]
    pub finalize_timeout_ms: u64,
}

pub(crate) fn default_resource_id() -> String {
    // 2.0（seed）资源；1.0 是 volc.bigasr.sauc.duration，两者及各自并发版用户可自填。
    "volc.seedasr.sauc.duration".into()
}

pub(crate) fn load_config_with_overrides_from_path(
    path: &std::path::Path,
    overrides: Option<&Table>,
) -> anyhow::Result<DoubaoConfig> {
    let mut cfg: DoubaoConfig = super::load_config(AsrKind::Doubao, path, overrides)?;
    // 控制台复制粘贴常带首尾空格，进协议帧前裁掉，避免 401。
    cfg.app_key = cfg.app_key.trim().to_string();
    cfg.access_key = cfg.access_key.trim().to_string();
    cfg.language = cfg
        .language
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "auto");
    if cfg.app_key.is_empty() || cfg.access_key.is_empty() {
        anyhow::bail!(
            "{}: app_key / access_key 为空。从 console.volcengine.com/speech 拿一对填进去",
            path.display()
        );
    }
    Ok(cfg)
}

impl DoubaoConfig {
    pub(crate) fn from_path_with_overrides(
        path: &std::path::Path,
        overrides: Option<&Table>,
    ) -> anyhow::Result<Self> {
        load_config_with_overrides_from_path(path, overrides)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn rejects_provider_values_outside_safe_ranges() {
        let path =
            std::env::temp_dir().join(format!("shuohua-doubao-{}.toml", ulid::Ulid::generate()));
        fs::write(
            &path,
            r#"
type = "doubao"
app_key = "app"
access_key = "access"
stream_mode = 9
"#,
        )
        .unwrap();

        let error = load_config_with_overrides_from_path(&path, None)
            .unwrap_err()
            .to_string();

        assert!(error.contains("stream_mode"), "{error}");
        assert!(error.contains("maximum"), "{error}");
        let _ = fs::remove_file(path);
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(32))]
        #[test]
        fn prop_doubao_keys_ignore_surrounding_whitespace(
            key in "[a-z0-9]{1,24}", pad in "[ \\t]{1,8}",
        ) {
            let path = std::env::temp_dir().join(ulid::Ulid::generate().to_string());
            let body = format!("type = 'doubao'\napp_key = '{pad}{key}'\naccess_key = '{key}{pad}'\n");
            std::fs::write(&path, body).unwrap();
            let cfg = load_config_with_overrides_from_path(&path, None);
            std::fs::remove_file(path).unwrap();
            let cfg = cfg.unwrap();
            assert_eq!(cfg.app_key, key);
            assert_eq!(cfg.access_key, key);
        }
    }
}
