//! Reads memory context from the loaded thread's resolved version, without fallback.

use super::*;
use codex_app_server_protocol::ThreadMemoryObservation;
use codex_app_server_protocol::ThreadMemoryObserveParams;
use codex_app_server_protocol::ThreadMemoryObserveResponse;
use codex_app_server_protocol::ThreadMemoryPartition;
use codex_app_server_protocol::ThreadMemoryReadParams;
use codex_app_server_protocol::ThreadMemoryReadResponse;
use sha2::Digest;
use sha2::Sha256;

const MAX_AGE: i64 = 30 * 86_400;
const MAX_ENTRIES: usize = 128;
const MAX_BYTES: u64 = 96 * 1024;

// App-server serializes both RPCs by thread. Only digest identifiers and a
// numeric schema control survive the turn. Never store tool inputs or outputs.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    scope: String,
    turn: String,
    change: ThreadMemoryObservation,
    first: Option<(String, String, i64)>,
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
}

fn valid_change(change: &ThreadMemoryObservation) -> bool {
    if ![&change.tool, &change.pattern, &change.fingerprint, &change.proof]
        .into_iter().all(|value| valid_hash(value)) {
        return false;
    }
    let Some([kind, field, old, new]) = change.recipe else {return true;};
    let allowed = match kind {
        1 => old > 0 && new > 0,
        2 => old <= 1 && new <= 1,
        3 => old <= 255 && new <= 255,
        _ => false,
    };
    allowed && old != new && field < 256
        && change.pattern == digest(format!("[{kind},{field}]"))
        && change.fingerprint == digest(format!("[{kind},{field},{old},{new}]"))
}

fn linked(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {return true;}
    }
    meta.is_symlink()
}

fn unavailable() -> JSONRPCErrorError {
    internal_error("private memory partition unavailable")
}

struct Partition {
    root: PathBuf,
    turn: String,
    scope: String,
    records: Vec<Evidence>,
}

impl Partition {
    async fn open(thread: &CodexThread, id: &str, binding: ThreadMemoryPartition, write: bool)
        -> Result<Self, JSONRPCErrorError> {
        let config = thread.config().await;
        if config.model_provider_id != "gamesprout" || config.features.enabled(Feature::MemoryTool)
            || config.memories.generate_memories || config.memories.use_memories
            || !valid_hash(&binding.project) || !valid_hash(&binding.provider)
            || !valid_hash(&binding.scope)
            || thread.current_turn_model(&binding.turn_id).await.as_deref() != Some(binding.model.as_str()) {
            return Err(invalid_request("memory requires a matching active host turn"));
        }
        let key = digest(serde_json::to_vec(&[id, &binding.project, &binding.provider, &binding.model])
            .map_err(|_| unavailable())?);
        let parent = config.codex_home.as_path().join("thread-memories");
        let root = parent.join(key);
        let mut partition = Self {
            root,
            turn: digest(binding.turn_id),
            scope: binding.scope,
            records: Vec::new(),
        };
        let directory = partition.root.clone();
        for path in [&parent, &directory] {
            if write && let Err(err) = tokio::fs::create_dir(path).await
                && err.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(unavailable());
            }
            match tokio::fs::symlink_metadata(path).await {
                Ok(meta) if meta.is_dir() && !linked(&meta) => (),
                Err(err) if !write && err.kind() == std::io::ErrorKind::NotFound => return Ok(partition),
                _ => return Err(unavailable()),
            }
        }
        match tokio::fs::symlink_metadata(partition.root.join("memory_summary.md")).await {
            Ok(meta) if meta.is_file() && !linked(&meta) && meta.len() <= MAX_BYTES => (),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(partition),
            _ => return Err(unavailable()),
        }
        let summary = codex_memories_extension::read_partition_summary(&partition.root).await.map_err(|_| unavailable())?;
        let records: Vec<Evidence> = serde_json::from_str(&summary).map_err(|_| unavailable())?;
        if records.len() > MAX_ENTRIES {return Err(unavailable());}
        let now = chrono::Utc::now().timestamp();
        for row in records {
            let at = row.change.verified_at;
            if !valid_hash(&row.scope) || !valid_hash(&row.turn) || row.change.recipe.is_none()
                || !valid_change(&row.change) || at > now
                || row.first.as_ref().is_some_and(|(turn,proof,ts)| !valid_hash(turn)
                    || !valid_hash(proof) || turn == &row.turn || proof == &row.change.proof || *ts > at) {
                return Err(unavailable());
            }
            if at > now - MAX_AGE && row.first.as_ref().is_none_or(|(_,_,ts)| *ts > now - MAX_AGE) {
                partition.records.push(row);
            }
        }
        Ok(partition)
    }

    fn summary(&self) -> Option<String> {
        let items:Vec<_> = self.records.iter().filter(|row| row.scope == self.scope).map(|row| {
            serde_json::json!({
                "tool":row.change.tool, "pattern":row.change.pattern,
                "fingerprint":row.change.fingerprint, "recipe":row.change.recipe,
                "verified":row.first.is_some() && row.turn != self.turn
                    && row.first.as_ref().is_none_or(|(turn,_,_)| turn != &self.turn)
            })
        }).collect();
        (!items.is_empty()).then(||serde_json::Value::Array(items).to_string())
    }

    fn observe(mut self, change:ThreadMemoryObservation) -> Result<&'static str, JSONRPCErrorError> {
        let now = chrono::Utc::now().timestamp();
        if !valid_change(&change) || change.verified_at <= now - MAX_AGE || change.verified_at > now {
            return Err(invalid_request("invalid private memory evidence"));
        }
        let index = self.records.iter().position(|row| {
            row.scope == self.scope && row.change.tool == change.tool && row.change.pattern == change.pattern
        });
        let mut first = None;
        if let Some(index) = index {
            let previous = self.records.remove(index);
            let same = previous.change.fingerprint == change.fingerprint;
            if change.verified_at < previous.change.verified_at || (change.recipe.is_none() && !same) {
                return Ok("ignored");
            }
            if same && change.recipe.is_some() {
                if previous.first.is_some() || previous.change.proof == change.proof || previous.turn == self.turn {
                    return Ok("ignored");
                }
                first = Some((previous.turn,previous.change.proof,previous.change.verified_at));
            }
        } else if change.recipe.is_none() {
            return Ok("ignored");
        }
        let outcome = if change.recipe.is_none() {
            "revoked"
        } else {
            let verified = first.is_some();
            self.records.push(Evidence {scope:self.scope,turn:self.turn,change,first});
            if self.records.len() > MAX_ENTRIES {self.records.remove(0);}
            if verified {"verified"} else {"candidate"}
        };
        let mut temp = tempfile::NamedTempFile::new_in(&self.root).map_err(|_| unavailable())?;
        serde_json::to_writer(temp.as_file_mut(), &self.records).map_err(|_| unavailable())?;
        temp.as_file().sync_all().map_err(|_| unavailable())?;
        temp.persist(self.root.join("memory_summary.md")).map_err(|_| unavailable())?;
        Ok(outcome)
    }
}

impl ThreadRequestProcessor {
    pub(crate) async fn thread_memory_read(
        &self,
        params: ThreadMemoryReadParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let (id, thread) = self.load_thread(&params.thread_id).await?;
        if let Some(binding) = params.partition {
            let partition = Partition::open(&thread, &id.to_string(), binding, false).await?;
            return Ok(Some(ThreadMemoryReadResponse {summary:partition.summary()}.into()));
        }
        let config = thread.config().await;
        let summary =
            if config.model_provider_id != "gamesprout" && config.features.enabled(Feature::MemoryTool) && config.memories.use_memories {
                tokio::fs::read_to_string(
                    config
                        .codex_home
                        .join(config.memories.version.directory_name())
                        .join("memory_summary.md"),
                )
                .await
                .ok()
                .filter(|summary| !summary.trim().is_empty())
            } else {
                None
            };
        Ok(Some(ThreadMemoryReadResponse { summary }.into()))
    }

    pub(crate) async fn thread_memory_observe(
        &self,
        params: ThreadMemoryObserveParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let (id, thread) = self.load_thread(&params.thread_id).await?;
        let partition = Partition::open(&thread, &id.to_string(), params.partition, true).await?;
        let outcome = partition.observe(params.observation)?.to_string();
        Ok(Some(ThreadMemoryObserveResponse { outcome }.into()))
    }
}
