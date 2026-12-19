use std::path::Path;

use anyhow::{Context, Result};
use toml_edit::{value, Array, Item, TableLike};

use crate::config::field_write::{atomic_write, ensure_table, read_document, set_value};
use crate::config::schema::{self, SchemaId};
use crate::config::spec::{validate_value, Severity};

/// Which override table a field belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrideSection {
    /// `[asr]` flattened provider overrides.
    Asr,
    /// `[post.overrides.<member_id>]`.
    Overrides(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveDir {
    Up,
    Down,
}

fn write_validated(path: &Path, doc: &toml_edit::DocumentMut) -> Result<()> {
    let rendered = doc.to_string();
    let parsed: toml::Value = toml::from_str(&rendered).context("re-parse profile after edit")?;
    let errors: Vec<_> = validate_value(&schema::spec_for(SchemaId::Profile), &parsed)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    anyhow::ensure!(errors.is_empty(), "profile invalid after edit: {errors:?}");
    atomic_write(path, &rendered)
}

fn section_table<'a>(
    doc: &'a mut toml_edit::DocumentMut,
    section: &OverrideSection,
) -> Result<&'a mut dyn TableLike> {
    match section {
        OverrideSection::Asr => ensure_table(doc.as_table_mut(), "asr"),
        OverrideSection::Overrides(id) => {
            let post = ensure_table(doc.as_table_mut(), "post")?;
            let overrides = ensure_table(post, "overrides")?;
            ensure_table(overrides, id)
        }
    }
}

pub fn set_override(path: &Path, section: &OverrideSection, field: &str, v: Item) -> Result<()> {
    let mut doc = read_document(path)?;
    set_value(section_table(&mut doc, section)?, field, v);
    write_validated(path, &doc)
}

fn remove_override(
    doc: &mut toml_edit::DocumentMut,
    section: &OverrideSection,
    field: &str,
) -> Result<()> {
    let table = section_table(doc, section)?;
    table.remove(field);
    if let OverrideSection::Overrides(id) = section {
        if table.is_empty() {
            unset_override_table(doc, id);
        }
    }
    Ok(())
}

pub fn unset_override(path: &Path, section: &OverrideSection, field: &str) -> Result<()> {
    let mut doc = read_document(path)?;
    remove_override(&mut doc, section, field)?;
    write_validated(path, &doc)
}

fn chain_array(doc: &mut toml_edit::DocumentMut) -> Result<&mut Array> {
    let post = ensure_table(doc.as_table_mut(), "post")?;
    let chain = post
        .entry("chain")
        .or_insert_with(|| value(Array::new()))
        .as_array_mut()
        .context("[post].chain is not an array")?;
    anyhow::ensure!(
        chain.iter().all(|item| item.is_str()),
        "[post].chain contains a non-string element"
    );
    Ok(chain)
}

fn selected_chain<'a>(
    doc: &'a mut toml_edit::DocumentMut,
    index: usize,
    id: &str,
) -> Result<&'a mut Array> {
    let chain = chain_array(doc)?;
    anyhow::ensure!(
        chain.get(index).and_then(|item| item.as_str()) == Some(id),
        "selected [post].chain member changed"
    );
    Ok(chain)
}

pub fn add_chain_member(path: &Path, id: &str) -> Result<()> {
    let mut doc = read_document(path)?;
    chain_array(&mut doc)?.push(id);
    write_validated(path, &doc)
}

pub fn remove_chain_member(path: &Path, index: usize, id: &str) -> Result<()> {
    let mut doc = read_document(path)?;
    let chain = selected_chain(&mut doc, index, id)?;
    chain.remove(index);
    // 重复成员按位置编辑，只有移除最后一个同名成员才清理共享覆盖。
    if !chain.iter().any(|item| item.as_str() == Some(id)) {
        unset_override_table(&mut doc, id);
    }
    write_validated(path, &doc)
}

fn unset_override_table(doc: &mut toml_edit::DocumentMut, id: &str) -> Option<()> {
    let post = doc.get_mut("post")?.as_table_like_mut()?;
    let ov = post.get_mut("overrides")?.as_table_like_mut()?;
    ov.remove(id);
    if ov.is_empty() {
        post.remove("overrides");
    }
    Some(())
}

pub fn move_chain_member(path: &Path, index: usize, id: &str, dir: MoveDir) -> Result<usize> {
    let mut doc = read_document(path)?;
    let chain = selected_chain(&mut doc, index, id)?;
    let target = match dir {
        MoveDir::Up if index > 0 => index - 1,
        MoveDir::Down if index + 1 < chain.len() => index + 1,
        _ => return Ok(index),
    };
    let moved = chain.remove(index);
    chain.insert_formatted(target, moved);
    write_validated(path, &doc)?;
    Ok(target)
}

pub fn drop_invalid_overrides(path: &Path, invalid: &[(OverrideSection, String)]) -> Result<()> {
    let mut doc = read_document(path)?;
    for (section, field) in invalid {
        remove_override(&mut doc, section, field)?;
    }
    write_validated(path, &doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fs;

    fn temp_profile(body: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("shuohua-compose-{}.toml", ulid::Ulid::generate()));
        fs::write(&path, body).unwrap();
        path
    }

    const BASE: &str = "name = \"Default\"\n[asr]\ninstance = \"doubao\"\n[post]\nchain = [\"zh_filter\", \"deepseek\"]\n";

    proptest! {
        #[test]
        fn appending_preserves_inline_post_chain(
            mut chain in proptest::collection::vec("[a-z][a-z0-9_-]{0,7}", 1..8),
        ) {
            let p = temp_profile(&format!("post = {{ chain = {chain:?} }}\n[asr]\ninstance='apple'\n"));
            add_chain_member(&p, "new_member").unwrap();
            let after = fs::read_to_string(&p).unwrap();
            fs::remove_file(p).unwrap();

            chain.push("new_member".into());
            prop_assert_eq!(crate::config::profile::parse(&after).unwrap().post.chain, chain);
        }

        #[test]
        fn invalid_chain_move_preserves_file(index in 0_usize..3, bad in any::<i32>()) {
            let mut members = vec!["'first'".to_owned(), "'second'".to_owned()];
            members.insert(index, bad.to_string());
            let before = format!("[asr]\ninstance='apple'\n[post]\nchain=[{}]\n", members.join(", "));
            let p = temp_profile(&before);
            let result = move_chain_member(&p, 0, "first", MoveDir::Down);
            let after = fs::read_to_string(&p).unwrap();
            fs::remove_file(p).unwrap();

            prop_assert!(result.is_err());
            prop_assert_eq!(after, before);
        }
    }

    #[test]
    fn removing_an_inline_chain_member_drops_only_its_overrides() {
        let path = temp_profile(
            "post = { chain = ['a', 'b'], overrides = { a = { model = 'one' }, b = { model = 'two' } } }\n[asr]\ninstance = 'apple'\n",
        );
        remove_chain_member(&path, 0, "a").unwrap();
        let body = fs::read_to_string(&path).unwrap();
        let parsed: toml::Value = toml::from_str(&body).unwrap();
        let overrides = &parsed["post"]["overrides"];
        assert!(overrides.get("a").is_none());
        assert_eq!(overrides["b"]["model"].as_str(), Some("two"));
        assert_eq!(
            crate::config::profile::parse(&body).unwrap().post.chain,
            ["b"]
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn appending_to_a_malformed_chain_leaves_the_file_intact() {
        let before = "post = { chain = 'one' }\n[asr]\ninstance = 'apple'\n";
        let path = temp_profile(before);
        assert!(add_chain_member(&path, "new").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn add_and_remove_chain_member_roundtrips() {
        let p = temp_profile(BASE);
        add_chain_member(&p, "openai").unwrap();
        let doc = fs::read_to_string(&p).unwrap();
        assert!(doc.contains("\"openai\""), "{doc}");
        // removing drops the id and any of its overrides
        set_override(
            &p,
            &OverrideSection::Overrides("openai".into()),
            "model",
            value("x"),
        )
        .unwrap();
        remove_chain_member(&p, 2, "openai").unwrap();
        let doc = fs::read_to_string(&p).unwrap();
        assert!(
            !doc.contains("openai"),
            "member and its overrides gone: {doc}"
        );
        // still parses as a Profile
        crate::config::profile::parse(&doc).unwrap();
        let _ = fs::remove_file(p);
    }

    #[test]
    fn set_and_unset_override_targets_correct_table() {
        let p = temp_profile(BASE);
        set_override(
            &p,
            &OverrideSection::Overrides("deepseek".into()),
            "model",
            value("m2"),
        )
        .unwrap();
        set_override(&p, &OverrideSection::Asr, "language", value("zh-CN")).unwrap();
        let doc = fs::read_to_string(&p).unwrap();
        assert!(
            doc.contains("[post.overrides.deepseek]") && doc.contains("m2"),
            "{doc}"
        );
        assert!(doc.contains("language = \"zh-CN\""), "{doc}");
        unset_override(&p, &OverrideSection::Overrides("deepseek".into()), "model").unwrap();
        let doc = fs::read_to_string(&p).unwrap();
        assert!(!doc.contains("m2"), "{doc}");
        let _ = fs::remove_file(p);
    }

    #[test]
    fn stale_member_selection_does_not_change_the_chain() {
        let p = temp_profile(BASE);
        assert!(move_chain_member(&p, 2, "deepseek", MoveDir::Up).is_err());
        assert!(remove_chain_member(&p, 0, "deepseek").is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), BASE);
        fs::remove_file(p).unwrap();
    }

    #[test]
    fn move_chain_member_swaps_order() {
        let p = temp_profile(BASE);
        move_chain_member(&p, 1, "deepseek", MoveDir::Up).unwrap();
        let prof = crate::config::profile::parse(&fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(prof.post.chain, vec!["deepseek", "zh_filter"]);
        let _ = fs::remove_file(p);
    }

    #[test]
    fn set_override_preserves_inline_asr_table() {
        // A hand-authored `asr = { instance = "doubao" }` inline table must not
        // be clobbered when we add a flattened override key.
        let p = temp_profile("name=\"D\"\nasr = { instance = \"doubao\" }\n[post]\nchain=[]\n");
        set_override(&p, &OverrideSection::Asr, "language", value("zh-CN")).unwrap();
        let prof = crate::config::profile::parse(&fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(prof.asr.instance, "doubao");
        assert!(fs::read_to_string(&p).unwrap().contains("zh-CN"));
        let _ = fs::remove_file(p);
    }

    #[test]
    fn drop_invalid_overrides_removes_named_keys() {
        let p = temp_profile("name=\"D\"\n[asr]\ninstance=\"apple\"\napp_key=\"x\"\nlanguage=\"zh\"\n[post]\nchain=[]\n");
        drop_invalid_overrides(&p, &[(OverrideSection::Asr, "app_key".into())]).unwrap();
        let doc = fs::read_to_string(&p).unwrap();
        assert!(
            !doc.contains("app_key") && doc.contains("language"),
            "{doc}"
        );
        let _ = fs::remove_file(p);
    }
}
