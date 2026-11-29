use anyhow::{Result, bail};
use futures::AsyncReadExt as _;
use gpui::{AppContext as _, Context, Entity, Task};
use http_client::AsyncBody;
use language::{Buffer, BufferId, TextBufferSnapshot};
use prost::Message as _;
use std::{collections::HashMap, sync::Arc};

use crate::{
    authentication::{
        failure_from_response, find_authentication_error, show_authentication_prompt,
    },
    client::{StreamCppConnection, authorization_header_value},
    request::{FSSyncFileRequest, FSUploadFileRequest, FilesyncUpdate, SingleUpdateRequest},
    request_context::{CurrentFileMetadata, sha_256},
};

const FILE_SYNC_SERVICE_PATH: &str = "aiserver.v1.FileSyncService/";

pub(crate) struct FileSync {
    uuid: String,
    synced_files: HashMap<String, SyncedFile>,
    next_upload_id: u64,
    pending_request: Option<Task<()>>,
    active_bearer_token: Option<Arc<str>>,
    rejected_bearer_token: Option<Arc<str>>,
}

struct SyncedFile {
    buffer_id: BufferId,
    /// Identifies the upload this file's server-side state derives from, so
    /// that a failed request only invalidates syncs built on top of it.
    upload_id: u64,
    model_version: i32,
    snapshot: TextBufferSnapshot,
}

enum PendingFileSync {
    Upload {
        snapshot: TextBufferSnapshot,
    },
    Sync {
        snapshot: TextBufferSnapshot,
        update: SingleUpdateRequest,
    },
}

impl FileSync {
    pub(crate) fn new() -> Self {
        Self {
            uuid: uuid::Uuid::new_v4().to_string(),
            synced_files: HashMap::new(),
            next_upload_id: 0,
            pending_request: None,
            active_bearer_token: None,
            rejected_bearer_token: None,
        }
    }

    pub(crate) fn authentication_blocked(&self, bearer_token: &str) -> bool {
        self.rejected_bearer_token.as_deref() == Some(bearer_token)
    }

    /// Returns whether this token was newly rejected. Callers show the login
    /// prompt only for that first rejection, so requests already queued behind
    /// the failed one stay silent instead of each raising the same dialog.
    pub(crate) fn block_authentication(&mut self, bearer_token: Arc<str>) -> bool {
        if self.authentication_blocked(bearer_token.as_ref()) {
            return false;
        }
        self.rejected_bearer_token = Some(bearer_token);
        // The server never accepted this state, and a rejected token must not
        // be uploaded again on the next edit.
        self.synced_files.clear();
        true
    }

    pub(crate) fn sync(
        &mut self,
        buffer: &Entity<Buffer>,
        file: &CurrentFileMetadata,
        connection: StreamCppConnection,
        client_key: String,
        cx: &mut Context<Self>,
    ) {
        self.active_bearer_token = Some(connection.bearer_token.clone());
        if self.authentication_blocked(connection.bearer_token.as_ref()) {
            return;
        }
        if self.rejected_bearer_token.is_some() {
            self.rejected_bearer_token = None;
            self.synced_files.clear();
        }

        let buffer_snapshot = buffer.read(cx).snapshot();
        let snapshot: &TextBufferSnapshot = &buffer_snapshot;
        let snapshot = snapshot.clone();
        let relative_workspace_path = file.relative_workspace_path.clone();

        let (upload_id, model_version, pending) = match self
            .synced_files
            .get_mut(&relative_workspace_path)
            .filter(|synced_file| synced_file.buffer_id == snapshot.remote_id())
        {
            Some(synced_file) => {
                if synced_file.snapshot.version() == snapshot.version() {
                    return;
                }
                let update = file_sync_update(&synced_file.snapshot, &snapshot);
                synced_file.snapshot = snapshot.clone();
                let Some(update) = update else {
                    return;
                };
                synced_file.model_version = synced_file.model_version.saturating_add(1);
                (
                    synced_file.upload_id,
                    synced_file.model_version,
                    PendingFileSync::Sync { snapshot, update },
                )
            }
            None => {
                let upload_id = self.next_upload_id;
                self.next_upload_id = self.next_upload_id.wrapping_add(1);
                let model_version = 1;
                self.synced_files.insert(
                    relative_workspace_path.clone(),
                    SyncedFile {
                        buffer_id: snapshot.remote_id(),
                        upload_id,
                        model_version,
                        snapshot: snapshot.clone(),
                    },
                );
                (
                    upload_id,
                    model_version,
                    PendingFileSync::Upload { snapshot },
                )
            }
        };

        let uuid = self.uuid.clone();
        let cookie = file_sync_cookie(&file.workspace_root_path);
        let bearer_token = connection.bearer_token.clone();
        let previous_request = self.pending_request.take();
        self.pending_request = Some(cx.spawn(async move |this, cx| {
            // Each sync is a delta on top of the previous one, so requests must
            // reach the server in order.
            if let Some(previous_request) = previous_request {
                previous_request.await;
            }
            let Ok(should_send) = this.read_with(cx, |this, _cx| {
                this.should_send(&bearer_token, &relative_workspace_path, upload_id)
            }) else {
                return;
            };
            if !should_send {
                return;
            }

            let result = async {
                let request = cx
                    .background_spawn({
                        let relative_workspace_path = relative_workspace_path.clone();
                        async move {
                            pending.into_request(uuid, relative_workspace_path, model_version)
                        }
                    })
                    .await?;
                send_file_sync_request(&connection, &client_key, &cookie, request).await
            }
            .await;
            if let Err(error) = result {
                log::error!("Cursor file sync request failed: {error:#}");
                if let Some(authentication_error) = find_authentication_error(&error).cloned() {
                    let show_prompt = match this.update(cx, |this, _cx| {
                        this.block_authentication(bearer_token.clone())
                    }) {
                        Ok(show_prompt) => show_prompt,
                        Err(error) => {
                            log::debug!("Cursor file sync was dropped: {error:#}");
                            false
                        }
                    };
                    if show_prompt {
                        cx.update(|cx| {
                            crate::note_cursor_tab_authentication_error(bearer_token.clone(), cx);
                            show_authentication_prompt(&authentication_error, cx);
                        });
                    }
                    return;
                }
                if let Err(error) = this.update(cx, |this, _cx| {
                    if this.upload_id_for(&relative_workspace_path) == Some(upload_id) {
                        this.synced_files.remove(&relative_workspace_path);
                    }
                }) {
                    log::debug!("Cursor file sync was dropped: {error:#}");
                }
            }
        }));
    }

    fn should_send(
        &self,
        bearer_token: &Arc<str>,
        relative_workspace_path: &str,
        upload_id: u64,
    ) -> bool {
        self.active_bearer_token.as_ref() == Some(bearer_token)
            && !self.authentication_blocked(bearer_token.as_ref())
            && self.upload_id_for(relative_workspace_path) == Some(upload_id)
    }

    fn upload_id_for(&self, relative_workspace_path: &str) -> Option<u64> {
        self.synced_files
            .get(relative_workspace_path)
            .map(|synced_file| synced_file.upload_id)
    }
}

enum FileSyncRequest {
    Upload(FSUploadFileRequest),
    Sync(FSSyncFileRequest),
}

impl FileSyncRequest {
    fn method_name(&self) -> &'static str {
        match self {
            Self::Upload(_) => "FSUploadFile",
            Self::Sync(_) => "FSSyncFile",
        }
    }

    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Upload(request) => request.encode_to_vec(),
            Self::Sync(request) => request.encode_to_vec(),
        }
    }
}

impl PendingFileSync {
    fn into_request(
        self,
        uuid: String,
        relative_workspace_path: String,
        model_version: i32,
    ) -> Result<FileSyncRequest> {
        Ok(match self {
            Self::Upload { snapshot } => {
                let contents = snapshot.text();
                FileSyncRequest::Upload(FSUploadFileRequest {
                    uuid,
                    relative_workspace_path,
                    sha256_hash: sha_256(&contents),
                    contents,
                    model_version,
                })
            }
            Self::Sync { snapshot, update } => FileSyncRequest::Sync(FSSyncFileRequest {
                uuid,
                relative_workspace_path: relative_workspace_path.clone(),
                model_version,
                filesync_updates: vec![FilesyncUpdate {
                    model_version,
                    relative_workspace_path,
                    updates: vec![update],
                    expected_file_length: i32::try_from(
                        snapshot.offset_to_offset_utf16(snapshot.len()).0,
                    )?,
                }],
                sha256_hash: sha_256(&snapshot.text()),
            }),
        })
    }
}

/// Coalesces every edit between the two snapshots into a single replacement,
/// expressed in UTF-16 offsets into the old contents.
fn file_sync_update(
    old_snapshot: &TextBufferSnapshot,
    new_snapshot: &TextBufferSnapshot,
) -> Option<SingleUpdateRequest> {
    let mut edits = new_snapshot.edits_since::<usize>(old_snapshot.version());
    let first_edit = edits.next()?;
    let last_edit = edits.last().unwrap_or_else(|| first_edit.clone());
    let old_range = first_edit.old.start..last_edit.old.end;
    let new_range = first_edit.new.start..last_edit.new.end;

    let start_position = old_snapshot.offset_to_offset_utf16(old_range.start).0;
    let end_position = old_snapshot.offset_to_offset_utf16(old_range.end).0;
    Some(SingleUpdateRequest {
        start_position: saturating_i32(start_position),
        end_position: saturating_i32(end_position),
        change_length: saturating_i32(end_position - start_position),
        replaced_string: new_snapshot.text_for_range(new_range).collect(),
        range: None,
    })
}

fn saturating_i32(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn file_sync_cookie(workspace_root_path: &str) -> String {
    let hash = sha_256(workspace_root_path);
    format!("FilesyncCookie={}", &hash[..32])
}

fn file_sync_api_url(api_url: &str, method_name: &str) -> Result<String> {
    let api_url = api_url.trim_end_matches('/');
    if api_url.is_empty() {
        bail!("Cursor Tab API URL must not be empty");
    }
    Ok(format!("{api_url}/{FILE_SYNC_SERVICE_PATH}{method_name}"))
}

async fn send_file_sync_request(
    connection: &StreamCppConnection,
    client_key: &str,
    cookie: &str,
    request: FileSyncRequest,
) -> Result<()> {
    let api_url = file_sync_api_url(connection.api_url.as_ref(), request.method_name())?;
    let request = http_client::Request::builder()
        .method(http_client::Method::POST)
        .uri(api_url)
        .header("content-type", "application/proto")
        .header("connect-protocol-version", "1")
        .header("x-cursor-client-type", "ide")
        .header(
            "x-cursor-client-version",
            connection.client_version.as_str(),
        )
        .header("x-request-id", connection.request_id.as_str())
        .header("x-session-id", connection.session_id.as_str())
        .header("x-fs-client-key", client_key)
        .header(
            "authorization",
            authorization_header_value(&connection.bearer_token),
        )
        .header("cookie", cookie)
        .body(AsyncBody::from(request.encode()))?;

    let mut response = connection.http_client.send(request).await?;
    let status = response.status();
    if !status.is_success() {
        let mut body = Vec::new();
        response.body_mut().read_to_end(&mut body).await?;
        return Err(failure_from_response(
            "Cursor file sync API error",
            status,
            &String::from_utf8_lossy(&body),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CURSOR_TAB_API_URL, client::StreamCppConnection, request_context::CurrentFileMetadata,
    };
    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, HttpClient, Response};
    use language::{Buffer, TextBuffer};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const LOGIN_BODY: &str = r#"{"code":"unauthenticated","message":"Error","details":[{"type":"aiserver.v1.ErrorDetails","debug":{"error":"ERROR_NOT_LOGGED_IN","details":{"title":"Authentication error","detail":"If you are logged in, try logging out and back in.","isRetryable":false,"analyticsMetadata":{"actionRequired":"login"}}}}]}"#;

    fn test_connection(
        http_client: Arc<dyn HttpClient>,
        bearer_token: &str,
    ) -> StreamCppConnection {
        StreamCppConnection {
            http_client,
            api_url: "https://example.test".into(),
            bearer_token: bearer_token.into(),
            client_version: "test".into(),
            request_id: "request".into(),
            session_id: "session".into(),
        }
    }

    fn test_file() -> CurrentFileMetadata {
        CurrentFileMetadata {
            relative_workspace_path: "src/main.rs".into(),
            workspace_root_path: "/workspace".into(),
            language_id: "rust".into(),
        }
    }

    fn text_buffer(text: &str) -> Result<TextBuffer> {
        Ok(TextBuffer::new(
            Default::default(),
            BufferId::new(1)?,
            text.to_string(),
        ))
    }

    #[test]
    fn constructs_file_sync_service_url() -> Result<()> {
        assert_eq!(
            file_sync_api_url(CURSOR_TAB_API_URL, "FSSyncFile")?,
            "https://us-only.gcpp.cursor.sh/aiserver.v1.FileSyncService/FSSyncFile"
        );
        Ok(())
    }

    #[test]
    fn computes_file_sync_update_in_utf16_offsets() -> Result<()> {
        let mut buffer = text_buffer("a😀c")?;
        let old_snapshot = buffer.snapshot().clone();
        buffer.edit([(5..5, "longer ")]);

        let update = file_sync_update(&old_snapshot, buffer.snapshot())
            .ok_or_else(|| anyhow::anyhow!("expected an update"))?;
        assert_eq!(update.start_position, 3);
        assert_eq!(update.end_position, 3);
        assert_eq!(update.change_length, 0);
        assert_eq!(update.replaced_string, "longer ");
        Ok(())
    }

    #[test]
    fn coalesces_multiple_edits_into_one_replacement() -> Result<()> {
        let mut buffer = text_buffer("hello world, goodbye world")?;
        let old_snapshot = buffer.snapshot().clone();
        buffer.edit([(6..11, "rust")]);
        buffer.edit([(20..20, "cruel ")]);

        let update = file_sync_update(&old_snapshot, buffer.snapshot())
            .ok_or_else(|| anyhow::anyhow!("expected an update"))?;
        assert_eq!(update.start_position, 6);
        assert_eq!(update.end_position, 21);
        assert_eq!(update.change_length, 15);
        assert_eq!(update.replaced_string, "rust, goodbye cruel ");
        assert_eq!(buffer.text(), "hello rust, goodbye cruel world");
        Ok(())
    }

    #[test]
    fn skips_update_when_nothing_changed() -> Result<()> {
        let buffer = text_buffer("unchanged")?;
        assert!(file_sync_update(buffer.snapshot(), buffer.snapshot()).is_none());
        Ok(())
    }

    #[gpui::test]
    async fn authentication_failure_prompts_once_and_stops_requests(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let request_count = Arc::new(AtomicUsize::new(0));
        let http_client = FakeHttpClient::create({
            let request_count = request_count.clone();
            move |_| {
                let request_number = request_count.fetch_add(1, Ordering::SeqCst);
                async move {
                    let status = if request_number == 0 { 401 } else { 200 };
                    let body = if request_number == 0 { LOGIN_BODY } else { "" };
                    Ok(Response::builder()
                        .status(status)
                        .body(body.into())
                        .unwrap())
                }
            }
        });
        let http_client: Arc<dyn HttpClient> = http_client;

        let file_sync = cx.new(|_| FileSync::new());
        let buffer = cx.new(|cx| Buffer::local("fn main() {}\n", cx));
        let file = test_file();
        let connection = test_connection(http_client.clone(), "expired-token");
        file_sync.update(cx, |file_sync, cx| {
            file_sync.sync(&buffer, &file, connection.clone(), "client-key".into(), cx);
        });
        buffer.update(cx, |buffer, cx| {
            buffer.append("!", cx);
        });
        file_sync.update(cx, |file_sync, cx| {
            file_sync.sync(&buffer, &file, connection.clone(), "client-key".into(), cx);
        });
        cx.run_until_parked();

        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        let (title, detail) = cx
            .pending_prompt()
            .expect("authentication failure shows an error prompt");
        assert_eq!(title, "Authentication error");
        assert_eq!(
            detail,
            "An authentication error has occurred. In Cursor: ensure you are logged in then copy your latest auth token and ensure it is updated within Zed."
        );

        file_sync.update(cx, |file_sync, cx| {
            file_sync.sync(&buffer, &file, connection, "client-key".into(), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            request_count.load(Ordering::SeqCst),
            1,
            "the rejected token must not be sent again"
        );
        cx.simulate_prompt_answer("Dismiss");
        cx.run_until_parked();
        assert!(cx.pending_prompt().is_none());

        let updated_connection = test_connection(http_client, "fresh-token");
        file_sync.update(cx, |file_sync, cx| {
            file_sync.sync(&buffer, &file, updated_connection, "client-key".into(), cx);
        });
        cx.run_until_parked();
        assert_eq!(request_count.load(Ordering::SeqCst), 2);
        assert!(
            cx.pending_prompt().is_none(),
            "a new token that succeeds does not prompt again"
        );
    }

    #[gpui::test]
    async fn server_error_retries_on_the_next_sync(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let request_count = Arc::new(AtomicUsize::new(0));
        let http_client = FakeHttpClient::create({
            let request_count = request_count.clone();
            move |_| {
                request_count.fetch_add(1, Ordering::SeqCst);
                async move {
                    Ok(Response::builder()
                        .status(500)
                        .body("unavailable".into())
                        .unwrap())
                }
            }
        });
        let connection = test_connection(http_client, "token");
        let file_sync = cx.new(|_| FileSync::new());
        let buffer = cx.new(|cx| Buffer::local("fn main() {}\n", cx));
        let file = test_file();

        file_sync.update(cx, |file_sync, cx| {
            file_sync.sync(&buffer, &file, connection.clone(), "client-key".into(), cx);
        });
        cx.run_until_parked();
        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        assert!(cx.pending_prompt().is_none());

        file_sync.update(cx, |file_sync, cx| {
            file_sync.sync(&buffer, &file, connection, "client-key".into(), cx);
        });
        cx.run_until_parked();
        assert_eq!(request_count.load(Ordering::SeqCst), 2);
        assert!(cx.pending_prompt().is_none());
    }
}
