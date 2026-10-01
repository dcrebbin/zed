use anyhow::{Result, bail};
use futures::AsyncReadExt as _;
use gpui::SharedString;
use http_client::HttpClient;
use std::sync::Arc;

use crate::{
    connect::{ConnectDecoder, ConnectFrame, encode_connect_message},
    request::StreamCppRequest,
    stream::{CursorTabStream, accumulate_stream_frames},
};

const STREAM_CPP_PATH: &str = "aiserver.v1.AiService/StreamCpp";

pub(crate) struct StreamCppConnection {
    pub http_client: Arc<dyn HttpClient>,
    pub api_url: SharedString,
    pub bearer_token: Arc<str>,
    pub client_version: String,
    pub request_id: String,
    pub session_id: String,
}

impl StreamCppConnection {
    pub(crate) async fn stream_cpp(self, request: StreamCppRequest) -> Result<CursorTabStream> {
        let request_body = encode_connect_message(&request)?;
        let request = http_client::Request::builder()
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
            )
            .body(http_client::AsyncBody::from(request_body))?;

        let mut response = self.http_client.send(request).await?;
        let status = response.status();
        if !status.is_success() {
            let mut body = Vec::new();
            response.body_mut().read_to_end(&mut body).await?;
            bail!(
                "Cursor Tab API error: {status} - {}",
                String::from_utf8_lossy(&body)
            );
        }

        let mut decoder = ConnectDecoder::default();
        let mut frames = Vec::new();
        let mut chunk = [0; 8 * 1024];
        let stream = loop {
            let bytes_read = response.body_mut().read(&mut chunk).await?;
            if bytes_read == 0 {
                decoder.finish()?;
                break accumulate_stream_frames(frames)?;
            }

            let decoded = decoder.push(&chunk[..bytes_read])?;
            let stream_is_complete = decoded.iter().any(|frame| {
                matches!(
                    frame,
                    ConnectFrame::Message(message) if message.done_stream == Some(true)
                )
            });
            frames.extend(decoded);
            if stream_is_complete {
                break accumulate_stream_frames(frames)?;
            }
        };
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
        Ok(stream)
    }
}

fn stream_cpp_api_url(api_url: &str) -> Result<String> {
    let api_url = api_url.trim_end_matches('/');
    if api_url.is_empty() {
        bail!("Cursor Tab API URL must not be empty");
    }
    Ok(format!("{api_url}/{STREAM_CPP_PATH}"))
}

fn authorization_header_value(token: &str) -> String {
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
