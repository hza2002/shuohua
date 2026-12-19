//! HistoryService 分页、搜索和多分片归并。只有经过文件集复查的结果能离开此模块。
mod search;
pub(super) use search::SearchIndex;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use time::OffsetDateTime;

use super::{
    reconcile_if_initialized, validate_record, AggregateStats, FileSetFingerprint, HistoryEvent,
    HistoryPageResult, HistoryService, Hooks,
};
use crate::history::{
    jsonl, reverse::ReverseLineReader, HistoryQuery, HistoryRecord, DEFAULT_HISTORY_PAGE_LIMIT,
    MAX_HISTORY_PAGE_LIMIT,
};

impl HistoryService {
    pub fn page(&self, query: HistoryQuery) -> Result<HistoryPageResult> {
        self.with_events(|events| self.page_stable(query, events))
    }

    fn page_stable(
        &self,
        query: HistoryQuery,
        events: &mut Vec<HistoryEvent>,
    ) -> Result<HistoryPageResult> {
        // 全文搜索仍然串行，先等搜索锁，再取操作锁。append 和 resume 只取操作锁。
        let gate = query.query.is_some().then(|| {
            self.search_gate
                .lock()
                .expect("history search lock poisoned")
        });
        let lock = || self.inner.lock().expect("history service lock poisoned");
        let mut inner = lock();
        reconcile_if_initialized(&mut inner, events)?;
        let query = PreparedHistoryQuery::new(query)?;
        for attempt in 0..2 {
            inner.hooks.before_scan_attempt();
            let before = inner.fingerprint()?;
            let mut pending = None;
            let read = if gate.is_some() && attempt == 0 {
                // 只有首次搜索在锁外读。与写入相撞时丢弃结果，持锁重试一次。
                let dir = inner.dir.clone();
                let hooks = inner.hooks.clone();
                pending = inner.search_index.take();
                let invalidated = inner.search_invalidated.clone();
                invalidated.store(false, Ordering::Relaxed);
                drop(inner);
                let result =
                    search::read(&mut pending, &dir, &before, &query, &hooks, &invalidated);
                inner = lock();
                result
            } else {
                scan(&inner.dir, &before, &query, &inner.hooks, None, |_| {})
            };
            match read {
                Ok(page) if inner.fingerprint()? == before => {
                    // 只发布首次读前后指纹一致的索引，重试不复用失败的快照。
                    if gate.is_some() && !inner.search_invalidated.load(Ordering::Relaxed) {
                        inner.search_index = pending;
                    }
                    return Ok(page);
                }
                Err(error) if attempt == 1 => bail!("{error}"),
                _ => {}
            }
        }
        bail!("unstable history source during page read")
    }
}

struct PreparedHistoryQuery {
    limit: usize,
    before: Option<OffsetDateTime>,
    before_id: Option<String>,
    query: Option<String>,
}

impl PreparedHistoryQuery {
    fn new(query: HistoryQuery) -> Result<Self> {
        if query.before_id.is_some() && query.before.is_none() {
            bail!("bad_command: before_id requires before");
        }
        Ok(Self {
            limit: normalize_history_limit(query.limit),
            before: query.before,
            before_id: query.before_id,
            query: query.query.map(|value| value.to_lowercase()),
        })
    }

    fn before_cursor(&self, started_at: OffsetDateTime, id: &str) -> bool {
        self.before.is_none_or(|before| {
            started_at < before
                || (started_at == before
                    && self.before_id.as_deref().is_some_and(|cursor| id < cursor))
        })
    }
}

fn normalize_history_limit(limit: usize) -> usize {
    if limit == 0 {
        DEFAULT_HISTORY_PAGE_LIMIT
    } else {
        limit.min(MAX_HISTORY_PAGE_LIMIT)
    }
}

fn scan(
    dir: &Path,
    fingerprint: &FileSetFingerprint,
    query: &PreparedHistoryQuery,
    hooks: &Hooks,
    invalidated: Option<&AtomicBool>,
    mut on_match: impl FnMut(&HeapEntry),
) -> Result<HistoryPageResult> {
    // matched 和 stats 属于整个查询，只有进入分页归并的记录受游标限制。
    let mut stats = query.query.as_ref().map(|_| AggregateStats::default());
    let finder = query.query.as_deref().map(memchr::memmem::Finder::new);
    let mut includes = |record: &HistoryRecord| {
        if invalidated.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            bail!("history changed during search");
        }
        if finder
            .as_ref()
            .is_some_and(|term| !matches_term(record, term))
        {
            return Ok(false);
        }
        if let Some(stats) = &mut stats {
            stats.add_record(record);
        }
        Ok(query.before_cursor(record.started_at, &record.id))
    };
    let mut heap = std::collections::BinaryHeap::new();
    for (shard, entry) in fingerprint.0.iter().enumerate() {
        let cursor = ShardCursor::new(dir.join(&entry.name), hooks.clone(), shard)?;
        if let Some(entry) = cursor.next_matching(&mut includes)? {
            heap.push(entry);
        }
    }

    let mut records = Vec::with_capacity(query.limit);
    while query.query.is_some() || records.len() < query.limit {
        let Some(entry) = heap.pop() else {
            break;
        };
        on_match(&entry);
        if records.len() < query.limit {
            records.push(entry.record);
        }
        if let Some(cursor) = entry.cursor {
            if let Some(next) = cursor.next_matching(&mut includes)? {
                heap.push(next);
            }
        }
    }

    Ok(HistoryPageResult {
        records,
        matched: stats.map(|s| s.records),
        stats,
    })
}

struct ShardCursor {
    path: PathBuf,
    shard: usize,
    reader: ReverseLineReader,
    hooks: Hooks,
    last_key: Option<RecordKey>,
}

impl ShardCursor {
    fn new(path: PathBuf, hooks: Hooks, shard: usize) -> Result<Self> {
        Ok(Self {
            reader: ReverseLineReader::open(&path)?,
            path,
            shard,
            hooks,
            last_key: None,
        })
    }

    fn next_matching(
        mut self,
        includes: &mut impl FnMut(&HistoryRecord) -> Result<bool>,
    ) -> Result<Option<HeapEntry>> {
        while let Some(line) = self.reader.next_line()? {
            self.hooks.after_read_file();
            if line.bytes.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let record = match jsonl::parse_record(line.bytes) {
                Ok(record) => record,
                Err(error) if line.is_final_unterminated => {
                    tracing::warn!(
                        path = %self.path.display(),
                        error = %error,
                        "ignoring truncated final history line"
                    );
                    continue;
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("parse history line in {}", self.path.display()));
                }
            };
            validate_record(&record, &self.path, 0)?;
            let key = RecordKey::from(&record);
            if self.last_key.as_ref().is_some_and(|last| &key > last) {
                bail!(
                    "history records are not monotonic by (started_at,id) in {}",
                    self.path.display()
                );
            }
            self.last_key = Some(key);
            if includes(&record)? {
                // 到达分片首行时只保留记录，立即释放文件和倒读缓冲。
                return Ok(Some(HeapEntry {
                    record,
                    shard: self.shard,
                    offset: line.offset,
                    len: line.bytes.len(),
                    cursor: (line.offset != 0).then_some(self),
                }));
            }
        }
        Ok(None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RecordKey {
    started_at: OffsetDateTime,
    id: String,
}

impl From<&HistoryRecord> for RecordKey {
    fn from(record: &HistoryRecord) -> Self {
        Self {
            started_at: record.started_at,
            id: record.id.clone(),
        }
    }
}

struct HeapEntry {
    record: HistoryRecord,
    offset: u64,
    len: usize,
    shard: usize,
    cursor: Option<ShardCursor>,
}

impl HeapEntry {
    fn key(&self) -> (OffsetDateTime, &str, usize) {
        (self.record.started_at, &self.record.id, self.shard)
    }
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for HeapEntry {}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

fn matches_term(record: &HistoryRecord, term: &memchr::memmem::Finder) -> bool {
    let fields = [
        record.id.as_str(),
        record.app.as_deref().unwrap_or_default(),
        record.asr.text.as_str(),
        &record.text,
    ];
    // 保留跨字段的换行查询；其他查询跳过重复的原始转写。
    let fields = if record.asr.text == record.text && !term.needle().contains(&b'\n') {
        &fields[..3]
    } else {
        &fields[..]
    };
    fields
        .iter()
        .any(|field| term.find(field.as_bytes()).is_some())
        || term
            .find(fields.join("\n").to_lowercase().as_bytes())
            .is_some()
}
