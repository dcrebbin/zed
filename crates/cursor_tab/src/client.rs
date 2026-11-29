use anyhow::{Result, bail};
use futures::AsyncReadExt as _;
use gpui::SharedString;
use http_client::{AsyncBody, HttpClient};
use std::{collections::VecDeque, sync::Arc, time::Instant};

use crate::{
    authentication::failure_from_response,
    connect::{ConnectDecoder, ConnectFrame, EncodedConnectMessage},
    stream::{CursorTabStream, StreamAccumulator},
};

const STREAM_CPP_PATH: &str = "aiserver.v1.AiService/StreamCpp";

#[derive(Clone)]
pub(crate) struct StreamCppConnection {
    pub http_client: Arc<dyn HttpClient>,
    pub api_url: SharedString,
    pub bearer_token: Arc<str>,
    pub client_version: String,
    pub request_id: String,
    pub session_id: String,
}

pub(crate) enum StreamUpdate {
    /// The edits completed so far, while the server is still generating.
    Partial(CursorTabStream),
    Complete(CursorTabStream),
}

impl StreamCppConnection {
    pub(crate) async fn stream_cpp(
        self,
        request: EncodedConnectMessage,
    ) -> Result<StreamCppResponseReader> {
        let mut builder = http_client::Request::builder()
            .method(http_client::Method::POST)
            .uri(stream_cpp_api_url(self.api_url.as_ref())?)
            .header("content-type", "application/connect+proto")
            .header("connect-protocol-version", "1")
            .header("x-cursor-client-type", "ide")
            .header("x-cursor-client-version", self.client_version)
            .header("x-cursor-streaming", "true")
            .header("x-request-id", self.request_id)
            .header("x-session-id", self.session_id)
            .header(
                "authorization",
                authorization_header_value(&self.bearer_token),
            );
        if request.is_compressed {
            builder = builder.header("connect-content-encoding", "gzip");
        }
        let request = builder.body(AsyncBody::from(request.frame))?;

        let mut response = self.http_client.send(request).await?;
        let status = response.status();
        if !status.is_success() {
            let mut body = Vec::new();
            response.body_mut().read_to_end(&mut body).await?;
            return Err(failure_from_response(
                "Cursor Tab API error",
                status,
                &String::from_utf8_lossy(&body),
            ));
        }
        Ok(StreamCppResponseReader {
            body: response.into_body(),
            decoder: ConnectDecoder::default(),
            accumulator: Some(StreamAccumulator::default()),
            pending_frames: VecDeque::new(),
            published_edit_count: 0,
            first_frame_at: None,
        })
    }
}

pub(crate) struct StreamCppResponseReader {
    body: AsyncBody,
    decoder: ConnectDecoder,
    accumulator: Option<StreamAccumulator>,
    pending_frames: VecDeque<ConnectFrame>,
    published_edit_count: usize,
    pub first_frame_at: Option<Instant>,
}

impl StreamCppResponseReader {
    /// Returns `None` once the `Complete` update has been returned.
    pub(crate) async fn next_update(&mut self) -> Result<Option<StreamUpdate>> {
        let mut chunk = [0; 8 * 1024];
        loop {
            let Some(accumulator) = self.accumulator.as_mut() else {
                return Ok(None);
            };
            if let Some(frame) = self.pending_frames.pop_front() {
                if accumulator.push_frame(frame)? {
                    return Ok(self.complete());
                }
                if accumulator.completed_edit_count() > self.published_edit_count
                    && let Some(partial) = accumulator.partial()
                {
                    self.published_edit_count = accumulator.completed_edit_count();
                    return Ok(Some(StreamUpdate::Partial(partial)));
                }
                continue;
            }

            let bytes_read = self.body.read(&mut chunk).await?;
            if bytes_read == 0 {
                std::mem::take(&mut self.decoder).finish()?;
                return Ok(self.complete());
            }
            let frames = self.decoder.push(&chunk[..bytes_read])?;
            if !frames.is_empty() && self.first_frame_at.is_none() {
                self.first_frame_at = Some(Instant::now());
            }
            self.pending_frames.extend(frames);
        }
    }

    fn complete(&mut self) -> Option<StreamUpdate> {
        let stream = self.accumulator.take()?.finish();
        log::debug!(
            "Cursor Tab accumulated stream: edits={}, cursor_target={:?}",
            stream.edits.len(),
            stream
                .cursor_prediction_target
                .as_ref()
                .map(|target| target.debug_summary()),
        );
        for (index, edit) in stream.edits.iter().enumerate() {
            log::debug!(
                "Cursor Tab accumulated edit {index}: text={:?}, suggestion_start_line={:?}, range={:?}, binding_id={:?}",
                edit.text,
                edit.suggestion_start_line,
                edit.range.map(|range| range.debug_summary()),
                edit.binding_id,
            );
        }
        Some(StreamUpdate::Complete(stream))
    }
}

fn stream_cpp_api_url(api_url: &str) -> Result<String> {
    let api_url = api_url.trim_end_matches('/');
    if api_url.is_empty() {
        bail!("Cursor Tab API URL must not be empty");
    }
    Ok(format!("{api_url}/{STREAM_CPP_PATH}"))
}

pub(crate) fn authorization_header_value(token: &str) -> String {
    let token = token.trim();
    if token
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
    {
        token.to_string()
    } else {
        format!("Bearer {token}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CURSOR_TAB_API_URL;

    #[test]
    fn accepts_raw_and_prefixed_bearer_tokens() {
        assert_eq!(authorization_header_value("jwt"), "Bearer jwt");
        assert_eq!(authorization_header_value(" bearer jwt "), "bearer jwt");
    }

    #[test]
    fn constructs_stream_cpp_service_url() {
        assert_eq!(
            stream_cpp_api_url(CURSOR_TAB_API_URL).unwrap(),
            "https://us-only.gcpp.cursor.sh/aiserver.v1.AiService/StreamCpp"
        );
    }
}
