//! App shell navigation: brand, primary nav, locale switcher, session.
//!
//! All labels come from the locale files (NFR-C2). The locale switcher
//! flips English/Arabic and therefore the document direction (NFR-I2).

use leptos::prelude::*;
use leptos_router::components::A;
use wasm_bindgen_futures::spawn_local;

use crate::api::{logout, use_session};
use crate::i18n::{Locale, set_locale, tr, use_locale};

/// Top header rendered on every authenticated page.
#[component]
pub fn Nav() -> impl IntoView {
    let locale = use_locale();
    let session = use_session();

    let do_logout = move |_| {
        spawn_local(async move {
            let _ = logout().await;
            session.set(None);
            if let Some(window) = web_sys::window() {
                let _ = window.location().set_href("/login");
            }
        });
    };

    view! {
        <header class="app-header">
            <nav class="nav" aria-label=move || tr("nav.label")>
                <A href="/" attr:class="brand">{move || tr("app.title")}</A>
                <ul class="nav-links">
                    <li><A href="/files">{move || tr("nav.files")}</A></li>
                    <li><A href="/images">{move || tr("nav.images")}</A></li>
                    <li><A href="/music">{move || tr("nav.music")}</A></li>
                    <li><A href="/activity">{move || tr("nav.activity")}</A></li>
                    <li><A href="/search">{move || tr("nav.search")}</A></li>
                    <li><A href="/settings">{move || tr("nav.settings")}</A></li>
                </ul>
                <div class="nav-end">
                    <div class="locale-switcher" role="group" aria-label=move || tr("settings.language")>
                        <button
                            type="button"
                            class:locale-active=move || locale.get() == Locale::En
                            aria-pressed=move || (locale.get() == Locale::En).to_string()
                            on:click=move |_| set_locale(locale, Locale::En)
                        >{move || tr("settings.language_en")}</button>
                        <button
                            type="button"
                            class:locale-active=move || locale.get() == Locale::Ar
                            aria-pressed=move || (locale.get() == Locale::Ar).to_string()
                            on:click=move |_| set_locale(locale, Locale::Ar)
                        >{move || tr("settings.language_ar")}</button>
                    </div>
                    <Show
                        when=move || session.get().is_some()
                        fallback=|| view! {
                            <A href="/login" attr:class="btn">{move || tr("nav.login")}</A>
                        }
                    >
                        <span class="session-email">
                            {move || session.get().map(|user| user.email).unwrap_or_default()}
                        </span>
                        <button type="button" class="btn" on:click=do_logout>
                            {move || tr("nav.logout")}
                        </button>
                    </Show>
                </div>
            </nav>
        </header>
    }
}
