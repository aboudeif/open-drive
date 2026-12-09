//! App shell navigation: brand, primary nav, settings gear menu.
//!
//! The header ends with a gear icon that opens a composite (grouped)
//! settings menu: language picker, dark-mode toggle, Activity, the
//! settings page, and sign out (Abdullah's 2026-12-09 feedback,
//! points 7/9/11). A language icon and a dark-mode icon also stay in
//! the header as quick access; the gear menu is the full entry point
//! (the quick icons are a shortcut, not a second home — everything in
//! the header also lives in the menu). The language picker reads its
//! locales from [`crate::i18n::available_locales`] (the one place that
//! lists them), so adding locale files later just works.
//!
//! All labels come from the locale files (NFR-C2). Icon buttons carry
//! their text label as an `aria-label` (NFR-I1).

use leptos::prelude::*;
use leptos_router::components::A;
use wasm_bindgen_futures::spawn_local;

use crate::api::{logout, persist_preferences, use_session};
use crate::components::icons::{Icon, Logo};
use crate::components::search::SearchBox;
use crate::i18n::{Locale, available_locales, set_locale, tr, use_locale};
use crate::theme::{Theme, set_theme, use_theme};

/// The next locale after `current`, cycling through the available
/// locales in picker order. With two locales this is a toggle; with
/// more it cycles (the full picker lives in the gear menu).
fn next_locale(current: Locale) -> Locale {
    let locales = available_locales();
    let position = locales.iter().position(|locale| *locale == current);
    match position {
        Some(index) => locales[(index + 1) % locales.len()],
        None => Locale::En,
    }
}

/// Top header rendered on every authenticated page.
#[component]
pub fn Nav() -> impl IntoView {
    let locale = use_locale();
    let theme = use_theme();
    let session = use_session();
    let menu_open: RwSignal<bool> = RwSignal::new(false);

    let close_menu = move |_| menu_open.set(false);
    let toggle_menu = move |_| menu_open.update(|open| *open = !*open);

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
        <aside class="app-sidebar">
            <A href="/" attr:class="brand"><Logo /><span>{move || tr("app.title")}</span></A>
            <nav class="sidebar-nav" aria-label=move || tr("nav.label")>
                <ul class="nav-links">
                    <li><A href="/files"><Icon kind="folder" /><span>{move || tr("nav.files")}</span></A></li>
                    <li><A href="/images"><Icon kind="image" /><span>{move || tr("nav.images")}</span></A></li>
                    <li><A href="/music"><Icon kind="audio" /><span>{move || tr("nav.music")}</span></A></li>
                    <li><A href="/videos"><Icon kind="video" /><span>{move || tr("nav.videos")}</span></A></li>
                    <li class="nav-divider"></li>
                    <li><A href="/activity"><Icon kind="activity" /><span>{move || tr("nav.activity")}</span></A></li>
                    <li><A href="/favorites"><Icon kind="star" /><span>{move || tr("files.favorites_title")}</span></A></li>
                    <li><A href="/trash"><Icon kind="trash" /><span>{move || tr("files.trash_title")}</span></A></li>
                </ul>
            </nav>
            <div class="sidebar-footer">
                <A href="/settings" attr:class="sidebar-settings"><Icon kind="storage" /><span>{move || tr("settings.quota")}</span></A>
            </div>
        </aside>
        <header class="app-header" on:click=close_menu>
            <nav class="nav" aria-label=move || tr("nav.label")>
                <SearchBox />
                <div class="header-spacer"></div>
                <div class="nav-end">
                    <Show
                        when=move || session.get().is_some()
                        fallback=|| view! {
                            <A href="/login" attr:class="btn">{move || tr("nav.login")}</A>
                        }
                    >
                        <span class="session-email">
                            {move || session.get().map(|user| user.email).unwrap_or_default()}
                        </span>
                    </Show>
                    // Quick access: language icon cycles the available
                    // locales; the full picker is in the gear menu.
                    // The choice is persisted to the server (decision
                    // D-05) so a reload does not revert it.
                    <button
                        type="button"
                        class="btn btn-icon"
                        data-testid="header-language"
                        aria-label=move || tr("settings.language")
                        on:click=move |_| {
                            let next = next_locale(locale.get());
                            set_locale(locale, next);
                            persist_preferences(Some(next), None);
                        }
                    >
                        <Icon kind="language" />
                    </button>
                    // Quick access: dark-mode icon toggles the theme.
                    <button
                        type="button"
                        class="btn btn-icon"
                        data-testid="header-theme"
                        aria-label=move || {
                            if theme.get() == Theme::Dark {
                                tr("nav.theme_light")
                            } else {
                                tr("nav.theme_dark")
                            }
                        }
                        aria-pressed=move || (theme.get() == Theme::Dark).to_string()
                        on:click=move |_| {
                            let next = theme.get().toggled();
                            set_theme(theme, next);
                            persist_preferences(None, Some(next));
                        }
                    >
                        {move || {
                            if theme.get() == Theme::Dark {
                                view! { <Icon kind="sun" /> }.into_any()
                            } else {
                                view! { <Icon kind="moon" /> }.into_any()
                            }
                        }}
                    </button>
                    <div class="settings-menu-wrap" on:click=move |ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <button
                            type="button"
                            class="account-trigger"
                            data-testid="settings-menu-toggle"
                            aria-label=move || tr("nav.settings_menu")
                            aria-haspopup="true"
                            aria-expanded=move || menu_open.get().to_string()
                            on:click=toggle_menu
                        >
                            <span class="account-initial">{move || session.get().and_then(|user| user.email.chars().next()).unwrap_or('?').to_uppercase().to_string()}</span>
                        </button>
                        <Show when=move || menu_open.get() fallback=|| view! { <></> }>
                            <div
                                class="settings-menu"
                                role="menu"
                                data-testid="settings-menu"
                                on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                                    if ev.key() == "Escape" {
                                        menu_open.set(false);
                                    }
                                }
                            >
                                <div class="settings-menu-section">
                                    <span class="settings-menu-heading">{move || tr("settings.language")}</span>
                                    <div class="locale-switcher" role="group" aria-label=move || tr("settings.language")>
                                        <For
                                            each=move || available_locales().to_vec()
                                            key=|item| item.code()
                                            let:choice
                                        >
                                            <button
                                                type="button"
                                                class:locale-active=move || locale.get() == choice
                                                aria-pressed=move || (locale.get() == choice).to_string()
                                                data-testid=format!("settings-menu-language-{}", choice.code())
                                                on:click=move |_| {
                                                    set_locale(locale, choice);
                                                    persist_preferences(Some(choice), None);
                                                    menu_open.set(false);
                                                }
                                            >{move || tr(&choice.label_key())}</button>
                                        </For>
                                    </div>
                                </div>
                                <div class="settings-menu-section">
                                    <span class="settings-menu-heading">{move || tr("settings.theme")}</span>
                                    <button
                                        type="button"
                                        class="btn btn-icon-text"
                                        data-testid="settings-menu-theme"
                                        aria-pressed=move || (theme.get() == Theme::Dark).to_string()
                                        on:click=move |_| {
                                            let next = theme.get().toggled();
                                            set_theme(theme, next);
                                            persist_preferences(None, Some(next));
                                        }
                                    >
                                        {move || {
                                            if theme.get() == Theme::Dark {
                                                view! { <Icon kind="sun" /> }.into_any()
                                            } else {
                                                view! { <Icon kind="moon" /> }.into_any()
                                            }
                                        }}
                                        <span>{move || tr("settings.dark_mode")}</span>
                                    </button>
                                    <div class="appearance-options" role="group" aria-label=move || tr("settings.theme")>
                                        <button type="button" class:locale-active=move || theme.get() == Theme::Light on:click=move |_| { set_theme(theme, Theme::Light); persist_preferences(None, Some(Theme::Light)); }>{move || tr("settings.theme_light")}</button>
                                        <button type="button" class:locale-active=move || theme.get() == Theme::Dark on:click=move |_| { set_theme(theme, Theme::Dark); persist_preferences(None, Some(Theme::Dark)); }>{move || tr("settings.theme_dark")}</button>
                                        <button type="button" class:locale-active=move || theme.get() == Theme::System on:click=move |_| { set_theme(theme, Theme::System); persist_preferences(None, Some(Theme::System)); }>{move || tr("settings.theme_system")}</button>
                                    </div>
                                </div>
                                <div class="settings-menu-section" on:click=close_menu>
                                    <A href="/activity" attr:class="settings-menu-link">
                                        {move || tr("nav.activity")}
                                    </A>
                                    <A href="/settings" attr:class="settings-menu-link">
                                        {move || tr("nav.settings")}
                                    </A>
                                </div>
                                <Show when=move || session.get().is_some() fallback=|| view! { <></> }>
                                    <div class="settings-menu-section">
                                        <button type="button" class="btn" data-testid="settings-menu-logout" on:click=do_logout>
                                            {move || tr("nav.logout")}
                                        </button>
                                    </div>
                                </Show>
                            </div>
                        </Show>
                    </div>
                </div>
            </nav>
        </header>
    }
}
