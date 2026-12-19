//! 分页按字节倒序切行，拼接完成后再由游标校验 UTF-8 和记录顺序。
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result};

const CHUNK_SIZE: usize = if cfg!(feature = "history-reverse") {
    16 * 1024
} else {
    1024
};

pub(super) struct ReverseLine<'a> {
    pub(super) offset: u64,
    pub(super) bytes: &'a [u8],
    pub(super) is_final_unterminated: bool,
}

pub(super) struct ReverseLineReader {
    file: fs::File,
    position: u64,
    buffer: Vec<u8>,
    end: usize,
    yielded_tail: bool,
}

impl ReverseLineReader {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let file =
            fs::File::open(path).with_context(|| format!("read history {}", path.display()))?;
        Self::from_file(file).with_context(|| format!("seek history {}", path.display()))
    }

    pub(super) fn from_file(mut file: fs::File) -> Result<Self> {
        let position = file.seek(SeekFrom::End(0))?;
        Ok(Self {
            file,
            position,
            buffer: Vec::new(),
            end: 0,
            yielded_tail: false,
        })
    }

    pub(super) fn next_line(&mut self) -> Result<Option<ReverseLine<'_>>> {
        loop {
            let end = self.end;
            let newline = memchr::memrchr(b'\n', &self.buffer[..end]);
            if newline.is_some() || self.position == 0 {
                if end == 0 {
                    return Ok(None);
                }
                self.end = newline.unwrap_or(0);
                // 文件以换行结尾时，第一次返回的是空行，调用方会跳过它。
                let start = newline.map_or(0, |i| i + 1);
                let is_final_unterminated = !self.yielded_tail && start < end;
                self.yielded_tail = true;
                return Ok(Some(ReverseLine {
                    offset: self.position + start as u64,
                    bytes: &self.buffer[start..end],
                    is_final_unterminated,
                }));
            }

            // 跨块长行每次至少翻倍，避免反复搬移和扫描越来越长的尾部。
            let read_len = self.position.min(end.max(CHUNK_SIZE) as u64) as usize;
            self.position -= read_len as u64;
            self.buffer.resize(end + read_len, 0);
            self.buffer.copy_within(..end, read_len);
            self.end = end + read_len;
            self.file
                .seek(SeekFrom::Start(self.position))
                .context("seek history chunk")?;
            self.file
                .read_exact(&mut self.buffer[..read_len])
                .context("read history chunk")?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_lines_preserve_bytes_and_tail_across_block_boundaries() {
        let path = std::env::temp_dir().join(format!("reverse-{}", ulid::Ulid::generate()));
        for len in [
            1,
            CHUNK_SIZE - 1,
            CHUNK_SIZE,
            CHUNK_SIZE + 1,
            CHUNK_SIZE * 5 + 2,
        ] {
            for terminated in [true, false] {
                let mut input = b"a\n\nb\r\n".to_vec();
                input.extend("跨块🦀".as_bytes().iter().cycle().take(len));
                if terminated {
                    input.push(b'\n');
                }
                fs::write(&path, &input).unwrap();
                let mut reader = ReverseLineReader::open(&path).unwrap();
                for (i, expected) in input.rsplit(|&byte| byte == b'\n').enumerate() {
                    let line = reader.next_line().unwrap().unwrap();
                    assert_eq!(line.bytes, expected);
                    assert_eq!(line.is_final_unterminated, i == 0 && !terminated);
                }
                assert!(reader.next_line().unwrap().is_none());
            }
        }
        fs::remove_file(path).unwrap();
    }
}
