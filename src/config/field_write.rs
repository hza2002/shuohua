use std::path::Path;

use anyhow::Context;
use toml_edit::{value, Array, DocumentMut, Item, Table, TableLike, Value};

use crate::config::spec::{validate_value, value_at_path, ConfigSpec, Diagnostic, Severity};

#[derive(Debug, Clone, PartialEq)]
pub enum TypedInput {
    Bool(bool),
    Integer(i64),
    Float(f64),
    Str(String),
    StrArray(Vec<String>),
}

#[derive(Debug)]
#[allow(dead_code)]
pub enum WriteError {
    Validation(Vec<Diagnostic>),
    Semantic(String),
    Io(anyhow::Error),
}

pub fn set_field(
    path: &Path,
    field_path: &str,
    input: TypedInput,
    spec: &ConfigSpec,
) -> Result<(), WriteError> {
    let mut doc = read_document(path).map_err(WriteError::Io)?;
    apply_field(&mut doc, field_path, input, spec)?;
    atomic_write(path, &doc.to_string()).map_err(WriteError::Io)
}

/// 在内存 `DocumentMut` 上写入并校验一个字段（结构 + Error 级 schema 校验 +
/// 语义校验），不碰磁盘。File 写盘路径与内存 draft 编辑共用同一套校验，保证
/// 新建（未落盘的 draft）与编辑（已落盘文件）行为一致。
pub fn apply_field(
    doc: &mut DocumentMut,
    field_path: &str,
    input: TypedInput,
    spec: &ConfigSpec,
) -> Result<(), WriteError> {
    let item = typed_to_item(&input);
    set_dotted(doc, field_path, item).map_err(WriteError::Io)?;

    let rendered = doc.to_string();
    let parsed: toml::Value = toml::from_str(&rendered)
        .map_err(|e| WriteError::Io(anyhow::anyhow!("re-parse after edit: {e}")))?;
    let errors = blocking_errors(spec, &parsed);
    if !errors.is_empty() {
        return Err(WriteError::Validation(errors));
    }

    if let TypedInput::Str(raw) = &input {
        if let Err(reason) = semantic_validate(field_path, raw) {
            return Err(WriteError::Semantic(reason));
        }
    }
    Ok(())
}

/// 阻断保存的错误：结构性 Error（类型/范围/未知字段/枚举），但**排除 secret 字段的
/// 「未填」类错误**——填密钥是 readiness，不该挡住逐字段保存半成品。这样新建 draft 与
/// 编辑已落盘文件用同一套规则，都能渐进填写；加载/运行仍由 `reject_schema_diagnostics`
/// （连 Warning 一起 bail）拦住空密钥，doctor 也照常按引用关系升级严重度。
pub fn blocking_errors(spec: &ConfigSpec, parsed: &toml::Value) -> Vec<Diagnostic> {
    validate_value(spec, parsed)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .filter(|d| {
            let secret = spec.field_for_path(&d.path).is_some_and(|f| f.is_secret());
            !secret || value_at_path(parsed, &d.path).is_some_and(|v| v.as_str() != Some(""))
        })
        .collect()
}

pub(crate) fn read_document(path: &Path) -> anyhow::Result<DocumentMut> {
    match std::fs::read_to_string(path) {
        Ok(body) => body
            .parse::<DocumentMut>()
            .with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(e) => Err(anyhow::Error::new(e)).with_context(|| format!("read {}", path.display())),
    }
}

pub(crate) fn typed_to_item(input: &TypedInput) -> Item {
    match input {
        TypedInput::Bool(b) => value(*b),
        TypedInput::Integer(i) => value(*i),
        TypedInput::Float(f) => value(*f),
        TypedInput::Str(s) => value(s.as_str()),
        TypedInput::StrArray(items) => {
            let mut array = Array::default();
            for item in items {
                array.push(item.as_str());
            }
            Item::Value(Value::Array(array))
        }
    }
}

/// TableLike 在内联表里创建内联子表。已有的非表值不能被静默覆盖。
pub(super) fn ensure_table<'a>(
    parent: &'a mut dyn TableLike,
    key: &str,
) -> anyhow::Result<&'a mut dyn TableLike> {
    if !parent.contains_key(key) {
        parent.insert(key, Item::Table(Table::new()));
    }
    parent
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .with_context(|| format!("{key} is not a table"))
}

pub(super) fn set_value(table: &mut dyn TableLike, key: &str, mut item: Item) {
    if let Some(old) = table.get_mut(key) {
        if let (Some(before), Some(after)) = (old.as_value(), item.as_value_mut()) {
            *after.decor_mut() = before.decor().clone();
        }
        *old = item;
    } else {
        table.insert(key, item);
    }
}

fn set_dotted(doc: &mut DocumentMut, field_path: &str, leaf: Item) -> anyhow::Result<()> {
    let mut keys = field_path.split('.');
    let last = keys
        .next_back()
        .filter(|s| !s.is_empty())
        .context("empty field path")?;
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for part in keys {
        table = ensure_table(table, part)?;
    }
    set_value(table, last, leaf);
    Ok(())
}

pub fn unset_field(path: &Path, field_path: &str, spec: &ConfigSpec) -> Result<(), WriteError> {
    let mut doc = read_document(path).map_err(WriteError::Io)?;
    if remove_dotted(&mut doc, field_path).is_none() {
        return Ok(());
    }

    let rendered = doc.to_string();
    let parsed: toml::Value = toml::from_str(&rendered)
        .map_err(|e| WriteError::Io(anyhow::anyhow!("re-parse after unset: {e}")))?;
    let errors = blocking_errors(spec, &parsed);
    if !errors.is_empty() {
        return Err(WriteError::Validation(errors));
    }

    atomic_write(path, &rendered).map_err(WriteError::Io)
}

fn remove_dotted(doc: &mut DocumentMut, field_path: &str) -> Option<Item> {
    let mut keys = field_path.split('.');
    let last = keys.next_back().filter(|s| !s.is_empty())?;
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for part in keys {
        table = table.get_mut(part)?.as_table_like_mut()?;
    }
    table.remove(last)
}

pub(crate) fn atomic_write(path: &Path, body: &str) -> anyhow::Result<()> {
    let tmp = path.with_extension(format!("toml.tmp-{}", ulid::Ulid::generate()));
    std::fs::write(&tmp, body).with_context(|| format!("write temp {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

/// 结构校验之后的语义校验：field_path -> 校验规则。
fn semantic_validate(field_path: &str, raw: &str) -> Result<(), String> {
    match field_path {
        "hotkey.trigger" | "hotkey.cancel" | "hotkey.resume" => crate::hotkey::parse::parse(raw)
            .map(|_| ())
            .map_err(|e| e.to_string()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::{spec_for, SchemaId};

    fn temp_file(body: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shuohua-fieldwrite-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn a_secret_with_the_wrong_type_blocks_saving_other_fields() {
        let original = "type='doubao'\napp_key=123\naccess_key=''\n";
        let path = temp_file(original);
        let spec = crate::config::schema::asr_doubao_spec();
        let result = set_field(&path, "enable_itn", TypedInput::Bool(false), &spec);
        let Err(WriteError::Validation(errors)) = result else {
            panic!("wrong secret type must block writes");
        };
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "app_key");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn incomplete_secrets_allow_both_setting_and_resetting_other_fields() {
        let path = temp_file("type='doubao'\naccess_key=''\n");
        let spec = crate::config::schema::asr_doubao_spec();
        set_field(&path, "enable_itn", TypedInput::Bool(false), &spec).unwrap();
        unset_field(&path, "enable_itn", &spec).unwrap();
        let parsed = read_document(&path).unwrap();
        assert!(!parsed.contains_key("enable_itn"));
        assert_eq!(parsed["access_key"].as_str(), Some(""));
        assert!(!parsed.contains_key("app_key"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn resetting_an_absent_field_does_not_create_a_file() {
        let path = std::env::temp_dir().join(format!("shuohua-field-{}", ulid::Ulid::generate()));
        unset_field(&path, "voice.vad.threshold", &spec_for(SchemaId::Main)).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn editing_and_resetting_inline_voice_preserves_siblings() {
        let path = temp_file(
            "voice = { auto_paste = false, stop_delay_ms = 1234 } # keep\n[hotkey]\ntrigger = 'f16'\n",
        );
        let spec = spec_for(SchemaId::Main);
        set_field(
            &path,
            "voice.stop_delay_ms",
            TypedInput::Integer(1250),
            &spec,
        )
        .unwrap();
        set_field(&path, "voice.vad.threshold", TypedInput::Float(0.4), &spec).unwrap();
        let edited = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Value = toml::from_str(&edited).unwrap();
        assert_eq!(parsed["voice"]["auto_paste"].as_bool(), Some(false));
        assert_eq!(parsed["voice"]["stop_delay_ms"].as_integer(), Some(1250));
        assert_eq!(parsed["voice"]["vad"]["threshold"].as_float(), Some(0.4));
        assert!(edited.contains("# keep"));

        unset_field(&path, "voice.stop_delay_ms", &spec).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        let parsed: toml::Value = toml::from_str(&after).unwrap();
        assert!(parsed["voice"].get("stop_delay_ms").is_none());
        assert_eq!(parsed["voice"]["auto_paste"].as_bool(), Some(false));
        assert_eq!(parsed["voice"]["vad"]["threshold"].as_float(), Some(0.4));
        crate::config::main::parse(&after).unwrap();
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn editing_a_child_of_a_scalar_rejects_the_write() {
        let before = "voice = 'invalid'\n[hotkey]\ntrigger = 'f16'\n";
        let path = temp_file(before);
        let spec = spec_for(SchemaId::Main);
        assert!(set_field(&path, "voice.auto_paste", TypedInput::Bool(true), &spec).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn set_nested_field_creates_intermediate_tables_and_preserves_comments() {
        let path = temp_file("# keep me\n[hotkey]\ntrigger = \"f16\"\n");
        let spec = spec_for(SchemaId::Main);

        set_field(&path, "voice.vad.threshold", TypedInput::Float(0.4), &spec).unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("# keep me"), "comment preserved: {body}");
        assert!(body.contains("threshold = 0.4"), "value written: {body}");
        crate::config::main::parse(&body).unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn set_field_rejects_out_of_range_without_writing() {
        let path = temp_file("[hotkey]\ntrigger = \"f16\"\n");
        let spec = spec_for(SchemaId::Main);
        let before = std::fs::read_to_string(&path).unwrap();

        let err =
            set_field(&path, "voice.vad.threshold", TypedInput::Float(1.5), &spec).unwrap_err();

        assert!(matches!(err, WriteError::Validation(_)), "{err:?}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "file untouched"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn set_field_writes_typed_values() {
        let path = temp_file("[hotkey]\ntrigger = \"f16\"\n");
        let spec = spec_for(SchemaId::Main);

        set_field(&path, "voice.auto_paste", TypedInput::Bool(false), &spec).unwrap();
        set_field(
            &path,
            "overlay.max_text_lines",
            TypedInput::Integer(3),
            &spec,
        )
        .unwrap();
        set_field(
            &path,
            "overlay.position",
            TypedInput::Str("top".into()),
            &spec,
        )
        .unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("auto_paste = false"), "{body}");
        assert!(body.contains("max_text_lines = 3"), "{body}");
        assert!(body.contains("position = \"top\""), "{body}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn set_field_writes_string_arrays() {
        let path = temp_file("name = \"default\"\n[asr]\ninstance = \"apple\"\n");
        let spec = spec_for(SchemaId::Profile);

        set_field(
            &path,
            "asr.hotwords",
            TypedInput::StrArray(vec!["Rust".into(), "tokio".into()]),
            &spec,
        )
        .unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("hotwords = [\"Rust\", \"tokio\"]"), "{body}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn set_field_is_idempotent() {
        let path = temp_file("[hotkey]\ntrigger = \"f16\"\n");
        let spec = spec_for(SchemaId::Main);
        set_field(
            &path,
            "overlay.position",
            TypedInput::Str("middle".into()),
            &spec,
        )
        .unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        set_field(
            &path,
            "overlay.position",
            TypedInput::Str("middle".into()),
            &spec,
        )
        .unwrap();
        assert_eq!(first, std::fs::read_to_string(&path).unwrap());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unset_field_removes_key() {
        let path = temp_file("[hotkey]\ntrigger = \"f16\"\n[overlay]\nposition = \"top\"\n");
        let spec = spec_for(SchemaId::Main);

        unset_field(&path, "overlay.position", &spec).unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(!body.contains("position"), "key removed: {body}");
        crate::config::main::parse(&body).unwrap();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unset_required_field_is_rejected() {
        let path = temp_file("[hotkey]\ntrigger = \"f16\"\n");
        let spec = spec_for(SchemaId::Main);
        let before = std::fs::read_to_string(&path).unwrap();

        let err = unset_field(&path, "hotkey.trigger", &spec).unwrap_err();

        assert!(matches!(err, WriteError::Validation(_)), "{err:?}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "file untouched"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn set_field_rejects_unparseable_hotkey() {
        let path = temp_file("[hotkey]\ntrigger = \"f16\"\n");
        let before = std::fs::read_to_string(&path).unwrap();
        let spec = spec_for(SchemaId::Main);

        let err = set_field(
            &path,
            "hotkey.trigger",
            TypedInput::Str("not a key".into()),
            &spec,
        )
        .unwrap_err();

        assert!(matches!(err, WriteError::Semantic(_)), "{err:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn set_resume_hotkey_rejects_invalid_combo() {
        let path = temp_file("[hotkey]\ntrigger = \"f16\"\n");
        let spec = spec_for(SchemaId::Main);

        let err = set_field(
            &path,
            "hotkey.resume",
            TypedInput::Str("not+a+key".to_string()),
            &spec,
        )
        .unwrap_err();

        assert!(matches!(err, WriteError::Semantic(_)));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
