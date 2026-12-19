//! Provider session 收口：发 `send_pcm([], true)`，等 `Final` / `Segment` /
//! `Done`、timeout、cancel、ASR error，把结果归一成 `FinalizeOutcome`。
//!
//! 不负责 dispatch、history、overlay 状态切换；只把 ASR session 的最后一段
//! 数据收齐到 `pending_segments` / `session_final_text`。

use std::time::Duration;
use std::time::Instant;

use tokio::sync::mpsc;

use crate::asr::types::{AsrEvent, AsrSession};
use crate::history::HistoryError;
use crate::overlay::{OverlayCmd, OverlayHandle, TextKind};
use crate::state::StateStore;
use crate::voice::capture::SegmentCapture;
use crate::voice::observer::instant_elapsed_ms;
use crate::voice::CancelSignal;

/// 同一 session 的收集结果。录音、stop drain 和 finalize 只在事件来源与终止条件上不同。
pub(super) struct SessionTranscript<'a> {
    pub segments: &'a mut Vec<SegmentCapture>,
    pub final_text: &'a mut Option<String>,
    pub partial_text: &'a mut String,
    pub pending_overlay_segments: &'a mut usize,
}

#[derive(Debug, Default)]
pub(crate) struct TranscriptDisplay {
    segments: Vec<String>,
    partial: String,
}

impl TranscriptDisplay {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn append_segment(&mut self, text: String) {
        self.segments.push(text);
        self.partial.clear();
    }

    pub(crate) fn replace_recent_segments(&mut self, segments: usize, text: String) {
        let keep = self.segments.len().saturating_sub(segments);
        self.segments.truncate(keep);
        if !text.is_empty() {
            self.segments.push(text);
        }
        self.partial.clear();
    }

    pub(crate) fn set_partial(&mut self, text: String) {
        self.partial = text;
    }

    // send_last 之后仍可能有 Partial 和 Segment，沿用录音期间的快照和上屏规则。
    pub(super) fn apply(
        &mut self,
        event: AsrEvent,
        current: SessionTranscript<'_>,
        started: Instant,
        state: &StateStore,
        recording_id: &str,
        overlay: Option<&OverlayHandle>,
    ) -> Result<(), HistoryError> {
        let command = match event {
            AsrEvent::Final { text } if text.is_empty() => return Ok(()),
            AsrEvent::Final { text } => {
                *current.final_text = Some(text.clone());
                current.partial_text.clear();
                let segments = *current.pending_overlay_segments;
                self.replace_recent_segments(segments, text.clone());
                state.correct_transcript(recording_id, &self.segments);
                *current.pending_overlay_segments = 1;
                OverlayCmd::ReplaceRecentSegments { segments, text }
            }
            // seq 由 trace 保留，展示按 provider 的到达顺序更新。
            AsrEvent::Partial { text, seq: _seq } => {
                *current.partial_text = text.clone();
                self.set_partial(text.clone());
                state.partial(recording_id.to_string(), text.clone());
                OverlayCmd::SetText {
                    text,
                    kind: TextKind::Partial,
                }
            }
            AsrEvent::Segment {
                text,
                started_at,
                ended_at,
            } => {
                current.partial_text.clear();
                state.segment(recording_id.to_string(), text.clone());
                self.append_segment(text.clone());
                *current.pending_overlay_segments += 1;
                current.segments.push(SegmentCapture {
                    text: text.clone(),
                    started_at,
                    ended_at,
                });
                OverlayCmd::AppendSegment { text }
            }
            AsrEvent::Error { err } => {
                return Err(HistoryError {
                    kind: "asr_error".to_string(),
                    msg: err.to_string(),
                })
            }
            AsrEvent::Done => return Ok(()),
        };
        if let Some(overlay) = overlay {
            overlay.send(command);
        }
        emit_stats(self, started, state, recording_id, overlay);
        Ok(())
    }

    pub(crate) fn words(&self) -> u32 {
        let mut text = self.segments.join("");
        text.push_str(&self.partial);
        crate::text_stats::compute(&text).words as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinalizeOutcome {
    Done,
    Canceled,
}

/// 把 voice 视角的 ASR session 收尾原子化。
///
/// 返回值：
///   - `Ok(Done)`：收到 `Done`。
///   - `Ok(Canceled)`：等待期间 `cancel` token 被取消；调用方负责清理。
///   - `Err(asr_send_last)`：`send_pcm(&[], true)` 失败。
///   - `Err(asr_timeout)`：`finalize_timeout_ms` 内未收到 `Done`。
///   - `Err(asr_stream_closed)`：provider 未发 `Done` 就关闭事件通道。
///   - `Err(asr_error)`：provider 在 finalize 阶段报告 terminal error。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finalize_provider_session(
    session: &mut Box<dyn AsrSession>,
    events: &mut mpsc::Receiver<AsrEvent>,
    pending_segments: &mut Vec<SegmentCapture>,
    session_final_text: &mut Option<String>,
    // 与录音主循环的 `current.partial_text` 同源：finalize 阶段（send_last 之后）
    // 才到达的 tentative Partial 也要落进快照，否则「只发过 finalize 期 partial 就
    // asr_timeout」的记录 asr.text 为空、resume 无法恢复。Segment/Final 到达即清。
    session_partial_text: &mut String,
    pending_overlay_segments: &mut usize,
    finalize_timeout_ms: u64,
    cancel: CancelSignal<'_>,
    terminal_error: &mut Option<HistoryError>,
    recording_started_instant: Instant,
    observed_events: &mut Vec<(u64, AsrEvent)>,
    transcript: &mut TranscriptDisplay,
    state: &StateStore,
    recording_id: &str,
    overlay: Option<&OverlayHandle>,
) -> Result<FinalizeOutcome, HistoryError> {
    let timeout = tokio::time::sleep(Duration::from_millis(finalize_timeout_ms));
    tokio::pin!(timeout);
    let send_last = session.send_pcm(&[], true);
    tokio::pin!(send_last);
    let timeout_error = |pending_segments: usize, final_seen: bool| {
        tracing::warn!(
            recording_id,
            timeout_ms = finalize_timeout_ms,
            pending_segments,
            final_seen,
            "ASR finalize timed out"
        );
        HistoryError {
            kind: "asr_timeout".to_string(),
            msg: "timeout waiting final".to_string(),
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(FinalizeOutcome::Canceled),
        _ = &mut timeout => return Err(timeout_error(pending_segments.len(), session_final_text.is_some())),
        result = &mut send_last => {
            if let Err(e) = result {
                return Err(HistoryError {
                    kind: "asr_send_last".to_string(),
                    msg: e.to_string(),
                });
            }
        }
    }

    loop {
        let event = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(FinalizeOutcome::Canceled),
            _ = &mut timeout => return Err(timeout_error(pending_segments.len(), session_final_text.is_some())),
            event = events.recv() => event,
        };
        let Some(event) = event else {
            return Err(HistoryError {
                kind: "asr_stream_closed".to_string(),
                msg: "ASR event stream closed before Done".to_string(),
            });
        };
        if let AsrEvent::Error { err } = &event {
            tracing::error!(recording_id = %recording_id, error = %err, "ASR event error during final");
        }
        observed_events.push((instant_elapsed_ms(recording_started_instant), event.clone()));
        if matches!(event, AsrEvent::Done) {
            return Ok(FinalizeOutcome::Done);
        }
        let current = SessionTranscript {
            segments: pending_segments,
            final_text: session_final_text,
            partial_text: session_partial_text,
            pending_overlay_segments,
        };
        if let Err(error) = transcript.apply(
            event,
            current,
            recording_started_instant,
            state,
            recording_id,
            overlay,
        ) {
            *terminal_error = Some(error.clone());
            return Err(error);
        }
    }
}

pub(crate) fn emit_stats(
    transcript: &TranscriptDisplay,
    recording_started_instant: Instant,
    state: &StateStore,
    recording_id: &str,
    overlay: Option<&OverlayHandle>,
) {
    let words = transcript.words();
    let dur_ms = recording_started_instant.elapsed().as_millis() as u64;
    state.stats(recording_id.to_string(), dur_ms, words);
    if let Some(overlay) = overlay {
        overlay.send(OverlayCmd::SetStats { dur_ms, words });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    use crate::asr::types::AsrError;

    async fn finish_events(
        mut session: Box<dyn AsrSession>,
        mut events: mpsc::Receiver<AsrEvent>,
        control: &crate::voice::SessionControl,
        budget_ms: u64,
        state: &StateStore,
    ) -> Result<FinalizeOutcome, HistoryError> {
        finalize_provider_session(
            &mut session,
            &mut events,
            &mut Vec::new(),
            &mut None,
            &mut String::new(),
            &mut 0,
            budget_ms,
            control.cancel_signal(),
            &mut None,
            Instant::now(),
            &mut Vec::new(),
            &mut TranscriptDisplay::new(),
            state,
            "rec",
            None,
        )
        .await
    }

    #[test]
    fn final_correction_reaches_overlay_and_both_live_and_late_subscribers() {
        use crate::tui::{page::Page, status::StatusPage};
        let state = StateStore::new();
        let (_, mut updates) = state.subscribe_with_snapshot();
        state.set_recording("rec".into(), time::OffsetDateTime::now_utc());
        let (overlay, mut commands) = OverlayHandle::channel();
        let mut display = TranscriptDisplay::new();
        let mut captured = Vec::new();
        let mut final_text = None;
        let mut partial = String::new();
        let mut pending = 0;
        let now = Instant::now();
        let segment = |text: &str| AsrEvent::Segment {
            text: text.into(),
            started_at: now,
            ended_at: now,
        };
        for (step, event) in [
            segment("上一段。"),
            segment("旧"),
            AsrEvent::Partial {
                text: "尾巴".into(),
                seq: 1,
            },
            AsrEvent::Final {
                text: "修订。".into(),
            },
            AsrEvent::Final {
                text: String::new(),
            },
        ]
        .into_iter()
        .enumerate()
        {
            display
                .apply(
                    event,
                    SessionTranscript {
                        segments: &mut captured,
                        final_text: &mut final_text,
                        partial_text: &mut partial,
                        pending_overlay_segments: &mut pending,
                    },
                    now,
                    &state,
                    "rec",
                    Some(&overlay),
                )
                .unwrap();
            if step == 0 {
                // 模拟上一段已经结束，下一次 Final 只能修订本段。
                pending = 0;
                captured.clear();
            }
        }
        let mut model = crate::overlay::OverlayModel::default();
        while let Ok(command) = commands.try_recv() {
            model.apply(command, &Default::default());
        }
        let mut live = StatusPage::new();
        while let Ok(update) = updates.try_recv() {
            live.apply_event(&update.into(), true);
        }
        let (late, _) = state.subscribe_with_snapshot();
        assert_eq!(final_text.as_deref(), Some("修订。"));
        assert_eq!(model.segments, ["上一段。", "修订。"]);
        assert_eq!(live.segments, model.segments);
        assert_eq!(late.segments, model.segments);
        assert!(live.partial.is_empty() && late.partial.is_empty() && model.partial.is_empty());
        assert_eq!((live.words, late.words), (model.words, model.words));
    }

    struct NoopSession;

    #[async_trait]
    impl AsrSession for NoopSession {
        async fn send_pcm(&mut self, _pcm: &[i16], _is_last: bool) -> Result<(), AsrError> {
            Ok(())
        }

        async fn close(self: Box<Self>) -> Result<(), AsrError> {
            Ok(())
        }
    }

    type SendPcmCalls = Arc<Mutex<Vec<(Vec<i16>, bool)>>>;

    struct FinalizingSession {
        calls: SendPcmCalls,
        event_tx: mpsc::Sender<AsrEvent>,
    }

    #[async_trait]
    impl AsrSession for FinalizingSession {
        async fn send_pcm(&mut self, pcm: &[i16], is_last: bool) -> Result<(), AsrError> {
            self.calls.lock().unwrap().push((pcm.to_vec(), is_last));
            if is_last {
                self.event_tx.send(AsrEvent::Done).await.unwrap();
            }
            Ok(())
        }

        async fn close(self: Box<Self>) -> Result<(), AsrError> {
            Ok(())
        }
    }

    struct HangingFinalSendSession;

    #[async_trait]
    impl AsrSession for HangingFinalSendSession {
        async fn send_pcm(&mut self, _pcm: &[i16], is_last: bool) -> Result<(), AsrError> {
            if is_last {
                std::future::pending::<()>().await;
            }
            Ok(())
        }

        async fn close(self: Box<Self>) -> Result<(), AsrError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn channel_close_before_done_is_an_error() {
        let mut session: Box<dyn AsrSession> = Box::new(NoopSession);
        let (event_tx, mut events) = mpsc::channel(1);
        drop(event_tx);
        let mut pending_segments = Vec::new();
        let mut session_final_text = None;
        let mut session_partial_text = String::new();
        let mut pending_overlay_segments = 0;
        let cancel = CancellationToken::new();
        let mut terminal_error = None;
        let started = Instant::now();
        let mut observed_events = Vec::new();
        let mut transcript = TranscriptDisplay::new();

        let error = finalize_provider_session(
            &mut session,
            &mut events,
            &mut pending_segments,
            &mut session_final_text,
            &mut session_partial_text,
            &mut pending_overlay_segments,
            100,
            CancelSignal::new(&cancel),
            &mut terminal_error,
            started,
            &mut observed_events,
            &mut transcript,
            &StateStore::new(),
            "test-recording",
            None,
        )
        .await
        .expect_err("channel close without Done must fail");

        assert_eq!(error.kind, "asr_stream_closed");
    }

    #[tokio::test]
    async fn final_send_is_covered_by_finalize_timeout() {
        let mut session: Box<dyn AsrSession> = Box::new(HangingFinalSendSession);
        let (_event_tx, mut events) = mpsc::channel(1);
        let mut pending_segments = Vec::new();
        let mut session_final_text = None;
        let mut session_partial_text = String::new();
        let mut pending_overlay_segments = 0;
        let cancel = CancellationToken::new();
        let mut terminal_error = None;
        let started = Instant::now();
        let mut observed_events = Vec::new();
        let mut transcript = TranscriptDisplay::new();

        let error = tokio::time::timeout(
            Duration::from_millis(200),
            finalize_provider_session(
                &mut session,
                &mut events,
                &mut pending_segments,
                &mut session_final_text,
                &mut session_partial_text,
                &mut pending_overlay_segments,
                20,
                CancelSignal::new(&cancel),
                &mut terminal_error,
                started,
                &mut observed_events,
                &mut transcript,
                &StateStore::new(),
                "test-recording",
                None,
            ),
        )
        .await
        .expect("finalize timeout must cover final send")
        .unwrap_err();

        assert_eq!(error.kind, "asr_timeout");
    }

    #[tokio::test]
    async fn asr_error_during_finalize_is_returned_even_if_channel_closes() {
        let mut session: Box<dyn AsrSession> = Box::new(NoopSession);
        let (event_tx, mut events) = mpsc::channel(1);
        event_tx
            .send(AsrEvent::Error {
                err: AsrError::Server("provider failed".to_string()),
            })
            .await
            .unwrap();
        drop(event_tx);
        let mut pending_segments = Vec::new();
        let mut session_final_text = None;
        let mut session_partial_text = String::new();
        let mut pending_overlay_segments = 0;
        let cancel = CancellationToken::new();
        let mut terminal_error = None;
        let started = Instant::now();
        let mut observed_events = Vec::new();
        let mut transcript = TranscriptDisplay::new();

        let error = finalize_provider_session(
            &mut session,
            &mut events,
            &mut pending_segments,
            &mut session_final_text,
            &mut session_partial_text,
            &mut pending_overlay_segments,
            100,
            CancelSignal::new(&cancel),
            &mut terminal_error,
            started,
            &mut observed_events,
            &mut transcript,
            &StateStore::new(),
            "test-recording",
            None,
        )
        .await
        .expect_err("ASR error during finalize must fail with original error");

        assert_eq!(error.kind, "asr_error");
        assert_eq!(error.msg, "server: provider failed");
    }

    /// finalize 阶段（send_last 之后）才到达的 tentative Partial 也要落进
    /// `session_partial_text`，这样「只发过 finalize 期 partial 就 asr_timeout」的
    /// 记录仍带可恢复文本（供 resume 续写）。
    #[tokio::test]
    async fn finalize_partial_is_captured_for_recoverable_snapshot() {
        let mut session: Box<dyn AsrSession> = Box::new(NoopSession);
        let (event_tx, mut events) = mpsc::channel(4);
        event_tx
            .send(AsrEvent::Partial {
                text: "half said".to_string(),
                seq: 1,
            })
            .await
            .unwrap();
        let mut pending_segments = Vec::new();
        let mut session_final_text = None;
        let mut session_partial_text = String::new();
        let mut pending_overlay_segments = 0;
        let cancel = CancellationToken::new();
        let mut terminal_error = None;
        let started = Instant::now();
        let mut observed_events = Vec::new();
        let mut transcript = TranscriptDisplay::new();

        let error = finalize_provider_session(
            &mut session,
            &mut events,
            &mut pending_segments,
            &mut session_final_text,
            &mut session_partial_text,
            &mut pending_overlay_segments,
            30,
            CancelSignal::new(&cancel),
            &mut terminal_error,
            started,
            &mut observed_events,
            &mut transcript,
            &StateStore::new(),
            "test-recording",
            None,
        )
        .await
        .expect_err("no Done after finalize partial must time out");

        assert_eq!(error.kind, "asr_timeout");
        assert_eq!(
            session_partial_text, "half said",
            "finalize-phase partial must be captured for the recoverable snapshot"
        );
        assert!(session_final_text.is_none());
    }

    #[tokio::test]
    async fn stop_finalize_sends_last_and_waits_for_done() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (event_tx, mut events) = mpsc::channel(1);
        let mut session: Box<dyn AsrSession> = Box::new(FinalizingSession {
            calls: calls.clone(),
            event_tx,
        });
        let mut pending_segments = Vec::new();
        let mut session_final_text = None;
        let mut session_partial_text = String::new();
        let mut pending_overlay_segments = 0;
        let cancel = CancellationToken::new();
        let mut terminal_error = None;
        let started = Instant::now();
        let mut observed_events = Vec::new();
        let mut transcript = TranscriptDisplay::new();

        let outcome = finalize_provider_session(
            &mut session,
            &mut events,
            &mut pending_segments,
            &mut session_final_text,
            &mut session_partial_text,
            &mut pending_overlay_segments,
            100,
            CancelSignal::new(&cancel),
            &mut terminal_error,
            started,
            &mut observed_events,
            &mut transcript,
            &StateStore::new(),
            "test-recording",
            None,
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        assert_eq!(outcome, FinalizeOutcome::Done);
        assert!(matches!(observed_events.as_slice(), [(_, AsrEvent::Done)]));
        assert!(
            observed_events[0].0 < started.elapsed().as_millis() as u64,
            "observed ASR event timestamp must be captured during finalize, not recomputed later"
        );
        assert_eq!(*calls.lock().unwrap(), vec![(Vec::new(), true)]);
    }

    proptest::proptest! {
        #[test]
        fn prop_provider_error_beats_later_eof_or_done(
            reason in "[a-z你我]{1,32}", done in proptest::bool::ANY,
        ) {
            crate::with_test_clock(async {
                let (tx, rx) = mpsc::channel(2);
                let err = AsrError::Server(reason);
                let expected = err.to_string();
                tx.try_send(AsrEvent::Error { err }).unwrap();
                if done {
                    tx.try_send(AsrEvent::Done).unwrap();
                }
                drop(tx);
                let control = crate::voice::SessionControl::new();
                let error = finish_events(Box::new(NoopSession), rx, &control, 100, &StateStore::new())
                    .await.unwrap_err();
                assert_eq!(error.kind, "asr_error");
                assert_eq!(error.msg, expected);
            });
        }

        #[test]
        fn prop_eof_without_done_is_never_success(
            prefix in proptest::collection::vec("[a-z一二三]{1,8}", 0..12),
        ) {
            crate::with_test_clock(async {
                let (tx, rx) = mpsc::channel(prefix.len() + 1);
                for (seq, text) in prefix.into_iter().enumerate() {
                    tx.try_send(AsrEvent::Partial { text, seq: seq as u64 }).unwrap();
                }
                drop(tx);
                let control = crate::voice::SessionControl::new();
                let error = finish_events(Box::new(NoopSession), rx, &control, 100, &StateStore::new())
                    .await.unwrap_err();
                assert_eq!(error.kind, "asr_stream_closed");
            });
        }

        #[test]
        fn prop_finalize_deadline_includes_last_send(budget_ms in 1u64..60000) {
            crate::with_test_clock(async {
                let (_tx, rx) = mpsc::channel(1);
                let control = crate::voice::SessionControl::new();
                let error = tokio::time::timeout(
                    Duration::from_millis(budget_ms + 10),
                    finish_events(Box::new(HangingFinalSendSession), rx, &control, budget_ms, &StateStore::new()),
                ).await.expect("final send exceeded the finalize budget").unwrap_err();
                assert_eq!(error.kind, "asr_timeout");
            });
        }

        #[test]
        fn prop_last_finalize_partial_remains_visible(
            revisions in proptest::collection::vec("[a-z你好]{1,8}", 1..12),
        ) {
            crate::with_test_clock(async {
                let state = StateStore::new();
                state.set_recording("rec".into(), time::OffsetDateTime::UNIX_EPOCH);
                let (tx, rx) = mpsc::channel(revisions.len() + 1);
                for (seq, text) in revisions.iter().enumerate() {
                    tx.try_send(AsrEvent::Partial { text: text.clone(), seq: seq as u64 }).unwrap();
                }
                let control = crate::voice::SessionControl::new();
                let error = finish_events(Box::new(NoopSession), rx, &control, 100, &state).await.unwrap_err();
                assert_eq!(error.kind, "asr_timeout");
                assert_eq!(&state.snapshot().partial, revisions.last().unwrap());
            });
        }

        #[test]
        fn prop_stop_survives_finalize_until_idle(
            before in 0u64..8, after in 0u64..8, repeats in 1usize..6,
        ) {
            crate::with_test_clock(async {
                let (tx, rx) = mpsc::channel(1);
                let control = crate::voice::SessionControl::new();
                let state = StateStore::new();
                let finalizing = finish_events(Box::new(NoopSession), rx, &control, 500, &state);
                tokio::pin!(finalizing);
                // Poll through the last send, then stop between two groups of partials.
                assert!(futures_util::poll!(&mut finalizing).is_pending());
                for seq in 0..=before + after {
                    if seq == before {
                        for _ in 0..repeats {
                            control.request_stop();
                        }
                    }
                    tx.try_send(AsrEvent::Partial { text: seq.to_string(), seq }).unwrap();
                    assert!(futures_util::poll!(&mut finalizing).is_pending());
                }
                tx.try_send(AsrEvent::Done).unwrap();
                assert_eq!(finalizing.await.unwrap(), FinalizeOutcome::Done);
                assert!(futures_util::poll!(Box::pin(control.stopped())).is_ready());
            });
        }
    }
}
