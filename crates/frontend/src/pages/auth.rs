//! Auth pages: login, register, change password (doc 02 FR-A1–A3).
//!
//! Passwords are sent over the session-cookie channel and never stored
//! in JS, localStorage or logs (FR-A1, NFR-S6).

use leptos::prelude::*;
use leptos_router::hooks::use_navigate;
use wasm_bindgen_futures::spawn_local;

use crate::api::{ApiError, apply_server_preferences, login, register, use_session};
use crate::components::icons::Logo;
use crate::constants::PASSWORD_MAX_CHARS;
use crate::i18n::{tr, use_locale};
use crate::theme::use_theme;

/// Login page.
#[component]
pub fn LoginPage() -> impl IntoView {
    let session = use_session();
    let locale = use_locale();
    let theme = use_theme();
    let navigate = use_navigate();
    let email: RwSignal<String> = RwSignal::new(String::new());
    let password: RwSignal<String> = RwSignal::new(String::new());
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);

    let submit = move |_| {
        let email_value = email.get();
        let password_value = password.get();
        if email_value.trim().is_empty() || password_value.is_empty() {
            error.set(Some(ApiError {
                status: 0,
                code: "validation_failed".to_string(),
                request_id: None,
            }));
            return;
        }
        // Clone per submit: `navigate` is `Clone`, and the `async move`
        // block below would otherwise move it out of this handler on
        // every call, leaving the handler `FnOnce` where `on:click`
        // needs `FnMut`.
        let navigate = navigate.clone();
        spawn_local(async move {
            match login(&email_value, &password_value).await {
                Ok(user) => {
                    // The typed profile carries the server locale/theme
                    // (STARTUP-LOAD, decision D-05).
                    apply_server_preferences(locale, theme, &user);
                    session.set(Some(user));
                    navigate("/files", Default::default());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    view! {
        <main class="auth-page" data-testid="login-page">
            <div class="auth-card">
                <div class="auth-brand">
                    <Logo />
                    <span>{move || tr("app.title")}</span>
                </div>
                <h1>{move || tr("auth.login.title")}</h1>
                <p class="hint">{move || tr("app.tagline")}</p>
                <label class="form-field">
                    <span>{move || tr("auth.login.email")}</span>
                    <input
                        type="email"
                        data-testid="login-email"
                        autocomplete="email"
                        prop:value=move || email.get()
                        on:input=move |ev| email.set(event_target_value(&ev))
                    />
                </label>
                <label class="form-field">
                    <span>{move || tr("auth.login.password")}</span>
                    <input
                        type="password"
                        data-testid="login-password"
                        autocomplete="current-password"
                        maxlength=PASSWORD_MAX_CHARS.to_string()
                        prop:value=move || password.get()
                        on:input=move |ev| password.set(event_target_value(&ev))
                    />
                </label>
                <button type="button" class="btn btn-primary auth-submit" data-testid="login-submit" on:click=submit>
                    {move || tr("auth.login.submit")}
                </button>
                <p class="auth-switch">
                    {move || tr("auth.login.no_account")} " "
                    <a href="/register">{move || tr("auth.login.register_link")}</a>
                </p>
                <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                    <p class="error" role="alert">
                        {move || error.get().map(|err| err.message()).unwrap_or_default()}
                    </p>
                </Show>
            </div>
        </main>
    }
}

/// Registration page.
#[component]
pub fn RegisterPage() -> impl IntoView {
    let session = use_session();
    let locale = use_locale();
    let theme = use_theme();
    let navigate = use_navigate();
    let email: RwSignal<String> = RwSignal::new(String::new());
    let display_name: RwSignal<String> = RwSignal::new(String::new());
    let password: RwSignal<String> = RwSignal::new(String::new());
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);

    let submit = move |_| {
        let email_value = email.get();
        let display_name_value = display_name.get();
        let password_value = password.get();
        if email_value.trim().is_empty() || password_value.is_empty() {
            error.set(Some(ApiError {
                status: 0,
                code: "validation_failed".to_string(),
                request_id: None,
            }));
            return;
        }
        // Clone per submit: `navigate` is `Clone`, and the `async move`
        // block below would otherwise move it out of this handler on
        // every call, leaving the handler `FnOnce` where `on:click`
        // needs `FnMut`.
        let navigate = navigate.clone();
        spawn_local(async move {
            match register(&email_value, &password_value, &display_name_value).await {
                Ok(user) => {
                    // The typed profile carries the server locale/theme
                    // (STARTUP-LOAD, decision D-05).
                    apply_server_preferences(locale, theme, &user);
                    session.set(Some(user));
                    navigate("/files", Default::default());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };

    view! {
        <main class="auth-page" data-testid="register-page">
            <div class="auth-card">
                <div class="auth-brand">
                    <Logo />
                    <span>{move || tr("app.title")}</span>
                </div>
                <h1>{move || tr("auth.register.title")}</h1>
                <p class="hint">{move || tr("app.tagline")}</p>
                <label class="form-field">
                    <span>{move || tr("auth.register.email")}</span>
                    <input
                        type="email"
                        data-testid="register-email"
                        autocomplete="email"
                        prop:value=move || email.get()
                        on:input=move |ev| email.set(event_target_value(&ev))
                    />
                </label>
                <label class="form-field">
                    <span>{move || tr("auth.register.display_name")}</span>
                    <input
                        type="text"
                        data-testid="register-display-name"
                        autocomplete="name"
                        prop:value=move || display_name.get()
                        on:input=move |ev| display_name.set(event_target_value(&ev))
                    />
                </label>
                <label class="form-field">
                    <span>{move || tr("auth.register.password")}</span>
                    <input
                        type="password"
                        data-testid="register-password"
                        autocomplete="new-password"
                        maxlength=PASSWORD_MAX_CHARS.to_string()
                        prop:value=move || password.get()
                        on:input=move |ev| password.set(event_target_value(&ev))
                    />
                </label>
                <p class="hint">{move || tr("auth.password_hint")}</p>
                <button type="button" class="btn btn-primary auth-submit" data-testid="register-submit" on:click=submit>
                    {move || tr("auth.register.submit")}
                </button>
                <p class="auth-switch">
                    {move || tr("auth.register.have_account")} " "
                    <a href="/login">{move || tr("auth.register.login_link")}</a>
                </p>
                <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                    <p class="error" role="alert">
                        {move || error.get().map(|err| err.message()).unwrap_or_default()}
                    </p>
                </Show>
            </div>
        </main>
    }
}
