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

pub const CURSOR_TAB_API_URL: &str = "https://us-only.gcpp.cursor.sh";
pub const CURSOR_TAB_MODEL: &str = "fast";

static CURSOR_TAB_BEARER_TOKEN_ENV_VAR: std::sync::LazyLock<EnvVar> =
    env_var!("CURSOR_TAB_BEARER_TOKEN");

struct GlobalCursorTabBearerToken(Entity<ApiKeyState>);

impl Global for GlobalCursorTabBearerToken {}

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
    let api_url = cursor_tab_api_url(cx);
    cx.try_global::<GlobalCursorTabBearerToken>()?
        .0
        .read(cx)
        .key(&api_url)
}

pub fn load_cursor_tab_bearer_token(cx: &mut App) -> Task<Result<(), AuthenticateError>> {
    let credentials_provider = zed_credentials_provider::global(cx);
    let api_url = cursor_tab_api_url(cx);
    cursor_tab_bearer_token_state(cx).update(cx, |token_state, cx| {
        token_state.load_if_needed(api_url, |state| state, credentials_provider, cx)
    })
}
