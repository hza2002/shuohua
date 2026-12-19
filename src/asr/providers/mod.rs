//! ASR provider 实现。每个 provider 一个子模块。

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::asr::types::{AsrError, AsrEvent, AsrSession, LanguageMode, SessionCtx};
use crate::asr::AsrProvider;
use crate::config::asr::instance::{resolve_instance_in_root, AsrInstance, AsrKind};
use crate::config::asr::LocalVadMode;

pub mod aliyun;
#[cfg(target_os = "macos")]
pub mod apple;
pub mod doubao;
pub mod tencent;

pub(crate) const SESSION_IO_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) async fn bounded_session_io<T, E>(
    cancel: &tokio_util::sync::CancellationToken,
    operation: &'static str,
    future: impl Future<Output = Result<T, E>>,
) -> Result<T, AsrError>
where
    E: std::fmt::Display,
{
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AsrError::Canceled),
        result = tokio::time::timeout(SESSION_IO_TIMEOUT, future) => match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(AsrError::Network(format!("{operation}: {error}"))),
            Err(_) => Err(AsrError::TransportTimeout),
        },
    }
}

pub(crate) async fn send_session_command<T: Send>(
    tx: &tokio::sync::mpsc::Sender<T>,
    command: T,
    ended_message: &'static str,
) -> Result<(), AsrError> {
    match tokio::time::timeout(SESSION_IO_TIMEOUT, tx.send(command)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(AsrError::Network(ended_message.into())),
        Err(_) => Err(AsrError::TransportTimeout),
    }
}

pub struct ProviderRuntime {
    pub provider: Arc<dyn AsrProvider>,
    pub options: ProviderOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderOptions {
    pub local_vad: LocalVadMode,
    pub open_timeout_ms: u64,
    pub finalize_timeout_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeCheckNotice {
    pub line: &'static str,
}

pub fn build_instance(id: &str, overrides: &toml::value::Table) -> Result<ProviderRuntime> {
    build_in_root(&crate::config::paths::root_dir(), id, overrides)
}

pub(crate) fn build_in_root(
    root: &std::path::Path,
    id: &str,
    overrides: &toml::value::Table,
) -> Result<ProviderRuntime> {
    let instance = resolve_instance_in_root(root, id).context("resolve ASR instance")?;
    build_from_instance(&instance, overrides)
}

pub fn build_from_instance(
    instance: &AsrInstance,
    overrides: &toml::value::Table,
) -> Result<ProviderRuntime> {
    #[cfg(not(target_os = "macos"))]
    if instance.kind == AsrKind::Apple {
        anyhow::bail!("Apple ASR provider is only implemented on macOS");
    }
    ProviderSetup::load(instance, Some(overrides))
        .map(|setup| setup.runtime)
        .with_context(|| {
            format!(
                "init {} provider from {}",
                instance.kind.as_str(),
                instance.path.display()
            )
        })
}

/// 录音、doctor 与 TUI 用同一组构造函数。只有显式连通性检查才发送探测帧。
pub(crate) struct ProviderSetup {
    pub runtime: ProviderRuntime,
    pub notice: Option<RuntimeCheckNotice>,
    kind: AsrKind,
}

impl ProviderSetup {
    pub fn load(instance: &AsrInstance, overrides: Option<&toml::value::Table>) -> Result<Self> {
        let path = &instance.path;
        let kind = instance.kind;
        let (options, provider, notice): (ProviderOptions, Arc<dyn AsrProvider>, _) = match kind {
            #[cfg(target_os = "macos")]
            AsrKind::Apple => {
                let p = apple::AppleProvider::new_from_path_with_overrides(path, overrides)?;
                let notice = p.runtime_check_notice();
                (p.options(), Arc::new(p), notice)
            }
            #[cfg(not(target_os = "macos"))]
            AsrKind::Apple => anyhow::bail!("Apple ASR provider is only implemented on macOS"),
            AsrKind::Aliyun => {
                let p = aliyun::AliyunProvider::new_from_path_with_overrides(path, overrides)?;
                (p.options(), Arc::new(p), None)
            }
            AsrKind::Doubao => {
                let p = doubao::DoubaoProvider::new_from_path_with_overrides(path, overrides)?;
                (p.options(), Arc::new(p), None)
            }
            AsrKind::Tencent => {
                let p = tencent::TencentProvider::new_from_path_with_overrides(path, overrides)?;
                (p.options(), Arc::new(p), None)
            }
        };
        Ok(Self {
            runtime: ProviderRuntime { provider, options },
            kind,
            notice,
        })
    }

    pub async fn check_runtime(&self, hotwords: Vec<String>) -> Result<(), AsrError> {
        let ctx = SessionCtx {
            language: LanguageMode::Multilingual {
                hint: vec!["zh-CN".to_string(), "en-US".to_string()],
            },
            hotwords,
        };
        let (session, events) = tokio::time::timeout(
            Duration::from_millis(self.runtime.options.open_timeout_ms),
            self.runtime.provider.open(ctx),
        )
        .await
        .map_err(|_| AsrError::OpenTimeout)??;
        Self::probe_session(
            self.kind,
            session,
            events,
            self.runtime.options.finalize_timeout_ms,
        )
        .await
    }

    async fn probe_session(
        kind: AsrKind,
        mut session: Box<dyn AsrSession>,
        mut events: tokio::sync::mpsc::Receiver<AsrEvent>,
        finalize_timeout_ms: u64,
    ) -> Result<(), AsrError> {
        // Apple 的 helper 仅需结束帧。云端用 100ms 静音测试音频帧是否被接受。
        let pcm: &[i16] = if kind == AsrKind::Apple {
            &[]
        } else {
            &[0; 1600]
        };
        tokio::time::timeout(SESSION_IO_TIMEOUT, session.send_pcm(pcm, true))
            .await
            .map_err(|_| AsrError::TransportTimeout)??;
        let done = tokio::time::timeout(Duration::from_millis(finalize_timeout_ms), async {
            while let Some(event) = events.recv().await {
                match event {
                    AsrEvent::Done => return Ok(()),
                    AsrEvent::Error { err } => return Err(err),
                    AsrEvent::Partial { .. }
                    | AsrEvent::Segment { .. }
                    | AsrEvent::Final { .. } => {}
                }
            }
            let source = if kind == AsrKind::Apple {
                "helper"
            } else {
                "stream"
            };
            Err(AsrError::Protocol(format!(
                "{} {source} closed before done",
                kind.as_str()
            )))
        })
        .await
        .unwrap_or(Err(AsrError::Timeout));
        let closed = tokio::time::timeout(SESSION_IO_TIMEOUT, session.close())
            .await
            .unwrap_or(Err(AsrError::TransportTimeout));
        done.and(closed)
    }
}

fn connect_error(error: tokio_tungstenite::tungstenite::Error) -> AsrError {
    use tokio_tungstenite::tungstenite::Error::Http;
    if let Http(response) = &error {
        return match response.status().as_u16() {
            401 | 403 => AsrError::Auth(format!("HTTP {}", response.status())),
            429 => AsrError::Quota,
            code => AsrError::Network(format!("HTTP {code}")),
        };
    }
    AsrError::Network(error.to_string())
}

fn send_error(error: tokio_tungstenite::tungstenite::Error) -> AsrError {
    AsrError::Network(format!("ws send: {error}"))
}

fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn sanitize_remote_error_text(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_was_space = false;
    for ch in text.trim().chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(mapped);
            last_was_space = false;
        }
        if out.chars().count() >= max_chars {
            out.push_str("... [truncated]");
            break;
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect_err(result: Result<ProviderRuntime>) -> String {
        match result {
            Ok(_) => panic!("expected error but got Ok"),
            Err(e) => format!("{e:#}"),
        }
    }

    #[test]
    fn build_instance_reports_missing_file_path() {
        let root = std::env::temp_dir().join(format!("shuohua-build-{}", ulid::Ulid::generate()));
        let error = expect_err(build_in_root(&root, "team", &toml::value::Table::new()));
        assert!(error.contains("asr/team.toml"), "{error}");
    }

    #[test]
    fn build_instance_uses_referenced_file_not_type_named_file() {
        let root = std::env::temp_dir().join(format!("shuohua-build-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(root.join("asr")).unwrap();
        std::fs::write(
            root.join("asr/team.toml"),
            "type = \"doubao\"\napp_key = \"\"\naccess_key = \"\"\n",
        )
        .unwrap();
        let error = expect_err(build_in_root(&root, "team", &toml::value::Table::new()));
        assert!(error.contains("team.toml"), "{error}");
        assert!(!error.contains("doubao.toml"), "{error}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn build_rejects_unknown_provider() {
        // "missing" is a valid id format but has no backing file — resolver reports missing file
        let root = std::env::temp_dir().join(format!("shuohua-build-{}", ulid::Ulid::generate()));
        let error = expect_err(build_in_root(&root, "missing", &toml::value::Table::new()));
        assert!(error.contains("missing"), "{error}");
    }

    #[test]
    fn build_rejects_invalid_provider_file_id() {
        let root = std::env::temp_dir().join(format!("shuohua-build-{}", ulid::Ulid::generate()));
        let error = expect_err(build_in_root(&root, "BadName", &toml::value::Table::new()));
        assert!(error.contains("lowercase letter first"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_probe_applies_the_open_deadline_before_waiting_for_done() {
        struct SlowOpen;
        #[async_trait::async_trait]
        impl AsrProvider for SlowOpen {
            fn name(&self) -> &str {
                "slow"
            }
            fn caps(&self) -> crate::asr::types::Caps {
                unreachable!()
            }
            async fn open(
                &self,
                _ctx: SessionCtx,
            ) -> Result<(Box<dyn AsrSession>, tokio::sync::mpsc::Receiver<AsrEvent>), AsrError>
            {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Err(AsrError::Quota)
            }
        }
        let setup = ProviderSetup {
            runtime: ProviderRuntime {
                provider: Arc::new(SlowOpen),
                options: ProviderOptions {
                    local_vad: LocalVadMode::Off,
                    open_timeout_ms: 1000,
                    finalize_timeout_ms: 2000,
                },
            },
            kind: AsrKind::Tencent,
            notice: None,
        };
        let start = tokio::time::Instant::now();
        let result = setup.check_runtime(vec![]).await;
        assert!(matches!(result, Err(AsrError::OpenTimeout)), "{result:?}");
        assert_eq!(start.elapsed(), Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_probe_bounds_io_and_uses_the_configured_aliyun_finalize_deadline() {
        struct SlowSession {
            stall_send: bool,
            stall_close: bool,
        }
        #[async_trait::async_trait]
        impl AsrSession for SlowSession {
            async fn send_pcm(&mut self, pcm: &[i16], is_last: bool) -> Result<(), AsrError> {
                assert!(is_last && pcm.len() == 1600);
                if self.stall_send {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
                Ok(())
            }
            async fn close(self: Box<Self>) -> Result<(), AsrError> {
                if self.stall_close {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
                Ok(())
            }
        }
        for (stall_send, stall_close) in [(false, false), (true, false), (false, true)] {
            let session = Box::new(SlowSession {
                stall_send,
                stall_close,
            });
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            if stall_close {
                tx.try_send(AsrEvent::Done).unwrap();
            }
            let start = tokio::time::Instant::now();
            let result = ProviderSetup::probe_session(AsrKind::Aliyun, session, rx, 3000).await;
            if stall_send || stall_close {
                assert!(matches!(result, Err(AsrError::TransportTimeout)));
                assert_eq!(start.elapsed(), SESSION_IO_TIMEOUT);
            } else {
                assert!(matches!(result, Err(AsrError::Timeout)));
                assert_eq!(start.elapsed(), Duration::from_secs(3));
            }
        }
    }

    #[tokio::test]
    async fn bounded_session_io_times_out_pending_write() {
        let cancel = tokio_util::sync::CancellationToken::new();
        let error = bounded_session_io(
            &cancel,
            "test write",
            std::future::pending::<Result<(), std::io::Error>>(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AsrError::TransportTimeout));
    }

    #[tokio::test]
    async fn bounded_session_io_cancel_wins() {
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let error = bounded_session_io(
            &cancel,
            "test write",
            std::future::pending::<Result<(), std::io::Error>>(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AsrError::Canceled));
    }

    #[tokio::test]
    async fn full_session_command_queue_times_out() {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        tx.send(1).await.unwrap();
        let error = send_session_command(&tx, 2, "ended").await.unwrap_err();
        assert!(matches!(error, AsrError::TransportTimeout));
    }
}
