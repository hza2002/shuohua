//! 正向扫描只供统计和清理预览使用。删除重写必须严格拒绝坏尾行。
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result};

use super::HistoryRecord;

pub(super) fn visit(
    path: &Path,
    mut visit_record: impl FnMut(HistoryRecord, usize) -> Result<()>,
) -> Result<()> {
    let read_error = || format!("read history {}", path.display());
    let mut visit_line = |line: &str, line_no| {
        if line.trim().is_empty() {
            return Ok(());
        }
        match serde_json::from_str(line) {
            Ok(record) => visit_record(record, line_no),
            Err(error) if !line.ends_with('\n') => {
                tracing::warn!(path = %path.display(), %error, "ignoring truncated final history line");
                Ok(())
            }
            Err(error) => {
                Err(error).with_context(|| format!("parse history line in {}", path.display()))
            }
        }
    };

    if cfg!(feature = "history-stream") {
        let file = fs::File::open(path).with_context(read_error)?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut line = String::new();
        let mut line_no = 0;
        while reader.read_line(&mut line).with_context(read_error)? != 0 {
            line_no += 1;
            visit_line(&line, line_no)?;
            line.clear();
        }
    } else {
        let body = fs::read_to_string(path).with_context(read_error)?;
        for (index, line) in body.split_inclusive('\n').enumerate() {
            visit_line(line, index + 1)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::stats::tests_support::record;
    use time::macros::datetime;

    #[test]
    fn forward_scan_preserves_physical_lines_and_valid_unterminated_tail() {
        let path = std::env::temp_dir().join(format!("history-{}", ulid::Ulid::generate()));
        let first = record(
            "a",
            datetime!(2026-01-01 00:00 UTC),
            &"语音🦀".repeat(10000),
        );
        let last = record("b", datetime!(2026-01-02 00:00 UTC), "last");
        let body = format!(
            "\n{}\r\n  \n{}",
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&last).unwrap()
        );
        fs::write(&path, body).unwrap();
        let mut actual = Vec::new();
        visit(&path, |record, line| {
            actual.push((record, line));
            Ok(())
        })
        .unwrap();
        assert_eq!(actual, [(first, 2), (last, 4)]);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn only_unterminated_invalid_json_can_be_ignored() {
        let path = std::env::temp_dir().join(format!("history-{}", ulid::Ulid::generate()));
        let read = || visit(&path, |_, _| panic!("no valid record"));
        fs::write(&path, b"{").unwrap();
        read().unwrap();
        fs::write(&path, b"{\n").unwrap();
        assert!(read()
            .unwrap_err()
            .to_string()
            .contains("parse history line"));
        fs::write(&path, b"\xff").unwrap();
        assert!(read().unwrap_err().to_string().contains("read history"));
        fs::remove_file(path).unwrap();
    }
}
