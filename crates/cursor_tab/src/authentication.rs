use gpui::{Action as _, App, AppContext as _, PromptButton, PromptLevel};
use http_client::StatusCode;
use serde_json::Value;

const AUTHENTICATION_TITLE: &str = "Authentication error";
const AUTHENTICATION_DETAIL: &str = "An authentication error has occurred. In Cursor: ensure you are logged in then copy your latest auth token and ensure it is updated within Zed.";
const CURSOR_TAB_SETTINGS_PATH: &str = "edit_predictions.providers";

#[derive(Clone, Debug)]
pub(crate) struct CursorAuthenticationError {
    pub title: String,
    pub detail: String,
    status: StatusCode,
    body: String,
}

impl std::fmt::Display for CursorAuthenticationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Cursor authentication failed: {} - {} ({})",
            self.status, self.body, self.detail
        )
    }
}

impl std::error::Error for CursorAuthenticationError {}

pub(crate) fn find_authentication_error(
    error: &anyhow::Error,
) -> Option<&CursorAuthenticationError> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CursorAuthenticationError>())
}

pub(crate) fn failure_from_response(prefix: &str, status: StatusCode, body: &str) -> anyhow::Error {
    let message = format!("{prefix}: {status} - {body}");
    if let Some(error) = authentication_error(status, body) {
        anyhow::Error::from(error).context(message)
    } else {
        anyhow::anyhow!(message)
    }
}

pub(crate) fn show_authentication_prompt(error: &CursorAuthenticationError, cx: &mut App) {
    let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    else {
        log::error!(
            "Cursor authentication failed ({}); no window was available to open provider settings",
            error.title
        );
        return;
    };

    let (title, detail) = prompt_copy(error);
    let windows_before = cx.windows();
    if let Err(error) = cx.update_window(window, |_, window, cx| {
        window.dispatch_action(
            zed_actions::OpenSettingsAt {
                path: CURSOR_TAB_SETTINGS_PATH.to_string(),
                target: None,
            }
            .boxed_clone(),
            cx,
        );
    }) {
        log::error!("failed to open Cursor Tab provider settings: {error:#}");
    }

    cx.defer(move |cx| {
        cx.defer(move |cx| {
            let Some(prompt_window) = cx
                .windows()
                .into_iter()
                .find(|candidate| !windows_before.contains(candidate))
                .or(Some(window))
            else {
                return;
            };
            let prompt = match cx.update_window(prompt_window, |_, window, cx| {
                if window.has_active_prompt() {
                    log::error!(
                        "Cursor authentication failed ({title}) while another prompt is open"
                    );
                    return None;
                }
                Some(window.prompt(
                    PromptLevel::Critical,
                    &title,
                    Some(&detail),
                    &[PromptButton::cancel("Dismiss")],
                    cx,
                ))
            }) {
                Ok(Some(prompt)) => prompt,
                Ok(None) => return,
                Err(error) => {
                    log::error!("failed to show the Cursor authentication prompt: {error:#}");
                    return;
                }
            };
            cx.spawn(async move |_cx| {
                prompt.await.ok();
            })
            .detach();
        });
    });
}

fn authentication_error(status: StatusCode, body: &str) -> Option<CursorAuthenticationError> {
    if !is_authentication_failure(status, body) {
        return None;
    }
    let (title, detail) = authentication_copy(body);
    Some(CursorAuthenticationError {
        title,
        detail,
        status,
        body: body.to_string(),
    })
}

fn is_authentication_failure(status: StatusCode, body: &str) -> bool {
    if status == StatusCode::UNAUTHORIZED {
        return true;
    }
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    value.get("code").and_then(Value::as_str) == Some("unauthenticated")
        || json_field_equals(&value, "error", "ERROR_NOT_LOGGED_IN")
        || json_field_equals(&value, "actionRequired", "login")
}

fn authentication_copy(body: &str) -> (String, String) {
    let value = serde_json::from_str::<Value>(body).ok();
    let title = value
        .as_ref()
        .and_then(|value| json_string_field(value, "title"))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| AUTHENTICATION_TITLE.to_string());
    let detail = value
        .as_ref()
        .and_then(|value| json_string_field(value, "detail"))
        .filter(|detail| !detail.is_empty())
        .unwrap_or_else(|| "You are not logged in.".to_string());
    (title, detail)
}

fn prompt_copy(error: &CursorAuthenticationError) -> (String, String) {
    let title = if error.title.is_empty() {
        AUTHENTICATION_TITLE.to_string()
    } else {
        error.title.clone()
    };
    (title, AUTHENTICATION_DETAIL.to_string())
}

fn json_string_field(value: &Value, field: &str) -> Option<String> {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get(field) {
                return Some(text.clone());
            }
            map.values()
                .find_map(|value| json_string_field(value, field))
        }
        Value::Array(values) => values
            .iter()
            .find_map(|value| json_string_field(value, field)),
        _ => None,
    }
}

fn json_field_equals(value: &Value, field: &str, expected: &str) -> bool {
    match value {
        Value::Object(map) => {
            map.get(field).and_then(Value::as_str) == Some(expected)
                || map
                    .values()
                    .any(|value| json_field_equals(value, field, expected))
        }
        Value::Array(values) => values
            .iter()
            .any(|value| json_field_equals(value, field, expected)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN_BODY: &str = r#"{"code":"unauthenticated","message":"Error","details":[{"type":"aiserver.v1.ErrorDetails","debug":{"error":"ERROR_NOT_LOGGED_IN","details":{"title":"Authentication error","detail":"If you are logged in, try logging out and back in.","isRetryable":false,"analyticsMetadata":{"actionRequired":"login"}}}}]}"#;

    #[test]
    fn reads_login_error_copy_from_cursor_payload() {
        let error = authentication_error(StatusCode::UNAUTHORIZED, LOGIN_BODY)
            .expect("401 login payload is an authentication failure");
        assert_eq!(error.title, "Authentication error");
        assert_eq!(
            error.detail,
            "If you are logged in, try logging out and back in."
        );
        let (title, detail) = prompt_copy(&error);
        assert_eq!(title, "Authentication error");
        assert_eq!(
            detail,
            "An authentication error has occurred. In Cursor: ensure you are logged in then copy your latest auth token and ensure it is updated within Zed."
        );
    }

    #[test]
    fn treats_not_logged_in_payload_as_authentication_failure() {
        assert!(authentication_error(StatusCode::BAD_REQUEST, LOGIN_BODY).is_some());
    }

    #[test]
    fn ignores_retryable_server_errors() {
        assert!(authentication_error(StatusCode::INTERNAL_SERVER_ERROR, "unavailable").is_none());
    }
}
