//! 最近搜索只缓存查询词、命中位置和统计。历史正文始终从验证过的分片读取。
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};

use crate::history::jsonl;

use super::{
    matches_term, scan, AggregateStats, FileSetFingerprint, HistoryPageResult, HistoryRecord,
    Hooks, PreparedHistoryQuery, RecordKey,
};

// 最多 32,768 个文件位置，关键词和 ID 另设长度上限。超限时仍要计算全部统计。
const MAX_QUERIES: usize = 4;
const MAX_HITS: usize = 8192;
const MAX_TERM_BYTES: usize = 256;
const MAX_ID_BYTES: usize = 64;

pub(in crate::history::stats) struct SearchIndex {
    pub(in crate::history::stats) fingerprint: FileSetFingerprint,
    recent: VecDeque<Matches>,
}

struct Matches {
    term: Box<str>,
    hits: Vec<Hit>,
    stats: AggregateStats,
}

#[derive(Clone)]
struct Hit {
    key: RecordKey,
    shard: usize,
    offset: u64,
    len: usize,
}

impl Matches {
    fn complete(&self) -> bool {
        self.hits.len() as u64 == self.stats.records
    }

    fn page(&self, query: &PreparedHistoryQuery) -> Option<&[Hit]> {
        // 命中位置按 (started_at, id) 降序。只保存了前缀时不能把末尾误判成最后一页。
        let from = self
            .hits
            .partition_point(|hit| !query.before_cursor(hit.key.started_at, &hit.key.id));
        let end = from + query.limit;
        (end <= self.hits.len() || self.complete())
            .then(|| &self.hits[from..end.min(self.hits.len())])
    }
}

pub(super) fn read(
    cache: &mut Option<SearchIndex>,
    dir: &Path,
    fingerprint: &FileSetFingerprint,
    query: &PreparedHistoryQuery,
    hooks: &Hooks,
    invalidated: &AtomicBool,
) -> Result<HistoryPageResult> {
    let term = query.query.as_deref().expect("full-text search");
    let uncached = || scan(dir, fingerprint, query, hooks, Some(invalidated), |_| {});
    if term.len() > MAX_TERM_BYTES {
        return uncached();
    }
    let index = cache.get_or_insert_with(|| SearchIndex {
        fingerprint: fingerprint.clone(),
        recent: VecDeque::new(),
    });
    if let Some(saved) = index.recent.iter().find(|s| s.term.as_ref() == term) {
        if let Some(page) = saved.page(query) {
            let mut records = Vec::with_capacity(page.len());
            index.visit_hits(page, dir, hooks, invalidated, |_, record| {
                records.push(record)
            })?;
            return Ok(HistoryPageResult {
                records,
                matched: Some(saved.stats.records),
                stats: Some(saved.stats),
            });
        }
        return uncached();
    }
    if query.before.is_some() {
        return uncached();
    }

    let mut hits = Vec::new();
    // 只有保存了所有命中的短词才能缩小候选集。
    let prefix = index
        .recent
        .iter()
        .filter(|s| s.complete() && term.starts_with(s.term.as_ref()))
        .min_by_key(|s| s.hits.len());
    let page = if let Some(prev) = prefix {
        let finder = memchr::memmem::Finder::new(term);
        let mut records = Vec::with_capacity(query.limit);
        let mut stats = AggregateStats::default();
        index.visit_hits(&prev.hits, dir, hooks, invalidated, |hit, record| {
            if matches_term(&record, &finder) {
                hits.push(hit.clone());
                stats.add_record(&record);
                if records.len() < query.limit {
                    records.push(record);
                }
            }
        })?;
        HistoryPageResult {
            records,
            matched: Some(stats.records),
            stats: Some(stats),
        }
    } else {
        let mut full = false;
        scan(dir, fingerprint, query, hooks, Some(invalidated), |entry| {
            // 只缓存按分页顺序排列的连续前缀，后续命中仍计入聚合统计。
            if full || hits.len() == MAX_HITS || entry.record.id.len() > MAX_ID_BYTES {
                full = true;
                return;
            }
            hits.push(Hit {
                key: RecordKey::from(&entry.record),
                shard: entry.shard,
                offset: entry.offset,
                len: entry.len,
            });
        })?
    };
    if index.recent.len() == MAX_QUERIES {
        index.recent.pop_front();
    }
    index.recent.push_back(Matches {
        term: term.into(),
        hits,
        stats: page.stats.expect("full-text stats"),
    });
    Ok(page)
}

impl SearchIndex {
    fn visit_hits(
        &self,
        hits: &[Hit],
        dir: &Path,
        hooks: &Hooks,
        invalidated: &AtomicBool,
        mut visit: impl FnMut(&Hit, HistoryRecord),
    ) -> Result<()> {
        let mut buf = Vec::new();
        // 按查询顺序访问相邻的同分片记录，始终只持有一个文件。
        for group in hits.chunk_by(|a, b| a.shard == b.shard) {
            let path = dir.join(&self.fingerprint.0[group[0].shard].name);
            let mut file =
                File::open(&path).with_context(|| format!("read history {}", path.display()))?;
            for hit in group {
                if invalidated.load(Ordering::Relaxed) {
                    bail!("history changed during search");
                }
                file.seek(SeekFrom::Start(hit.offset))
                    .context("seek history record")?;
                buf.resize(hit.len, 0);
                file.read_exact(&mut buf).context("read history record")?;
                hooks.after_read_file();
                let record = jsonl::parse_record(&buf)
                    .with_context(|| format!("parse history line in {}", path.display()))?;
                visit(hit, record);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufWriter, Write};
    use std::sync::{atomic::AtomicUsize, Arc};

    use time::macros::{datetime, offset};

    use super::*;
    use crate::history::{
        stats::tests_support::{record, TestHooks},
        HistoryQuery, HistoryService,
    };

    const AT: time::OffsetDateTime = datetime!(2026-06-12 00:00 UTC);

    fn write_history(records: impl IntoIterator<Item = HistoryRecord>) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("shuohua-search-{}", ulid::Ulid::generate()));
        fs::create_dir_all(&dir).unwrap();
        let mut file = BufWriter::new(File::create(dir.join("2026-06.jsonl")).unwrap());
        for record in records {
            serde_json::to_writer(&mut file, &record).unwrap();
            writeln!(file).unwrap();
        }
        file.flush().unwrap();
        dir
    }

    fn query(term: &str) -> HistoryQuery {
        HistoryQuery {
            query: Some(term.into()),
            ..Default::default()
        }
    }

    #[test]
    fn truncated_hits_preserve_deep_pages_and_narrower_matches() {
        let count = MAX_HITS + 7;
        let dir = write_history((0..count).map(|i| {
            let text = if i == 2 { "target extra" } else { "target" };
            record(&format!("{i:05}"), AT, text)
        }));
        let service = HistoryService::with_dir(dir.clone());
        let first = service.page(query("target")).unwrap();
        assert_eq!(first.matched, Some(count as u64));
        assert_eq!(first.stats.unwrap().words, count as u64 + 1);
        {
            let inner = service.inner.lock().unwrap();
            let saved = &inner.search_index.as_ref().unwrap().recent[0];
            assert_eq!(saved.hits.len(), MAX_HITS);
            assert!(!saved.complete());
        }
        let page = service
            .page(HistoryQuery {
                before: Some(AT),
                before_id: Some("00008".into()),
                limit: 4,
                ..query("target")
            })
            .unwrap();
        assert_eq!(
            page.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["00007", "00006", "00005", "00004"]
        );
        assert_eq!(page.stats, first.stats);
        let narrow = service.page(query("target extra")).unwrap();
        assert_eq!(narrow.matched, Some(1));
        assert_eq!(narrow[0].id, "00002");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oversized_terms_and_ids_limit_retention_without_losing_results() {
        let term = "x".repeat(MAX_TERM_BYTES + 1);
        let id = format!("b{}", "x".repeat(MAX_ID_BYTES));
        let dir = write_history([
            record("a", AT, "word extra"),
            record(&id, AT, "word"),
            record("c", AT, &format!("word {term}")),
        ]);
        let service = HistoryService::with_dir(dir.clone());
        assert_eq!(service.page(query(&term)).unwrap().matched, Some(1));
        assert!(service.inner.lock().unwrap().search_index.is_none());
        let all = service.page(query("word")).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[1].id, id);
        {
            let inner = service.inner.lock().unwrap();
            let saved = &inner.search_index.as_ref().unwrap().recent[0];
            assert_eq!(saved.hits.len(), 1);
            assert_eq!(saved.hits[0].key.id, "c");
        }
        assert_eq!(service.page(query("word")).unwrap(), all);
        assert_eq!(service.page(query("word extra")).unwrap()[0].id, "a");
        for i in 0..MAX_QUERIES {
            service.page(query(&format!("none{i}"))).unwrap();
        }
        let inner = service.inner.lock().unwrap();
        let saved = &inner.search_index.as_ref().unwrap().recent;
        assert_eq!(saved.len(), MAX_QUERIES);
        assert_eq!(saved[0].term.as_ref(), "none0");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn narrower_search_reads_only_complete_candidates_then_only_the_requested_page() {
        let dir = write_history([
            record("a", AT, "Rust language"),
            record("b", AT, "Rust library"),
            record("c", AT, "other"),
        ]);
        let reads = Arc::new(AtomicUsize::new(0));
        let hooks = TestHooks::default().with_after_read_file({
            let reads = reads.clone();
            move || {
                reads.fetch_add(1, Ordering::Relaxed);
            }
        });
        let service = HistoryService::with_test_hooks(dir.clone(), offset!(+0), hooks);
        assert_eq!(service.page(query("rust")).unwrap().matched, Some(2));
        reads.store(0, Ordering::Relaxed);
        let page = service.page(query("RUST LAN")).unwrap();
        assert_eq!(page.matched, Some(1));
        assert_eq!(page[0].id, "a");
        assert_eq!(reads.swap(0, Ordering::Relaxed), 2);
        assert_eq!(service.page(query("rust lan")).unwrap(), page);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fast_match_preserves_lowercase_and_cross_field_semantics() {
        for (raw, text) in [("ΟΣ", "ΟΣ"), ("İ\nRust", "K 中文"), ("", "")] {
            let mut row = record("ID", AT, text);
            row.asr.text = raw.to_owned();
            let joined = format!("ID\ncom.example.App\n{raw}\n{text}").to_lowercase();
            for term in [
                "", "ID\nCom", "APP\n", "ος", "οσ", "Σ", "ς\nο", "İ\nR", "Rust\nk", "K 中文",
                "中文\n", "\n\n", "missing",
            ] {
                let term = term.to_lowercase();
                assert_eq!(
                    matches_term(&row, &memchr::memmem::Finder::new(&term)),
                    joined.contains(&term),
                    "{term:?} in {joined:?}"
                );
            }
        }
    }
}
