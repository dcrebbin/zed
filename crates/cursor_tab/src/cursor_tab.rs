mod authentication;
mod client;
mod connect;
mod cursor_tab_edit_prediction_delegate;
mod cursor_target;
mod debug_log;
mod edits;
mod file_sync;
mod multidiff;
#[cfg(test)]
mod perf_tests;
mod request;
mod request_context;
mod response;
mod safe_storage;
mod stream;

use gpui::{App, AppContext as _, Entity, Global, SharedString, Task};
use language::language_settings::all_language_settings;
use language_model::{ApiKeyState, AuthenticateError, EnvVar, env_var};
use std::sync::Arc;

pub use connect::{
    ConnectDecoder, ConnectFrame, EncodedConnectMessage, encode_compressed_connect_message,
    encode_connect_message,
};
pub use cursor_tab_edit_prediction_delegate::CursorTabEditPredictionDelegate;
pub use request::*;
pub use response::{CursorPredictionTarget, ModelInfo, RangeToReplace, StreamCppResponse};
pub use safe_storage::{cursor_state_database_path, retrieve_cursor_bearer_token};

pub const CURSOR_TAB_API_URL: &str = "https://us-only.gcpp.cursor.sh";
pub const CURSOR_TAB_MODEL: &str = "fast";

static CURSOR_TAB_BEARER_TOKEN_ENV_VAR: std::sync::LazyLock<EnvVar> =
    env_var!("CURSOR_TAB_BEARER_TOKEN");

struct GlobalCursorTabBearerToken(Entity<ApiKeyState>);

impl Global for GlobalCursorTabBearerToken {}

struct GlobalCursorTabAuthenticationError {
    bearer_token: Arc<str>,
}

impl Global for GlobalCursorTabAuthenticationError {}

pub fn cursor_tab_has_authentication_error(cx: &App) -> bool {
    let Some(error) = cx.try_global::<GlobalCursorTabAuthenticationError>() else {
        return false;
    };
    cursor_tab_bearer_token(cx).as_deref() == Some(error.bearer_token.as_ref())
}

pub(crate) fn note_cursor_tab_authentication_error(bearer_token: Arc<str>, cx: &mut App) {
    let already_noted = cx
        .try_global::<GlobalCursorTabAuthenticationError>()
        .is_some_and(|error| error.bearer_token == bearer_token);
    if already_noted {
        return;
    }
    cx.set_global(GlobalCursorTabAuthenticationError { bearer_token });
    cx.refresh_windows();
}

pub fn cursor_tab_api_url(cx: &App) -> SharedString {
    all_language_settings(None, cx)
        .edit_predictions
        .cursor_tab
        .api_url
        .clone()
        .into()
}

pub fn cursor_tab_bearer_token_state(cx: &mut App) -> Entity<ApiKeyState> {
    if let Some(global) = cx.try_global::<GlobalCursorTabBearerToken>() {
        return global.0.clone();
    }

    let api_url = cursor_tab_api_url(cx);
    let token = cx.new(|_| ApiKeyState::new(api_url, CURSOR_TAB_BEARER_TOKEN_ENV_VAR.clone()));
    cx.set_global(GlobalCursorTabBearerToken(token.clone()));
    token
}

pub fn cursor_tab_bearer_token(cx: &App) -> Option<Arc<str>> {
    let state = cx.try_global::<GlobalCursorTabBearerToken>()?;
    let api_url = cursor_tab_api_url(cx);
    state.0.read(cx).key(&api_url)
}

pub fn load_cursor_tab_bearer_token(cx: &mut App) -> Task<Result<(), AuthenticateError>> {
    let credentials_provider = zed_credentials_provider::global(cx);
    let api_url = cursor_tab_api_url(cx);
    cursor_tab_bearer_token_state(cx).update(cx, |token_state, cx| {
        token_state.load_if_needed(api_url, |state| state, credentials_provider, cx)
    })
}
