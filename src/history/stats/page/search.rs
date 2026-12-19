//! 只缓存完整扫描通过的检索字段与行位置。记录本身仍从对应分片读取。
use std::collections::{btree_map::Entry, BTreeMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result};

use super::{
    page_once, scan, searchable_text, AggregateStats, FileSetFingerprint, HistoryPageResult, Hooks,
    PreparedHistoryQuery, RecordKey,
};

const BUDGET: usize = 32 * 1024 * 1024;

pub(in crate::history::stats) struct SearchIndex {
    pub(in crate::history::stats) fingerprint: FileSetFingerprint,
    // 超出预算时只记住指纹，同一批文件不再尝试构建。
    rows: Option<Vec<Row>>,
}

struct Row {
    key: RecordKey,
    shard: usize,
    offset: u64,
    len: usize,
    stats: AggregateStats,
    text: Box<str>,
}

pub(super) fn read(
    cache: &mut Option<SearchIndex>,
    dir: &Path,
    fingerprint: &FileSetFingerprint,
    query: &PreparedHistoryQuery,
    hooks: &Hooks,
) -> Result<HistoryPageResult> {
    let term = query.query.as_deref().expect("full-text search");
    if let Some(index) = cache.as_ref().filter(|i| i.fingerprint == *fingerprint) {
        return match &index.rows {
            Some(rows) => lookup(rows, dir, fingerprint, query, term, hooks),
            None => page_once(dir, fingerprint, query, hooks),
        };
    }
    *cache = None;
    if query.before.is_some() {
        return page_once(dir, fingerprint, query, hooks);
    }
    let mut rows = Some(Vec::new());
    let mut bytes = 0;
    let result = scan(
        dir,
        fingerprint,
        query,
        hooks,
        |shard, offset, len, record| {
            let text = searchable_text(record);
            let matched = text.contains(term);
            if let Some(entries) = &mut rows {
                // Vec 扩容时预留约一倍空位。预算约束常驻行数据，不含排序临时空间。
                bytes += 2 * size_of::<Row>() + record.id.len() + text.len();
                if bytes > BUDGET {
                    rows = None;
                } else {
                    let mut stats = AggregateStats::default();
                    stats.add_record(record);
                    entries.push(Row {
                        key: RecordKey::from(record),
                        shard,
                        offset,
                        len,
                        stats,
                        text: text.into_boxed_str(),
                    });
                }
            }
            matched
        },
    )?;
    if let Some(entries) = &mut rows {
        // 与分页堆同序，同一分片内相同键保留倒序读取顺序。
        entries.sort_by(|a, b| b.key.cmp(&a.key).then_with(|| b.shard.cmp(&a.shard)));
    }
    *cache = Some(SearchIndex {
        fingerprint: fingerprint.clone(),
        rows,
    });
    Ok(result)
}

fn lookup(
    rows: &[Row],
    dir: &Path,
    fingerprint: &FileSetFingerprint,
    query: &PreparedHistoryQuery,
    term: &str,
    hooks: &Hooks,
) -> Result<HistoryPageResult> {
    let finder = memchr::memmem::Finder::new(term);
    let mut records = Vec::with_capacity(query.limit);
    let mut stats = AggregateStats::default();
    let mut files = BTreeMap::new();
    let mut buf = Vec::new();
    for row in rows {
        if finder.find(row.text.as_bytes()).is_none() {
            continue;
        }
        stats.add_stats(row.stats);
        if records.len() == query.limit || !query.before_cursor(row.key.started_at, &row.key.id) {
            continue;
        }
        let name = &fingerprint.0[row.shard].name;
        let file = match files.entry(row.shard) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let path = dir.join(name);
                e.insert(
                    File::open(&path)
                        .with_context(|| format!("read history {}", path.display()))?,
                )
            }
        };
        file.seek(SeekFrom::Start(row.offset))
            .context("seek history record")?;
        buf.resize(row.len, 0);
        file.read_exact(&mut buf).context("read history record")?;
        hooks.after_read_file();
        records.push(
            serde_json::from_slice(&buf)
                .with_context(|| format!("parse history line in {name}"))?,
        );
    }
    Ok(HistoryPageResult {
        records,
        matched: Some(stats.records),
        stats: Some(stats),
    })
}
