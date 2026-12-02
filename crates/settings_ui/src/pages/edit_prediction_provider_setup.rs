use codestral::{CODESTRAL_API_URL, codestral_api_key_state, codestral_api_url};
use cursor_tab::{
    CURSOR_TAB_API_URL, CURSOR_TAB_MODEL, cursor_tab_api_url, cursor_tab_bearer_token_state,
};
use edit_prediction::{
    ApiKeyState,
    mercury::{MERCURY_CREDENTIALS_URL, mercury_api_token},
    open_ai_compatible::{open_ai_compatible_api_token, open_ai_compatible_api_url},
};
use edit_prediction_ui::{get_available_providers, set_completion_provider};
use gpui::{App, Entity, ScrollHandle, TaskExt, prelude::*};
use language::language_settings::{AllLanguageSettings, EditPredictionProvider};

use settings::Settings as _;
use std::rc::Rc;
use ui::{ButtonLink, ConfiguredApiCard, ContextMenu, DropdownMenu, DropdownStyle, prelude::*};
use ui_input::InputField;
use workspace::AppState;

const OLLAMA_API_URL_PLACEHOLDER: &str = "http://localhost:11434";
const OLLAMA_MODEL_PLACEHOLDER: &str = "qwen2.5-coder:3b-base";

const OPEN_AI_COMPATIBLE_API_URL_PLACEHOLDER: &str = "http://localhost:8080/v1/completions";
const OPEN_AI_COMPATIBLE_MODEL_PLACEHOLDER: &str = "qwen2.5-coder:3b-base";

use crate::{
    SettingField, SettingItem, SettingsFieldMetadata, SettingsPageItem, SettingsWindow, USER,
    components::{SettingsInputField, SettingsSectionHeader},
};

pub(crate) fn render_edit_prediction_setup_page(
    settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let providers = [
        Some(render_provider_dropdown(window, cx)),
        Some(render_zed_provider(settings_window, window, cx).into_any_element()),
        Some(render_cursor_tab_provider(settings_window, window, cx).into_any_element()),
        render_github_copilot_provider(settings_window, window, cx)
            .map(IntoElement::into_any_element),
        Some(
            render_api_key_provider(
                IconName::Inception,
                "Mercury",
                ApiKeyDocs::Link {
                    dashboard_url: "https://platform.inceptionlabs.ai/dashboard/api-keys".into(),
                },
                CredentialKind::ApiKey,
                mercury_api_token(cx),
                |_cx| MERCURY_CREDENTIALS_URL,
                Some(
                    settings_window
                        .render_sub_page_items_section(
                            mercury_settings().iter().enumerate(),
                            true,
                            window,
                            cx,
                        )
                        .into_any_element(),
                ),
                window,
                cx,
            )
            .into_any_element(),
        ),
        Some(
            render_api_key_provider(
                IconName::AiMistral,
                "Codestral",
                ApiKeyDocs::Link {
                    dashboard_url: "https://console.mistral.ai/codestral".into(),
                },
                CredentialKind::ApiKey,
                codestral_api_key_state(cx),
                |cx| codestral_api_url(cx),
                Some(
                    settings_window
                        .render_sub_page_items_section(
                            codestral_settings().iter().enumerate(),
                            true,
                            window,
                            cx,
                        )
                        .into_any_element(),
                ),
                window,
                cx,
            )
            .into_any_element(),
        ),
        Some(render_ollama_provider(settings_window, window, cx).into_any_element()),
        Some(
            render_api_key_provider(
                IconName::AiOpenAiCompat,
                "OpenAI Compatible API",
                ApiKeyDocs::Custom {
                    message: "The API key sent as Authorization: Bearer {key}.".into(),
                },
                CredentialKind::ApiKey,
                open_ai_compatible_api_token(cx),
                |cx| open_ai_compatible_api_url(cx),
                Some(
                    settings_window
                        .render_sub_page_items_section(
                            open_ai_compatible_settings().iter().enumerate(),
                            true,
                            window,
                            cx,
                        )
                        .into_any_element(),
                ),
                window,
                cx,
            )
            .into_any_element(),
        ),
    ];

    div()
        .size_full()
        .child(
            v_flex()
                .id("ep-setup-page")
                .min_w_0()
                .size_full()
                .px_8()
                .pb_16()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .children(providers.into_iter().flatten()),
        )
        .into_any_element()
}

fn provider_label(provider: EditPredictionProvider, cx: &App) -> String {
    let Some(name) = provider.display_name() else {
        return "No provider set".to_string();
    };
    if provider == EditPredictionProvider::CursorTab
        && cursor_tab::cursor_tab_has_authentication_error(cx)
    {
        format!("{name} (AUTH ERROR)")
    } else {
        name.to_string()
    }
}

fn render_provider_dropdown(window: &mut Window, cx: &mut App) -> AnyElement {
    let current_provider = AllLanguageSettings::get_global(cx)
        .edit_predictions
        .provider;
    let current_provider_name = provider_label(current_provider, cx);

    let menu = ContextMenu::build(window, cx, move |mut menu, _, cx| {
        let available_providers = get_available_providers(cx);
        let fs = <dyn fs::Fs>::global(cx);

        for provider in available_providers {
            if provider.display_name().is_none() {
                continue;
            }
            let is_current = provider == current_provider;
            let label = provider_label(provider, cx);

            menu = menu.toggleable_entry(label, is_current, IconPosition::Start, None, {
                let fs = fs.clone();
                move |_, cx| {
                    set_completion_provider(fs.clone(), cx, provider);
                }
            });
        }
        menu
    });

    v_flex()
        .id("provider-selector")
        .min_w_0()
        .gap_1p5()
        .child(SettingsSectionHeader::new("Active Provider").no_padding(true))
        .child(
            h_flex()
                .pt_2p5()
                .w_full()
                .min_w_0()
                .justify_between()
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .max_w_1_2()
                        .child(Label::new("Provider"))
                        .child(
                            Label::new("Select which provider to use for edit predictions.")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
                .child(
                    DropdownMenu::new("provider-dropdown", current_provider_name, menu)
                        .tab_index(0)
                        .style(DropdownStyle::Outlined),
                ),
        )
        .into_any_element()
}

enum ApiKeyDocs {
    Link { dashboard_url: SharedString },
    Custom { message: SharedString },
}

#[derive(Clone, Copy)]
enum CredentialKind {
    ApiKey,
    BearerToken,
}

impl CredentialKind {
    fn name(self) -> &'static str {
        match self {
            Self::ApiKey => "API Key",
            Self::BearerToken => "Bearer Token",
        }
    }

    fn reset_label(self) -> &'static str {
        match self {
            Self::ApiKey => "Reset Key",
            Self::BearerToken => "Reset Token",
        }
    }
}

fn render_api_key_provider(
    icon: IconName,
    title: &'static str,
    docs: ApiKeyDocs,
    credential_kind: CredentialKind,
    api_key_state: Entity<ApiKeyState>,
    current_url: fn(&App) -> SharedString,
    additional_fields: Option<AnyElement>,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let weak_page = cx.weak_entity();
    let credentials_provider = zed_credentials_provider::global(cx);
    _ = window.use_keyed_state(current_url(cx), cx, |_, cx| {
        let task = api_key_state.update(cx, |key_state, cx| {
            key_state.load_if_needed(
                current_url(cx),
                |state| state,
                credentials_provider.clone(),
                cx,
            )
        });
        cx.spawn(async move |_, cx| {
            task.await.ok();
            weak_page
                .update(cx, |_, cx| {
                    cx.notify();
                })
                .ok();
        })
    });

    let (has_key, env_var_name, is_from_env_var) = api_key_state.read_with(cx, |state, _| {
        (
            state.has_key(),
            Some(state.env_var_name().clone()),
            state.is_from_env_var(),
        )
    });

    let write_key: Rc<dyn Fn(Option<String>, &mut App)> =
        Rc::new(move |api_key: Option<String>, cx: &mut App| {
            let credentials_provider = zed_credentials_provider::global(cx);
            api_key_state
                .update(cx, |key_state, cx| {
                    let url = current_url(cx);
                    key_state.store(
                        url,
                        api_key,
                        |key_state| key_state,
                        credentials_provider,
                        cx,
                    )
                })
                .detach_and_log_err(cx);
        });

    let safe_storage_retrieval = (title == "Cursor Tab" && !is_from_env_var).then(|| {
        let write_key = write_key.clone();
        render_cursor_safe_storage_retrieval(
            Rc::new(move |token, cx| (*write_key)(Some(token), cx)),
            window,
            cx,
        )
    });

    let cursor_tab_warning = (title == "Cursor Tab").then(|| {
        h_flex()
            .w_full()
            .min_w_0()
            .gap_1p5()
            .items_center()
            .child(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(
                        "Use at your own risk. This is not an official Cursor integration: it reuses your Cursor session token, which may break at any time or violate Cursor's terms of service.",
                    )
                    .size(LabelSize::Small)
                    .color(Color::Warning),
                ),
            )
    });

    let base_container = v_flex().id(title).min_w_0().pt_8().gap_1p5();

    let mut header = SettingsSectionHeader::new(title)
        .icon(icon)
        .no_padding(true);
    if title == "Cursor Tab" && cursor_tab::cursor_tab_has_authentication_error(cx) {
        header = header.icon_color(Color::Custom(Color::Disabled.color(cx).opacity(0.55)));
    }

    let description = match docs {
        ApiKeyDocs::Custom { message } => div().min_w_0().w_full().child(
            Label::new(message)
                .size(LabelSize::Small)
                .color(Color::Muted),
        ),
        ApiKeyDocs::Link { dashboard_url } => h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_0p5()
            .child(
                Label::new("Visit the")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                ButtonLink::new(format!("{title} dashboard"), dashboard_url)
                    .no_icon(true)
                    .label_size(LabelSize::Small)
                    .label_color(Color::Muted),
            )
            .child(
                Label::new("to generate an API key.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            ),
    };

    let configured_card_label = if is_from_env_var {
        format!("{} Set in Environment Variable", credential_kind.name())
    } else {
        format!("{} Configured", credential_kind.name())
    };

    let container = if has_key {
        base_container
            .child(header)
            .children(cursor_tab_warning)
            .children(safe_storage_retrieval)
            .child(
            ConfiguredApiCard::new(format!("{title}-reset-key"), configured_card_label)
                .button_label(credential_kind.reset_label())
                .button_tab_index(0)
                .disabled(is_from_env_var)
                .when_some(env_var_name, |this, env_var_name| {
                    this.when(is_from_env_var, |this| {
                        this.tooltip_label(format!(
                            "To reset your API key, unset the {} environment variable.",
                            env_var_name
                        ))
                    })
                })
                .on_click(move |_, _, cx| {
                    (*write_key)(None, cx);
                }),
        )
    } else {
        base_container
            .child(header)
            .children(cursor_tab_warning)
            .children(safe_storage_retrieval)
            .child(
            h_flex()
                .pt_2p5()
                .w_full()
                .min_w_0()
                .justify_between()
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .max_w_1_2()
                        .gap_0p5()
                        .child(Label::new(credential_kind.name()))
                        .child(description)
                        .when_some(env_var_name, |this, env_var_name| {
                            this.child({
                                let label = format!(
                                    "Or set the {} env var and restart Zed.",
                                    env_var_name.as_ref()
                                );
                                Label::new(label).size(LabelSize::Small).color(Color::Muted)
                            })
                        }),
                )
                .child(
                    SettingsInputField::new(format!("{}-api-key-input", title))
                        .tab_index(0)
                        .with_placeholder("xxxxxxxxxxxxxxxxxxxx")
                        .aria_label(format!("{} {}", title, credential_kind.name()))
                        .on_confirm(move |api_key, _window, cx| {
                            write_key(api_key.filter(|key| !key.is_empty()), cx);
                        }),
                ),
        )
    };

    container.when_some(additional_fields, |this, additional_fields| {
        this.child(
            div()
                .map(|this| if has_key { this.mt_1() } else { this.mt_4() })
                .px_neg_8()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(additional_fields),
        )
    })
}

/// The "Cursor Safe Storage key" input and the button that uses it to read and
/// decrypt the bearer token from Cursor's local state database.
fn render_cursor_safe_storage_retrieval(
    store_token: Rc<dyn Fn(String, &mut App)>,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let key_input = window.use_keyed_state("cursor-tab-safe-storage-key", cx, |window, cx| {
        InputField::new(window, cx, "Cursor Safe Storage key").masked(true)
    });
    // The status message and whether it is an error.
    let status = window.use_keyed_state("cursor-tab-safe-storage-status", cx, |_, _| {
        None::<(SharedString, bool)>
    });
    let current_status = status.read(cx).clone();

    let retrieve = {
        let key_input = key_input.clone();
        let status = status.clone();
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            let safe_storage_key = key_input.read(cx).text(cx);
            status.update(cx, |status, cx| {
                *status = Some(("Retrieving token from Cursor…".into(), false));
                cx.notify();
            });
            let store_token = store_token.clone();
            let status = status.clone();
            cx.spawn(async move |cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        cursor_tab::retrieve_cursor_bearer_token(&safe_storage_key)
                    })
                    .await;
                cx.update(|cx| {
                    let message = match result {
                        Ok(token) => {
                            store_token(token, cx);
                            ("Bearer token retrieved and saved.".into(), false)
                        }
                        Err(error) => (format!("{error:#}").into(), true),
                    };
                    status.update(cx, |status, cx| {
                        *status = Some(message);
                        cx.notify();
                    });
                });
            })
            .detach();
        }
    };

    v_flex()
        .pt_2p5()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .max_w_1_2()
                        .gap_0p5()
                        .child(Label::new("Cursor Safe Storage key"))
                        .child(
                            Label::new(
                                "To find it, use Keychain Access on this Mac. It is only used to decrypt the token Cursor stored on this machine.",
                            )
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                        )
                        .child(
                            v_flex().gap_0p5().children(
                                [
                                    "Open Keychain Access",
                                    "Search for \"Cursor Safe Storage\"",
                                    "Right Click -> Copy Password -> Authenticate",
                                    "Paste the password here",
                                ]
                                .into_iter()
                                .enumerate()
                                .map(|(index, step)| {
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_1()
                                        .items_start()
                                        .child(
                                            div().w_4().flex_none().child(
                                                Label::new(format!("{}.", index + 1))
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted),
                                            ),
                                        )
                                        .child(
                                            div().flex_1().min_w_0().child(
                                                Label::new(step)
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted),
                                            ),
                                        )
                                }),
                            ),
                        ),
                )
                .child(div().min_w_64().child(key_input)),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .child(
                    div().min_w_0().when_some(current_status, |this, (message, is_error)| {
                        this.child(Label::new(message).size(LabelSize::Small).color(
                            if is_error {
                                Color::Error
                            } else {
                                Color::Muted
                            },
                        ))
                    }),
                )
                .child(
                    Button::new("cursor-tab-retrieve-token", "Retrieve Bearer Token")
                        .style(ButtonStyle::Outlined)
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .on_click(retrieve),
                ),
        )
        .into_any_element()
}

fn render_ollama_provider(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let ollama_settings = ollama_settings();
    let additional_fields = settings_window
        .render_sub_page_items_section(ollama_settings.iter().enumerate(), true, window, cx)
        .into_any_element();

    v_flex()
        .id("ollama")
        .min_w_0()
        .pt_8()
        .gap_1p5()
        .child(
            SettingsSectionHeader::new("Ollama")
                .icon(IconName::AiOllama)
                .no_padding(true),
        )
        .child(div().px_neg_8().child(additional_fields))
}

fn ollama_settings() -> Box<[SettingsPageItem]> {
    Box::new([
        SettingsPageItem::SettingItem(SettingItem {
            title: "API URL",
            description: "The base URL of your Ollama server.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .ollama
                        .as_ref()?
                        .api_url
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .ollama
                        .get_or_insert_default()
                        .api_url = value;
                },
                json_path: Some("edit_predictions.ollama.api_url"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some(OLLAMA_API_URL_PLACEHOLDER),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Model",
            description: "The Ollama model to use for edit predictions.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .ollama
                        .as_ref()?
                        .model
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .ollama
                        .get_or_insert_default()
                        .model = value;
                },
                json_path: Some("edit_predictions.ollama.model"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some(OLLAMA_MODEL_PLACEHOLDER),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Prompt Format",
            description: "The prompt format to use when requesting predictions. Set to Infer to have the format inferred based on the model name.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .ollama
                        .as_ref()?
                        .prompt_format
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .ollama
                        .get_or_insert_default()
                        .prompt_format = value;
                },
                json_path: Some("edit_predictions.ollama.prompt_format"),
            }),
            files: USER,
            metadata: None,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Max Output Tokens",
            description: "The maximum number of tokens to generate.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .ollama
                        .as_ref()?
                        .max_output_tokens
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .ollama
                        .get_or_insert_default()
                        .max_output_tokens = value;
                },
                json_path: Some("edit_predictions.ollama.max_output_tokens"),
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Prediction Debounce",
            description: "Delay in milliseconds before automatically requesting a prediction after typing stops. Set to 0 to request predictions immediately.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .ollama
                        .as_ref()?
                        .prediction_debounce
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .ollama
                        .get_or_insert_default()
                        .prediction_debounce = value;
                },
                json_path: Some("edit_predictions.ollama.prediction_debounce"),
            }),
            metadata: None,
            files: USER,
        }),
    ])
}

fn open_ai_compatible_settings() -> Box<[SettingsPageItem]> {
    Box::new([
        SettingsPageItem::SettingItem(SettingItem {
            title: "API URL",
            description: "The URL of your OpenAI-compatible server's completions API.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .open_ai_compatible_api
                        .as_ref()?
                        .api_url
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .open_ai_compatible_api
                        .get_or_insert_default()
                        .api_url = value;
                },
                json_path: Some("edit_predictions.open_ai_compatible_api.api_url"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some(OPEN_AI_COMPATIBLE_API_URL_PLACEHOLDER),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Model",
            description: "The model string to pass to the OpenAI-compatible server.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .open_ai_compatible_api
                        .as_ref()?
                        .model
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .open_ai_compatible_api
                        .get_or_insert_default()
                        .model = value;
                },
                json_path: Some("edit_predictions.open_ai_compatible_api.model"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some(OPEN_AI_COMPATIBLE_MODEL_PLACEHOLDER),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Prompt Format",
            description: "The prompt format to use when requesting predictions. Set to Infer to have the format inferred based on the model name.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .open_ai_compatible_api
                        .as_ref()?
                        .prompt_format
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .open_ai_compatible_api
                        .get_or_insert_default()
                        .prompt_format = value;
                },
                json_path: Some("edit_predictions.open_ai_compatible_api.prompt_format"),
            }),
            files: USER,
            metadata: None,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Max Output Tokens",
            description: "The maximum number of tokens to generate.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .open_ai_compatible_api
                        .as_ref()?
                        .max_output_tokens
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .open_ai_compatible_api
                        .get_or_insert_default()
                        .max_output_tokens = value;
                },
                json_path: Some("edit_predictions.open_ai_compatible_api.max_output_tokens"),
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Prediction Debounce",
            description: "Delay in milliseconds before automatically requesting a prediction after typing stops. Set to 0 to request predictions immediately.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .open_ai_compatible_api
                        .as_ref()?
                        .prediction_debounce
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .open_ai_compatible_api
                        .get_or_insert_default()
                        .prediction_debounce = value;
                },
                json_path: Some("edit_predictions.open_ai_compatible_api.prediction_debounce"),
            }),
            metadata: None,
            files: USER,
        }),
    ])
}

fn codestral_settings() -> Box<[SettingsPageItem]> {
    Box::new([
        SettingsPageItem::SettingItem(SettingItem {
            title: "API URL",
            description: "The API URL to use for Codestral.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .codestral
                        .as_ref()?
                        .api_url
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .codestral
                        .get_or_insert_default()
                        .api_url = value;
                },
                json_path: Some("edit_predictions.codestral.api_url"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some(CODESTRAL_API_URL),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Max Tokens",
            description: "The maximum number of tokens to generate.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .codestral
                        .as_ref()?
                        .max_tokens
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .codestral
                        .get_or_insert_default()
                        .max_tokens = value;
                },
                json_path: Some("edit_predictions.codestral.max_tokens"),
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Model",
            description: "The Codestral model id to use.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .codestral
                        .as_ref()?
                        .model
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .codestral
                        .get_or_insert_default()
                        .model = value;
                },
                json_path: Some("edit_predictions.codestral.model"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some("codestral-latest"),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Prediction Debounce",
            description: "Delay in milliseconds before automatically requesting a prediction after typing stops. Set to 0 to request predictions immediately.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .codestral
                        .as_ref()?
                        .prediction_debounce
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .codestral
                        .get_or_insert_default()
                        .prediction_debounce = value;
                },
                json_path: Some("edit_predictions.codestral.prediction_debounce"),
            }),
            metadata: None,
            files: USER,
        }),
    ])
}

fn cursor_tab_settings() -> Box<[SettingsPageItem]> {
    Box::new([
        SettingsPageItem::SettingItem(SettingItem {
            title: "API URL",
            description: "The API host used for Cursor Tab requests.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .cursor_tab
                        .as_ref()?
                        .api_url
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .cursor_tab
                        .get_or_insert_default()
                        .api_url = value;
                },
                json_path: Some("edit_predictions.cursor_tab.api_url"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some(CURSOR_TAB_API_URL),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Model",
            description: "The model used for Cursor Tab completions.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .cursor_tab
                        .as_ref()?
                        .model
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .cursor_tab
                        .get_or_insert_default()
                        .model = value;
                },
                json_path: Some("edit_predictions.cursor_tab.model"),
            }),
            metadata: Some(Box::new(SettingsFieldMetadata {
                placeholder: Some(CURSOR_TAB_MODEL),
                ..Default::default()
            })),
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Cursor Client Version",
            description: "The Cursor client version sent with completion requests.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .cursor_tab
                        .as_ref()?
                        .client_version
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .cursor_tab
                        .get_or_insert_default()
                        .client_version = value;
                },
                json_path: Some("edit_predictions.cursor_tab.client_version"),
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Request ID",
            description: "The x-request-id header sent with Cursor Tab completion requests.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .cursor_tab
                        .as_ref()?
                        .request_id
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .cursor_tab
                        .get_or_insert_default()
                        .request_id = value;
                },
                json_path: Some("edit_predictions.cursor_tab.request_id"),
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Session ID",
            description: "The x-session-id header sent with Cursor Tab completion requests.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .cursor_tab
                        .as_ref()?
                        .session_id
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .cursor_tab
                        .get_or_insert_default()
                        .session_id = value;
                },
                json_path: Some("edit_predictions.cursor_tab.session_id"),
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "File Sync Client Key",
            description: "The x-fs-client-key header sent with Cursor file sync requests.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .cursor_tab
                        .as_ref()?
                        .file_sync_client_key
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .cursor_tab
                        .get_or_insert_default()
                        .file_sync_client_key = value;
                },
                json_path: Some("edit_predictions.cursor_tab.file_sync_client_key"),
            }),
            metadata: None,
            files: USER,
        }),
        SettingsPageItem::SettingItem(SettingItem {
            title: "Prediction Debounce",
            description: "Delay in milliseconds before automatically requesting a prediction after typing stops. Set to 0 to request predictions immediately.",
            field: Box::new(SettingField {
                organization_override: None,
                pick: |settings| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .as_ref()?
                        .cursor_tab
                        .as_ref()?
                        .prediction_debounce
                        .as_ref()
                },
                write: |settings, value, _app: &App| {
                    settings
                        .project
                        .all_languages
                        .edit_predictions
                        .get_or_insert_default()
                        .cursor_tab
                        .get_or_insert_default()
                        .prediction_debounce = value;
                },
                json_path: Some("edit_predictions.cursor_tab.prediction_debounce"),
            }),
            metadata: None,
            files: USER,
        }),
    ])
}

fn render_cursor_tab_provider(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let settings = cursor_tab_settings();
    let fields = settings_window
        .render_sub_page_items_section(settings.iter().enumerate(), true, window, cx)
        .into_any_element();

    render_api_key_provider(
        IconName::EditorCursor,
        "Cursor Tab",
        ApiKeyDocs::Custom {
            message: "The bearer token copied from a Cursor StreamCpp request.".into(),
        },
        CredentialKind::BearerToken,
        cursor_tab_bearer_token_state(cx),
        cursor_tab_api_url,
        Some(fields),
        window,
        cx,
    )
}

fn mercury_settings() -> Box<[SettingsPageItem]> {
    Box::new([SettingsPageItem::SettingItem(SettingItem {
        title: "Prediction Debounce",
        description: "Delay in milliseconds before automatically requesting a prediction after typing stops. Set to 0 to request predictions immediately.",
        field: Box::new(SettingField {
            organization_override: None,
            pick: |settings| {
                settings
                    .project
                    .all_languages
                    .edit_predictions
                    .as_ref()?
                    .mercury
                    .as_ref()?
                    .prediction_debounce
                    .as_ref()
            },
            write: |settings, value, _app: &App| {
                settings
                    .project
                    .all_languages
                    .edit_predictions
                    .get_or_insert_default()
                    .mercury
                    .get_or_insert_default()
                    .prediction_debounce = value;
            },
            json_path: Some("edit_predictions.mercury.prediction_debounce"),
        }),
        metadata: None,
        files: USER,
    })])
}

fn zed_settings() -> Box<[SettingsPageItem]> {
    Box::new([SettingsPageItem::SettingItem(SettingItem {
        title: "Prediction Debounce",
        description: "Delay in milliseconds before automatically requesting a prediction after typing stops. Set to 0 to request predictions immediately.",
        field: Box::new(SettingField {
            organization_override: None,
            pick: |settings| {
                settings
                    .project
                    .all_languages
                    .edit_predictions
                    .as_ref()?
                    .zed
                    .as_ref()?
                    .prediction_debounce
                    .as_ref()
            },
            write: |settings, value, _app: &App| {
                settings
                    .project
                    .all_languages
                    .edit_predictions
                    .get_or_insert_default()
                    .zed
                    .get_or_insert_default()
                    .prediction_debounce = value;
            },
            json_path: Some("edit_predictions.zed.prediction_debounce"),
        }),
        metadata: None,
        files: USER,
    })])
}

fn render_zed_provider(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let zed_settings = zed_settings();
    let additional_fields = settings_window
        .render_sub_page_items_section(zed_settings.iter().enumerate(), true, window, cx)
        .into_any_element();

    v_flex()
        .id("zed")
        .min_w_0()
        .pt_8()
        .gap_1p5()
        .child(
            SettingsSectionHeader::new("Zed Predictions")
                .icon(IconName::ZedPredict)
                .no_padding(true),
        )
        .child(div().px_neg_8().child(additional_fields))
}

fn copilot_settings() -> Box<[SettingsPageItem]> {
    Box::new([SettingsPageItem::SettingItem(SettingItem {
        title: "Prediction Debounce",
        description: "Delay in milliseconds before automatically requesting a prediction after typing stops. Set to 0 to request predictions immediately.",
        field: Box::new(SettingField {
            organization_override: None,
            pick: |settings| {
                settings
                    .project
                    .all_languages
                    .edit_predictions
                    .as_ref()?
                    .copilot
                    .as_ref()?
                    .prediction_debounce
                    .as_ref()
            },
            write: |settings, value, _app: &App| {
                settings
                    .project
                    .all_languages
                    .edit_predictions
                    .get_or_insert_default()
                    .copilot
                    .get_or_insert_default()
                    .prediction_debounce = value;
            },
            json_path: Some("edit_predictions.copilot.prediction_debounce"),
        }),
        metadata: None,
        files: USER,
    })])
}

fn render_github_copilot_provider(
    settings_window: &SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> Option<impl IntoElement> {
    let configuration_view = window.use_state(cx, |_, cx| {
        copilot_ui::ConfigurationView::new(
            move |cx| {
                let app_state = AppState::global(cx);
                copilot::GlobalCopilotAuth::try_get_or_init(app_state, cx)
                    .is_some_and(|copilot| copilot.0.read(cx).is_authenticated())
            },
            copilot_ui::ConfigurationMode::EditPrediction,
            cx,
        )
    });

    let additional_fields = settings_window
        .render_sub_page_items_section(copilot_settings().iter().enumerate(), true, window, cx)
        .into_any_element();

    Some(
        v_flex()
            .id("github-copilot")
            .min_w_0()
            .pt_8()
            .gap_1p5()
            .child(
                SettingsSectionHeader::new("GitHub Copilot")
                    .icon(IconName::Copilot)
                    .no_padding(true),
            )
            .child(configuration_view)
            .child(div().px_neg_8().child(additional_fields)),
    )
}
