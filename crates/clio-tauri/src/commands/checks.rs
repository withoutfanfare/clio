//! Replay on the configured store. The saved examples belong to this device.
use crate::{AppState, BackendState, CommandError};
use clio_core::quality::checks::{
    self, Check, Gap, ResultRow,
    files::{self, Saved},
};
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

// Neither the private folder lock nor the local database should occupy
// an async worker while another command is using it.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, CommandError> + Send + 'static,
) -> Result<T, CommandError> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|_| CommandError::Core("Recall check failed.".into()))?
}

fn folder(app: &AppHandle) -> Result<PathBuf, CommandError> {
    app.path()
        .app_local_data_dir()
        .map(|p| p.join("recall-checks"))
        .map_err(|_| CommandError::Config("Private checks folder unavailable.".into()))
}

#[tauri::command]
pub async fn cmd_recall_checks(
    app: AppHandle,
    namespace: String,
) -> Result<Vec<Saved>, CommandError> {
    blocking(move || Ok(files::list(&folder(&app)?, &namespace)?)).await
}

#[tauri::command]
pub async fn cmd_save_recall_check(app: AppHandle, check: Check) -> Result<Saved, CommandError> {
    blocking(move || Ok(files::save(&folder(&app)?, check)?)).await
}

#[tauri::command]
pub async fn cmd_remove_recall_check(
    app: AppHandle,
    namespace: String,
    id: String,
) -> Result<(), CommandError> {
    blocking(move || Ok(files::remove(&folder(&app)?, &namespace, &id)?)).await
}

#[tauri::command]
pub async fn cmd_run_recall_check(app: AppHandle, check: Check) -> Result<ResultRow, CommandError> {
    check.validate()?;
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json("memory_recall_check", serde_json::to_value(&check)?)
            .await;
    }
    blocking(move || run_local(&app.state::<AppState>(), &check)).await
}

fn run_local(state: &AppState, check: &Check) -> Result<ResultRow, CommandError> {
    let model = {
        let local = state.local()?;
        match (&local.settings.embeddings, &local.backend) {
            (clio_core::embeddings::EmbeddingConfig::Local { .. }, BackendState::Ready(b)) => {
                Some((local.settings.scoring.clone(), b.clone()))
            }
            _ => None,
        }
    };
    let embedding = model.and_then(|(scoring, backend)| {
        clio_core::fusion::query_embedding_inline(&scoring, Some(&check.question), |q| {
            Ok((backend.embed_one(q)?, backend.model_name().to_string()))
        })
    });
    let local = state.local()?;
    Ok(checks::run(&local.conn, check, &local.settings, embedding)?)
}

#[tauri::command]
pub async fn cmd_report_gap(app: AppHandle, gap: Gap) -> Result<bool, CommandError> {
    if let Some(remote) = app.state::<AppState>().remote() {
        return remote
            .call_json("memory_report_gap", serde_json::to_value(&gap)?)
            .await;
    }
    blocking(move || {
        let state = app.state::<AppState>();
        let local = state.local()?;
        Ok(checks::report_gap(&local.conn, &gap)?)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    struct SlowBackend {
        started: mpsc::Sender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
    }

    impl clio_core::embeddings::EmbeddingBackend for SlowBackend {
        fn model_name(&self) -> &str {
            "local-fixture"
        }
        fn dimensions(&self) -> usize {
            1
        }
        fn embed_one(&self, _: &str) -> clio_core::error::Result<Vec<f32>> {
            self.started.send(()).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            Ok(vec![1.0])
        }
        fn embed_batch(&self, _: &[String]) -> clio_core::error::Result<Vec<Vec<f32>>> {
            unreachable!()
        }
    }

    #[test]
    fn a_check_leaves_local_state_available_during_inference() {
        let (started, signal) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let mut settings = clio_core::settings::Settings::default();
        settings.scoring.fusion = true;
        let state = AppState::Local(Box::new(Mutex::new(crate::LocalState {
            db_path: PathBuf::new(),
            conn: clio_core::db::open_in_memory().unwrap(),
            settings,
            cache: clio_core::cache::ClioCache::with_defaults(),
            backend: BackendState::Ready(std::sync::Arc::new(SlowBackend {
                started,
                resume: Mutex::new(resume),
            })),
        })));
        let check = Check {
            namespace: "project:orchard".into(),
            question: "When are pears ripe?".into(),
            expected: "August".into(),
        };
        std::thread::scope(|scope| {
            let running = scope.spawn(|| run_local(&state, &check));
            signal.recv_timeout(Duration::from_secs(5)).unwrap();
            let AppState::Local(local) = &state else {
                unreachable!()
            };
            let available = local.try_lock().is_ok();
            release.send(()).unwrap();
            assert_eq!(
                running.join().unwrap().unwrap().outcome,
                checks::Outcome::NotFound
            );
            assert!(available, "inference blocked the shared local state");
        });
    }
}
