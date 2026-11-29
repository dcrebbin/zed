use anyhow::Result;
use edit_prediction::EditPredictionStore;
use edit_prediction_types::{
    EditPrediction, EditPredictionDelegate, EditPredictionDiscardReason, EditPredictionIconSet,
    EditPredictionRequestTrigger, PredictedCursorPosition, interpolate_edits,
};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Task, WeakEntity};
use http_client::HttpClient;
use icons::IconName;
use language::{
    Anchor, Buffer, BufferSnapshot, EditPreview, ToOffset, ToPointUtf16,
    language_settings::all_language_settings,
};
use project::Project;
use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    authentication::{
        CursorAuthenticationError, find_authentication_error, show_authentication_prompt,
    },
    client::{StreamCppConnection, StreamUpdate},
    connect::encode_compressed_connect_message,
    cursor_tab_bearer_token,
    debug_log::write_cursor_tab_debug,
    edits::prepare_prediction,
    file_sync::FileSync,
    request_context::{
        CurrentFileMetadata, CursorTabRequestContext, RequestClock, build_stream_cpp_request,
        file_version, intent_source,
    },
};

pub struct CursorTabEditPredictionDelegate {
    http_client: Arc<dyn HttpClient>,
    project: Entity<Project>,
    edit_prediction_store: Entity<EditPredictionStore>,
    file_sync: Entity<FileSync>,
    pending_request: Option<Task<Result<()>>>,
    current_completion: Option<CurrentCompletion>,
    retrigger_after_accept: bool,
    request_generation: u64,
}

#[derive(Clone)]
struct CurrentCompletion {
    snapshot: BufferSnapshot,
    edits: Arc<[(Range<Anchor>, Arc<str>)]>,
    cursor_position: Option<PredictedCursorPosition>,
    should_retrigger: bool,
    edit_preview: EditPreview,
}

impl CurrentCompletion {
    fn interpolate(&self, snapshot: &BufferSnapshot) -> Option<Vec<(Range<Anchor>, Arc<str>)>> {
        if self.edits.is_empty() && self.snapshot.version() != snapshot.version() {
            return None;
        }
        interpolate_edits(&self.snapshot, snapshot, &self.edits).filter(|edits| {
            !edits.is_empty() || (self.edits.is_empty() && self.cursor_position.is_some())
        })
    }
}

struct CompletionRequest {
    buffer: Entity<Buffer>,
    snapshot: BufferSnapshot,
    cursor_position: Anchor,
    trigger: EditPredictionRequestTrigger,
    generation: u64,
    refreshed_at: Instant,
    started_at: Instant,
    file: CurrentFileMetadata,
    context: CursorTabRequestContext,
    model: String,
    connection: StreamCppConnection,
}

impl CursorTabEditPredictionDelegate {
    pub fn new(
        http_client: Arc<dyn HttpClient>,
        project: Entity<Project>,
        edit_prediction_store: Entity<EditPredictionStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            http_client,
            project,
            edit_prediction_store,
            file_sync: cx.new(|_| FileSync::new()),
            pending_request: None,
            current_completion: None,
            retrigger_after_accept: true,
            request_generation: 0,
        }
    }

    fn completion_request(
        &self,
        buffer: Entity<Buffer>,
        cursor_position: Anchor,
        trigger: EditPredictionRequestTrigger,
        generation: u64,
        bearer_token: Arc<str>,
        cx: &mut App,
    ) -> CompletionRequest {
        let started_at = Instant::now();
        let context = CursorTabRequestContext::gather(
            &self.project,
            &self.edit_prediction_store,
            &buffer,
            cursor_position,
            cx,
        );
        let buffer_ref = buffer.read(cx);
        let snapshot = buffer_ref.snapshot();
        let file = CurrentFileMetadata::new(buffer_ref, cx);
        let settings = &all_language_settings(None, cx).edit_predictions.cursor_tab;
        let model = settings.model.clone();
        let file_sync_client_key = settings.file_sync_client_key.clone();
        let connection = StreamCppConnection {
            http_client: self.http_client.clone(),
            api_url: settings.api_url.clone().into(),
            bearer_token,
            client_version: settings.client_version.clone(),
            request_id: settings.request_id.clone(),
            session_id: settings.session_id.clone(),
        };
        if !file_sync_client_key.trim().is_empty() {
            self.file_sync.update(cx, |file_sync, cx| {
                file_sync.sync(&buffer, &file, connection.clone(), file_sync_client_key, cx)
            });
        }
        CompletionRequest {
            buffer,
            snapshot,
            cursor_position,
            trigger,
            generation,
            refreshed_at: started_at,
            started_at,
            file,
            context,
            model,
            connection,
        }
    }

    fn is_current_generation(
        this: &WeakEntity<Self>,
        generation: u64,
        stage: &str,
        cx: &mut AsyncApp,
    ) -> Result<bool> {
        let is_current = this.update(cx, |this, _cx| this.request_generation == generation)?;
        if !is_current {
            write_cursor_tab_debug(format_args!(
                "discarding stale generation {generation} {stage}"
            ));
        }
        Ok(is_current)
    }

    async fn run_completion_request(
        this: &WeakEntity<Self>,
        request: CompletionRequest,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let CompletionRequest {
            buffer,
            snapshot,
            cursor_position,
            trigger,
            generation,
            refreshed_at,
            started_at,
            file,
            context,
            model,
            connection,
        } = request;
        let cursor = cursor_position.to_point_utf16(&snapshot);
        let current_file_path = file.relative_workspace_path.clone();
        let intent_source = intent_source(trigger);
        log::debug!(
            "Cursor Tab request context: file_diff_histories={}, additional_files={}, code_results={}",
            context.file_diff_histories.len(),
            context.additional_files.len(),
            context.code_results.len()
        );
        let clock = RequestClock::new(started_at)?;
        log::debug!(
            "Cursor Tab current file: path={:?}, language={:?}, cursor={cursor:?}, bytes={}, lines={}, version={:?}",
            file.relative_workspace_path,
            file.language_id,
            snapshot.len(),
            snapshot.max_point().row + 1,
            file_version(&snapshot)
        );
        write_cursor_tab_debug(format_args!(
            "current file: path={:?}, language={:?}, cursor={cursor:?}, bytes={}, lines={}, version={:?}, intent={intent_source:?}, generation={generation}",
            file.relative_workspace_path,
            file.language_id,
            snapshot.len(),
            snapshot.max_point().row + 1,
            file_version(&snapshot),
        ));

        let encoded_request = cx
            .background_spawn({
                let snapshot = snapshot.clone();
                async move {
                    let request = build_stream_cpp_request(
                        &snapshot,
                        cursor,
                        file,
                        context,
                        model,
                        intent_source,
                        clock,
                    )?;
                    encode_compressed_connect_message(&request)
                }
            })
            .await?;
        if this.read_with(cx, |this, cx| {
            this.file_sync
                .read(cx)
                .authentication_blocked(connection.bearer_token.as_ref())
        })? {
            return Ok(());
        }
        let mut timings = RequestTimings {
            generation,
            refreshed_at,
            started_at,
            built_at: Instant::now(),
            uncompressed_bytes: encoded_request.uncompressed_length,
            sent_bytes: encoded_request.frame.len(),
            headers_at: None,
            first_frame_at: None,
            first_shown_at: None,
            done_at: None,
        };
        let mut reader = connection.stream_cpp(encoded_request).await?;
        timings.headers_at = Some(Instant::now());

        while let Some(update) = reader.next_update().await? {
            let (stream, is_final) = match update {
                StreamUpdate::Partial(stream) => (stream, false),
                StreamUpdate::Complete(stream) => (stream, true),
            };
            timings.first_frame_at = reader.first_frame_at;
            if !Self::is_current_generation(this, generation, "after fetch", cx)? {
                return Ok(());
            }

            // Diffing and multidiff reconstruction scale with the file size,
            // so keep them off the foreground thread.
            let prediction = cx
                .background_spawn({
                    let snapshot = snapshot.clone();
                    let current_file_path = current_file_path.clone();
                    async move {
                        prepare_prediction(
                            stream,
                            &snapshot,
                            cursor,
                            &current_file_path,
                            generation,
                        )
                    }
                })
                .await?;
            let completion = match prediction {
                Some(prediction) => {
                    let edit_preview = buffer
                        .read_with(cx, |buffer, cx| {
                            buffer.preview_edits(prediction.edits.clone(), cx)
                        })
                        .await;
                    Some(CurrentCompletion {
                        snapshot: snapshot.clone(),
                        edits: prediction.edits,
                        cursor_position: prediction.cursor_position,
                        should_retrigger: prediction.should_retrigger,
                        edit_preview,
                    })
                }
                None => None,
            };

            if is_final {
                timings.done_at = Some(Instant::now());
            }
            let is_shown = completion.is_some();
            if !is_final && !is_shown {
                continue;
            }
            let stored = this.update(cx, |this, cx| {
                this.store_completion(generation, completion, is_final, cx)
            })?;
            if stored && is_shown && timings.first_shown_at.is_none() {
                timings.first_shown_at = Some(Instant::now());
            }
            if is_final {
                break;
            }
        }
        timings.log();
        Ok(())
    }

    fn store_completion(
        &mut self,
        generation: u64,
        completion: Option<CurrentCompletion>,
        is_final: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.request_generation != generation {
            write_cursor_tab_debug(format_args!(
                "discarding stale generation {generation} before store, current={}",
                self.request_generation
            ));
            return false;
        }
        if is_final {
            self.pending_request = None;
        }
        let Some(completion) = completion else {
            // A final stream with nothing to show keeps any partial completion
            // that is already visible.
            log::debug!("Cursor Tab did not store completion: empty result");
            cx.notify();
            return false;
        };
        log::debug!(
            "Cursor Tab storing completion: generation={generation}, is_final={is_final}, edits={}, text={:?}, cursor_position={:?}",
            completion.edits.len(),
            completion
                .edits
                .iter()
                .map(|(_, text)| text.as_ref())
                .collect::<Vec<_>>(),
            completion.cursor_position,
        );
        write_cursor_tab_debug(format_args!(
            "storing completion: generation={generation}, is_final={is_final}, edits={}, cursor_position={:?}",
            completion.edits.len(),
            completion.cursor_position,
        ));
        self.current_completion = Some(completion);
        cx.notify();
        true
    }

    fn cancel_request(&mut self) {
        self.request_generation = self.request_generation.wrapping_add(1);
        self.pending_request = None;
        self.current_completion = None;
    }

    fn reject_bearer_token(
        &mut self,
        bearer_token: Arc<str>,
        error: &CursorAuthenticationError,
        cx: &mut Context<Self>,
    ) {
        let show_prompt = self.file_sync.update(cx, |file_sync, _cx| {
            file_sync.block_authentication(bearer_token.clone())
        });
        if show_prompt {
            crate::note_cursor_tab_authentication_error(bearer_token, cx);
            show_authentication_prompt(error, cx);
        }
    }
}

struct RequestTimings {
    generation: u64,
    refreshed_at: Instant,
    started_at: Instant,
    built_at: Instant,
    uncompressed_bytes: usize,
    sent_bytes: usize,
    headers_at: Option<Instant>,
    first_frame_at: Option<Instant>,
    first_shown_at: Option<Instant>,
    done_at: Option<Instant>,
}

impl RequestTimings {
    fn log(&self) {
        let since_refresh = |instant: Option<Instant>| {
            instant.map(|instant| instant.duration_since(self.refreshed_at).as_millis())
        };
        let message = format!(
            "generation={} debounce={}ms build={}ms headers={:?}ms first_frame={:?}ms first_shown={:?}ms done={:?}ms request_bytes={} sent_bytes={}",
            self.generation,
            self.started_at
                .duration_since(self.refreshed_at)
                .as_millis(),
            self.built_at.duration_since(self.started_at).as_millis(),
            since_refresh(self.headers_at),
            since_refresh(self.first_frame_at),
            since_refresh(self.first_shown_at),
            since_refresh(self.done_at),
            self.uncompressed_bytes,
            self.sent_bytes,
        );
        log::info!("Cursor Tab timings: {message}");
        write_cursor_tab_debug(format_args!("timings: {message}"));
    }
}

fn should_refresh_for_trigger(
    trigger: EditPredictionRequestTrigger,
    retrigger_after_accept: bool,
) -> bool {
    trigger != EditPredictionRequestTrigger::PredictionAccepted || retrigger_after_accept
}

impl EditPredictionDelegate for CursorTabEditPredictionDelegate {
    fn name() -> &'static str {
        "cursor-tab"
    }

    fn display_name() -> &'static str {
        "Cursor Tab"
    }

    fn show_predictions_in_menu() -> bool {
        true
    }

    fn show_predictions_inline_with_menu() -> bool {
        true
    }

    fn show_tab_accept_marker() -> bool {
        true
    }

    fn accepts_by_line(&self) -> bool {
        true
    }

    fn supports_jump_to_edit() -> bool {
        true
    }

    fn refresh_on_cursor_click() -> bool {
        true
    }

    fn prioritizes_over_completions(&self) -> bool {
        true
    }

    fn icons(&self, _cx: &App) -> EditPredictionIconSet {
        EditPredictionIconSet::new(IconName::EditorCursor)
    }

    fn is_enabled(&self, _buffer: &Entity<Buffer>, _cursor_position: Anchor, cx: &App) -> bool {
        let settings = &all_language_settings(None, cx).edit_predictions.cursor_tab;
        cursor_tab_bearer_token(cx).is_some()
            && !settings.client_version.trim().is_empty()
            && !settings.request_id.trim().is_empty()
            && !settings.session_id.trim().is_empty()
    }

    fn is_refreshing(&self, _cx: &App) -> bool {
        self.pending_request.is_some()
    }

    fn refresh(
        &mut self,
        buffer: Entity<Buffer>,
        cursor_position: Anchor,
        debounce_duration: Duration,
        trigger: EditPredictionRequestTrigger,
        cx: &mut Context<Self>,
    ) {
        let Some(bearer_token) = cursor_tab_bearer_token(cx) else {
            return;
        };
        if self
            .file_sync
            .read(cx)
            .authentication_blocked(bearer_token.as_ref())
        {
            return;
        }
        if !should_refresh_for_trigger(trigger, self.retrigger_after_accept) {
            self.retrigger_after_accept = true;
            log::debug!(
                "Cursor Tab skipping refresh after accept because should_retrigger_cpp was false"
            );
            write_cursor_tab_debug(format_args!(
                "skipping refresh after accept: trigger={trigger:?}"
            ));
            return;
        }
        let snapshot = buffer.read(cx).snapshot();
        if trigger != EditPredictionRequestTrigger::CursorClick
            && self
                .current_completion
                .as_ref()
                .is_some_and(|completion| completion.interpolate(&snapshot).is_some())
        {
            return;
        }

        self.request_generation = self.request_generation.wrapping_add(1);
        let generation = self.request_generation;
        self.current_completion = None;
        write_cursor_tab_debug(format_args!(
            "starting request generation={generation}, trigger={trigger:?}"
        ));
        cx.notify();
        let refreshed_at = Instant::now();
        // Accepting a prediction is a deliberate action, not mid-word typing,
        // so there is nothing to coalesce: request the follow-up immediately.
        let debounce_duration = if trigger == EditPredictionRequestTrigger::PredictionAccepted {
            Duration::ZERO
        } else {
            debounce_duration
        };
        self.pending_request = Some(cx.spawn(async move |this, cx| {
            let result = async {
                if !debounce_duration.is_zero() {
                    cx.background_executor().timer(debounce_duration).await;
                }
                if !Self::is_current_generation(&this, generation, "after debounce", cx)? {
                    return Ok(());
                }
                let request = this.update(cx, |this, cx| {
                    if this
                        .file_sync
                        .read(cx)
                        .authentication_blocked(bearer_token.as_ref())
                    {
                        return None;
                    }
                    Some(CompletionRequest {
                        refreshed_at,
                        ..this.completion_request(
                            buffer,
                            cursor_position,
                            trigger,
                            generation,
                            bearer_token.clone(),
                            cx,
                        )
                    })
                })?;
                let Some(request) = request else {
                    return Ok(());
                };
                Self::run_completion_request(&this, request, cx).await
            }
            .await;

            if let Err(error) = &result {
                log::debug!("Cursor Tab did not store completion: error={error:#}");
            }
            let authentication_error = result
                .as_ref()
                .err()
                .and_then(find_authentication_error)
                .cloned();
            this.update(cx, |this, cx| {
                if let Some(authentication_error) = &authentication_error {
                    this.reject_bearer_token(bearer_token.clone(), authentication_error, cx);
                }
                let authentication_blocked = this
                    .file_sync
                    .read(cx)
                    .authentication_blocked(bearer_token.as_ref());
                if this.request_generation == generation
                    && (result.is_err() || authentication_blocked)
                {
                    this.pending_request = None;
                    cx.notify();
                }
            })?;
            result
        }));
    }

    fn accept(&mut self, _cx: &mut Context<Self>) {
        self.retrigger_after_accept = self
            .current_completion
            .as_ref()
            .is_none_or(|completion| completion.should_retrigger);
        self.cancel_request();
    }

    fn discard(&mut self, _reason: EditPredictionDiscardReason, _cx: &mut Context<Self>) {
        self.retrigger_after_accept = true;
        self.cancel_request();
    }

    fn suggest(
        &mut self,
        buffer: &Entity<Buffer>,
        cursor_position: Anchor,
        cx: &mut Context<Self>,
    ) -> Option<EditPrediction> {
        let Some(completion) = self.current_completion.as_ref() else {
            log::debug!("Cursor Tab suggest: no stored completion");
            return None;
        };
        let snapshot = buffer.read(cx).snapshot();
        let Some(edits) = completion.interpolate(&snapshot) else {
            log::debug!("Cursor Tab suggest: completion did not interpolate into live buffer");
            return None;
        };
        if edits.is_empty()
            && completion.cursor_position.is_some_and(|position| {
                position.anchor.to_offset(&snapshot) == cursor_position.to_offset(&snapshot)
            })
        {
            return None;
        }
        log::debug!(
            "Cursor Tab suggest: edits={}, text={:?}, cursor_position={:?}",
            edits.len(),
            edits
                .iter()
                .map(|(_, text)| text.as_ref())
                .collect::<Vec<_>>(),
            completion.cursor_position,
        );
        write_cursor_tab_debug(format_args!(
            "suggest: edits={}, cursor_position={:?}",
            edits.len(),
            completion.cursor_position,
        ));
        Some(EditPrediction::Local {
            id: None,
            edits,
            cursor_position: completion.cursor_position,
            edit_preview: Some(completion.edit_preview.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_refresh_after_accept_when_retrigger_is_disabled() {
        assert!(!should_refresh_for_trigger(
            EditPredictionRequestTrigger::PredictionAccepted,
            false,
        ));
        assert!(should_refresh_for_trigger(
            EditPredictionRequestTrigger::PredictionAccepted,
            true,
        ));
        assert!(should_refresh_for_trigger(
            EditPredictionRequestTrigger::PredictionPartiallyAccepted,
            false,
        ));
        assert!(should_refresh_for_trigger(
            EditPredictionRequestTrigger::BufferEdit,
            false,
        ));
    }

    #[test]
    fn cursor_tab_jumps_to_distant_edits() {
        assert!(CursorTabEditPredictionDelegate::supports_jump_to_edit());
    }

    #[test]
    fn cursor_tab_predictions_stay_inline_with_completion_menu() {
        assert!(CursorTabEditPredictionDelegate::show_predictions_in_menu());
        assert!(CursorTabEditPredictionDelegate::show_predictions_inline_with_menu());
    }
}
