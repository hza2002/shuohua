use std::path::Path;

use anyhow::{anyhow, Result};
use toml::value::Table;

use self::instance::AsrKind;
use super::{main::reject_schema_diagnostics, schema::spec_for, spec::validate_value};

pub mod aliyun;
pub mod apple;
pub mod doubao;
pub mod instance;
pub mod options;
pub mod tencent;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalVadMode {
    Auto,
    On,
    Off,
}

fn default_true() -> bool {
    true
}

fn default_cloud_vad() -> LocalVadMode {
    LocalVadMode::Auto
}

pub(crate) fn default_open_timeout_ms() -> u64 {
    12_000
}

pub(crate) fn default_finalize_timeout_ms() -> u64 {
    // 正常通常 < 1s，给服务端长尾留出余量。
    12_000
}

// 覆盖必须先于 schema 校验。各 provider 在反序列化后自行处理私有字段。
fn load_config<T: serde::de::DeserializeOwned>(
    kind: AsrKind,
    path: &Path,
    overrides: Option<&Table>,
) -> Result<T> {
    let file = path.display();
    let body = if kind == AsrKind::Apple && !path.exists() {
        String::new()
    } else {
        std::fs::read_to_string(path).map_err(|e| {
            let keys = match kind {
                AsrKind::Apple => return anyhow!("read {file}: {e}"),
                AsrKind::Aliyun => "api_key/workspace_id",
                AsrKind::Doubao => "app_key/access_key",
                AsrKind::Tencent => "app_id/secret_id/secret_key",
            };
            anyhow!(
                "{} config not found at {file}: {e}\nhint: create {file} and fill in {keys}",
                kind.as_str()
            )
        })?
    };
    let mut value: toml::Value = toml::from_str(&body).map_err(|e| anyhow!("parse {file}: {e}"))?;
    if let Some(overrides) = overrides {
        let table = value
            .as_table_mut()
            .ok_or_else(|| anyhow!("parse {file}: expected top-level TOML table"))?;
        for (key, value) in overrides {
            table.insert(key.clone(), value.clone());
        }
    }
    reject_schema_diagnostics(validate_value(&spec_for(kind.schema_id()), &value))
        .map_err(|e| anyhow!("validate {file}: {e}"))?;
    value.try_into().map_err(|e| anyhow!("parse {file}: {e}"))
}
