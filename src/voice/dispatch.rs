//! 把识别文本送达用户。
//!
//! 两步链路：先写剪贴板（必成功才算 dispatch 成功）→ 再可选 Cmd+V 上屏。
//! Cmd+V 失败不算 dispatch 失败：文本已进剪贴板，用户手动 Cmd+V 即可恢复。
//! 这样 Accessibility 权限被撤、目标 App 拒绝注入等罕见路径上，用户体验
//! 不至于"看着像啥都没干"。
//!
//! 各步骤的日志由本模块自己负责，调用方只看 Result 决定是否记 history.

use crate::platform::{autotype, clipboard};
use anyhow::{Context, Result};

pub fn dispatch(recording_id: &str, text: &str, auto_paste: bool) -> Result<()> {
    dispatch_with(
        recording_id,
        text,
        auto_paste,
        clipboard::write_string,
        autotype::paste,
    )
}

fn dispatch_with(
    recording_id: &str,
    text: &str,
    auto_paste: bool,
    write: impl FnOnce(&str) -> Result<()>,
    paste: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if text.is_empty() {
        // 没识别出文本就别污染剪贴板。voice 层应在调用前就拦掉，这里多一道防线。
        return Ok(());
    }
    write(text).context("write clipboard")?;

    if auto_paste {
        match paste() {
            Ok(()) => {}
            Err(e) => tracing::warn!(
                recording_id,
                error = ?e,
                "auto paste failed; text remains on clipboard"
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn prop_clipboard_success_survives_paste_failure(
            text in "[a-z你好 ]{0,30}", auto in proptest::bool::ANY, writable in proptest::bool::ANY,
        ) {
            let mut copied = None;
            let mut attempted = false;
            let result = dispatch_with("rec", &text, auto, |value| {
                anyhow::ensure!(writable, "clipboard unavailable");
                copied = Some(value.to_owned());
                Ok(())
            }, || {
                attempted = true;
                anyhow::bail!("paste unavailable")
            });
            let should_copy = writable && !text.is_empty();
            assert_eq!(attempted, auto && should_copy);
            assert_eq!(result.is_ok(), writable || text.is_empty());
            assert_eq!(copied, should_copy.then_some(text));
        }
    }
}
