//! Application shell navigation: persistent sidebar, top global header,
//! notifications popover, keyboard-shortcuts help modal, and account menu.
//!
//! Exclusions enforced by design: no Upgrade Plan, Free Plan badge,
//! fake quota (e.g. 100 GB), or Desktop App Download cards/CTAs appear
//! anywhere in the sidebar, header, or account menu. Storage shows
//! factual server usage only (`GET /api/v1/storage/usage`).

use leptos::prelude::*;
use leptos_router::components::A;
use leptos_router::hooks::use_navigate;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    NotificationItem, StorageUsage, get_storage_usage, get_unread_notification_count,
    list_notifications, logout, mark_all_notifications_read, mark_notification_read,
    persist_preferences, use_session,
};
use crate::components::icons::{Icon, Logo};
use crate::components::search::SearchBox;
use crate::format::{format_short_date_ms, format_size};
use crate::i18n::{available_locales, set_locale, tr, tr_params, use_locale};
use crate::theme::{Theme, set_theme, use_theme};

/// Counter signal that features bump after mutations (upload, delete,
/// restore) so the sidebar storage summary stays live.
#[derive(Clone, Copy)]
pub struct StorageRefreshContext(pub RwSignal<u64>);

pub fn provide_storage_refresh() -> StorageRefreshContext {
    let ctx = StorageRefreshContext(RwSignal::new(0));
    provide_context(ctx);
    ctx
}

pub fn use_storage_refresh() -> Option<StorageRefreshContext> {
    use_context::<StorageRefreshContext>()
}

fn initials_for(email: &str, display_name: Option<&str>) -> String {
    let source = display_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(email);
    let mut chars = source.chars().filter(|ch| ch.is_alphanumeric());
    let first = chars.next().unwrap_or('?');
    first.to_uppercase().to_string()
}

fn notification_text(item: &NotificationItem) -> String {
    let file = item.file_name.as_deref().unwrap_or("");
    match item.kind.as_str() {
        "comment.reply" => tr_params("notifications.reply", &[("file", file)]),
        "comment.mention" => tr_params("notifications.mention", &[("file", file)]),
        _ => tr_params("notifications.top_level", &[("file", file)]),
    }
}

/// Persistent sidebar + global header rendered on every authenticated route.
#[component]
pub fn Nav() -> AnyView {
    let locale = use_locale();
    let theme = use_theme();
    let session = use_session();
    let navigate = use_navigate();
    let storage_refresh = use_storage_refresh();

    let menu_open: RwSignal<bool> = RwSignal::new(false);
    let notif_open: RwSignal<bool> = RwSignal::new(false);
    let help_open: RwSignal<bool> = RwSignal::new(false);
    let mobile_nav_open: RwSignal<bool> = RwSignal::new(false);

    let storage: RwSignal<Option<StorageUsage>> = RwSignal::new(None);
    let unread_count: RwSignal<u64> = RwSignal::new(0);
    let notifications: RwSignal<Vec<NotificationItem>> = RwSignal::new(Vec::new());
    let notif_loading: RwSignal<bool> = RwSignal::new(false);

    // Load factual storage usage and unread notifications whenever session
    // becomes available or storage_refresh ticks.
    Effect::new(move |_| {
        let _tick = storage_refresh.map(|ctx| ctx.0.get()).unwrap_or(0);
        if session.get().is_some() {
            spawn_local(async move {
                if let Ok(usage) = get_storage_usage().await {
                    storage.set(Some(usage));
                }
                if let Ok(count) = get_unread_notification_count().await {
                    unread_count.set(count);
                }
            });
        }
    });

    let close_all = move |_| {
        menu_open.set(false);
        notif_open.set(false);
    };

    let toggle_menu = move |ev: leptos::ev::MouseEvent| {
        ev.stop_propagation();
        notif_open.set(false);
        menu_open.update(|open| *open = !*open);
    };

    let toggle_notif = move |ev: leptos::ev::MouseEvent| {
        ev.stop_propagation();
        menu_open.set(false);
        let will_open = !notif_open.get();
        notif_open.set(will_open);
        if will_open {
            notif_loading.set(true);
            spawn_local(async move {
                if let Ok(list) = list_notifications(None).await {
                    notifications.set(list.items);
                }
                if let Ok(count) = get_unread_notification_count().await {
                    unread_count.set(count);
                }
                notif_loading.set(false);
            });
        }
    };

    let mark_all_read = move |_| {
        spawn_local(async move {
            if mark_all_notifications_read().await.is_ok() {
                unread_count.set(0);
                notifications.update(|items| {
                    for item in items.iter_mut() {
                        item.is_read = true;
                    }
                });
            }
        });
    };

    let open_notification = Callback::new(move |item: NotificationItem| {
        let id = item.id.clone();
        let file_id = item.file_id.clone();
        let was_read = item.is_read;
        notif_open.set(false);
        if !was_read {
            spawn_local(async move {
                if mark_notification_read(&id).await.is_ok() {
                    unread_count.update(|c| *c = c.saturating_sub(1));
                }
            });
        }
        let dest = format!("/files?select={}", crate::api::url_encode(&file_id));
        navigate(&dest, Default::default());
    });

    let do_logout = move |_| {
        menu_open.set(false);
        spawn_local(async move {
            let _ = logout().await;
            session.set(None);
            if let Some(window) = web_sys::window() {
                let _ = window.location().set_href("/login");
            }
        });
    };

    view! {
        <>
        {view! {
        <aside class="app-sidebar" class:mobile-open=move || mobile_nav_open.get()>
            <div class="sidebar-top">
                <A href="/files" attr:class="brand" on:click=move |_| mobile_nav_open.set(false)>
                    <Logo />
                    <span>{move || tr("app.title")}</span>
                </A>
                <button
                    type="button"
                    class="btn btn-icon sidebar-mobile-close"
                    aria-label=move || tr("common.close")
                    on:click=move |_| mobile_nav_open.set(false)
                >
                    <Icon kind="close" />
                </button>
            </div>

            <nav class="sidebar-nav" aria-label=move || tr("nav.label")>
                <ul class="nav-links" on:click=move |_| mobile_nav_open.set(false)>
                    <li>
                        <A href="/files">
                            <Icon kind="folder" />
                            <span>{move || tr("nav.files")}</span>
                        </A>
                    </li>
                    <li>
                        <A href="/images">
                            <Icon kind="image" />
                            <span>{move || tr("nav.images")}</span>
                        </A>
                    </li>
                    <li>
                        <A href="/music">
                            <Icon kind="audio" />
                            <span>{move || tr("nav.music")}</span>
                        </A>
                    </li>
                    <li>
                        <A href="/videos">
                            <Icon kind="video" />
                            <span>{move || tr("nav.videos")}</span>
                        </A>
                    </li>
                    <li class="nav-divider" aria-hidden="true"></li>
                    <li>
                        <A href="/shares">
                            <Icon kind="share" />
                            <span>{move || tr("nav.shares")}</span>
                        </A>
                    </li>
                    <li>
                        <A href="/recent">
                            <Icon kind="clock" />
                            <span>{move || tr("nav.recent")}</span>
                        </A>
                    </li>
                    <li>
                        <A href="/activity">
                            <Icon kind="activity" />
                            <span>{move || tr("nav.activity")}</span>
                        </A>
                    </li>
                    <li>
                        <A href="/favorites">
                            <Icon kind="star" />
                            <span>{move || tr("files.favorites_title")}</span>
                        </A>
                    </li>
                    <li>
                        <A href="/trash">
                            <Icon kind="trash" />
                            <span>{move || tr("files.trash_title")}</span>
                        </A>
                    </li>
                </ul>
            </nav>

            <div class="sidebar-footer">
                <A href="/settings#storage" attr:class="storage-card" on:click=move |_| mobile_nav_open.set(false)>
                    <div class="storage-card-header">
                        <Icon kind="storage" />
                        <span>{move || tr("settings.storage")}</span>
                    </div>
                    <div class="storage-card-meta">
                        {move || {
                            let used = storage.get().map(|s| s.used_bytes).unwrap_or(0);
                            let quota = session.get().and_then(|u| u.quota_bytes);
                            match quota {
                                Some(total) if total > 0 => tr_params(
                                    "settings.quota_used",
                                    &[("used", &format_size(used)), ("total", &format_size(total))],
                                ),
                                _ => tr_params("storage.used_only", &[("used", &format_size(used))]),
                            }
                        }}
                    </div>
                    // No quota on the account: show the used-only text
                    // with no bar at all — a fixed fill would imply a
                    // quota that does not exist.
                    <Show
                        when=move || session.get().and_then(|u| u.quota_bytes).is_some_and(|q| q > 0)
                        fallback=|| view! { <></> }
                    >
                        {move || {
                            let used = storage.get().map(|s| s.used_bytes).unwrap_or(0);
                            let total = session.get().and_then(|u| u.quota_bytes).unwrap_or(1).max(1);
                            let pct = ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
                            view! {
                                <div class="storage-bar-track" aria-hidden="true">
                                    <div class="storage-bar-fill" style=format!("width: {pct:.1}%")></div>
                                </div>
                            }
                        }}
                    </Show>
                </A>
            </div>
        </aside>
        }.into_any()}

        <Show when=move || mobile_nav_open.get() fallback=|| view! { <></> }>
            <div class="sidebar-backdrop" on:click=move |_| mobile_nav_open.set(false)></div>
        </Show>

        <header class="app-header" on:click=close_all>
            <nav class="nav" aria-label=move || tr("nav.label")>
                <button
                    type="button"
                    class="btn btn-icon mobile-menu-btn"
                    aria-label=move || tr("nav.label")
                    on:click=move |_| mobile_nav_open.set(true)
                >
                    <Icon kind="list" />
                </button>
                <SearchBox />
                <div class="header-spacer"></div>
                <div class="nav-end">
                    <button
                        type="button"
                        class="btn btn-icon header-circle-btn"
                        data-testid="header-help"
                        aria-label=move || tr("help.title")
                        on:click=move |ev| {
                            ev.stop_propagation();
                            menu_open.set(false);
                            notif_open.set(false);
                            help_open.set(true);
                        }
                    >
                        <Icon kind="help" />
                    </button>

                    <button
                        type="button"
                        class="btn btn-icon header-circle-btn"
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

                    <div class="notif-menu-wrap" on:click=move |ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <button
                            type="button"
                            class="btn btn-icon header-circle-btn notif-trigger"
                            data-testid="notifications-toggle"
                            aria-label=move || tr("notifications.title")
                            aria-haspopup="true"
                            aria-expanded=move || notif_open.get().to_string()
                            on:click=toggle_notif
                        >
                            <Icon kind="bell" />
                            <Show when=move || { unread_count.get() > 0 } fallback=|| view! { <></> }>
                                <span class="notif-dot" aria-hidden="true"></span>
                            </Show>
                        </button>
                        <Show when=move || notif_open.get() fallback=|| view! { <></> }>
                            {move || view! {
                            <div
                                class="notif-popover"
                                role="dialog"
                                aria-label=move || tr("notifications.title")
                                data-testid="notifications-popover"
                            >
                                <div class="notif-popover-header">
                                    <strong>{move || tr("notifications.title")}</strong>
                                    <Show when=move || { unread_count.get() > 0 } fallback=|| view! { <></> }>
                                        <button type="button" class="btn-link" on:click=mark_all_read>
                                            {move || tr("notifications.mark_all_read")}
                                        </button>
                                    </Show>
                                </div>
                                <Show when=move || notif_loading.get() fallback=|| view! { <></> }>
                                    <p class="hint notif-empty">{move || tr("common.loading")}</p>
                                </Show>
                                <Show
                                    when=move || !notif_loading.get() && notifications.get().is_empty()
                                    fallback=|| view! { <></> }
                                >
                                    <p class="hint notif-empty">{move || tr("notifications.empty")}</p>
                                </Show>
                                <ul class="notif-list">
                                    <For each=move || notifications.get() key=|item| item.id.clone() let:item>
                                        {move || {
                                            let click_item = item.clone();
                                            let is_unread = !item.is_read;
                                            let text = notification_text(&item);
                                            let date = format_short_date_ms(item.created_at);
                                            view! {
                                                <li class="notif-item" class:unread=is_unread>
                                                    <button
                                                        type="button"
                                                        class="notif-item-btn"
                                                        on:click=move |_| open_notification.run(click_item.clone())
                                                    >
                                                        <span class="notif-item-text">{text}</span>
                                                        <span class="notif-item-date">{date}</span>
                                                    </button>
                                                </li>
                                            }
                                        }}
                                    </For>
                                </ul>
                            </div>
                            }.into_any()}
                        </Show>
                    </div>

                    <div class="settings-menu-wrap" on:click=move |ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <Show
                            when=move || session.get().is_some()
                            fallback=|| view! {
                                <A href="/login" attr:class="btn">{move || tr("nav.login")}</A>
                            }
                        >
                            <button
                                type="button"
                                class="account-pill"
                                data-testid="settings-menu-toggle"
                                aria-label=move || tr("nav.settings_menu")
                                aria-haspopup="true"
                                aria-expanded=move || menu_open.get().to_string()
                                on:click=toggle_menu
                            >
                                <span class="account-avatar">
                                    {move || session.get().map(|u| initials_for(&u.email, u.display_name.as_deref())).unwrap_or_else(|| "?".to_string())}
                                </span>
                                <span class="session-email" dir="ltr">
                                    {move || session.get().map(|u| u.email).unwrap_or_default()}
                                </span>
                                <Icon kind="chevron-down" />
                            </button>
                        </Show>

                        <Show when=move || menu_open.get() fallback=|| view! { <></> }>
                            {move || view! {
                            <div
                                class="settings-menu account-menu"
                                role="menu"
                                data-testid="settings-menu"
                                on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                                    if ev.key() == "Escape" {
                                        menu_open.set(false);
                                    }
                                }
                            >
                                <div class="account-menu-identity">
                                    <span class="account-avatar account-avatar-lg">
                                        {move || session.get().map(|u| initials_for(&u.email, u.display_name.as_deref())).unwrap_or_else(|| "?".to_string())}
                                    </span>
                                    <div class="account-identity-text">
                                        <strong dir="ltr">
                                            {move || session.get().map(|u| u.email).unwrap_or_default()}
                                        </strong>
                                        <span>{move || tr("account.subtitle")}</span>
                                    </div>
                                </div>

                                <div class="settings-menu-section">
                                    <div class="settings-menu-heading-row">
                                        <Icon kind="language" />
                                        <span class="settings-menu-heading">{move || tr("settings.language")}</span>
                                    </div>
                                    <div class="locale-grid" role="group" aria-label=move || tr("settings.language")>
                                        <For
                                            each=move || available_locales().to_vec()
                                            key=|item| item.code()
                                            let:choice
                                        >
                                            <button
                                                type="button"
                                                class="locale-pill"
                                                class:locale-active=move || locale.get() == choice
                                                aria-pressed=move || (locale.get() == choice).to_string()
                                                data-testid=format!("settings-menu-language-{}", choice.code())
                                                on:click=move |_| {
                                                    set_locale(locale, choice);
                                                    persist_preferences(Some(choice), None);
                                                    menu_open.set(false);
                                                }
                                            >
                                                <Show when=move || locale.get() == choice fallback=|| view! { <></> }>
                                                    <Icon kind="check" />
                                                </Show>
                                                <span>{move || tr(&choice.label_key())}</span>
                                            </button>
                                        </For>
                                    </div>
                                </div>

                                <div class="settings-menu-section">
                                    <div class="settings-menu-heading-row">
                                        <Icon kind="sun" />
                                        <span class="settings-menu-heading">{move || tr("settings.theme")}</span>
                                    </div>
                                    <div class="appearance-cards" role="group" aria-label=move || tr("settings.theme")>
                                        <button
                                            type="button"
                                            class="appearance-card"
                                            class:active=move || theme.get() == Theme::Light
                                            aria-pressed=move || (theme.get() == Theme::Light).to_string()
                                            on:click=move |_| {
                                                set_theme(theme, Theme::Light);
                                                persist_preferences(None, Some(Theme::Light));
                                            }
                                        >
                                            <Show when=move || theme.get() == Theme::Light fallback=|| view! { <></> }>
                                                <span class="appearance-check" aria-hidden="true"><Icon kind="check" /></span>
                                            </Show>
                                            <Icon kind="sun" />
                                            <span>{move || tr("settings.theme_light")}</span>
                                        </button>
                                        <button
                                            type="button"
                                            class="appearance-card"
                                            class:active=move || theme.get() == Theme::Dark
                                            data-testid="settings-menu-theme"
                                            aria-pressed=move || (theme.get() == Theme::Dark).to_string()
                                            on:click=move |_| {
                                                set_theme(theme, Theme::Dark);
                                                persist_preferences(None, Some(Theme::Dark));
                                            }
                                        >
                                            <Show when=move || theme.get() == Theme::Dark fallback=|| view! { <></> }>
                                                <span class="appearance-check" aria-hidden="true"><Icon kind="check" /></span>
                                            </Show>
                                            <Icon kind="moon" />
                                            <span>{move || tr("settings.theme_dark")}</span>
                                        </button>
                                        <button
                                            type="button"
                                            class="appearance-card"
                                            class:active=move || theme.get() == Theme::System
                                            aria-pressed=move || (theme.get() == Theme::System).to_string()
                                            on:click=move |_| {
                                                set_theme(theme, Theme::System);
                                                persist_preferences(None, Some(Theme::System));
                                            }
                                        >
                                            <Show when=move || theme.get() == Theme::System fallback=|| view! { <></> }>
                                                <span class="appearance-check" aria-hidden="true"><Icon kind="check" /></span>
                                            </Show>
                                            <Icon kind="monitor" />
                                            <span>{move || tr("settings.theme_system")}</span>
                                        </button>
                                    </div>
                                </div>

                                <div class="settings-menu-section" on:click=move |_| menu_open.set(false)>
                                    <A href="/activity" attr:class="settings-menu-link">
                                        <Icon kind="activity" />
                                        <span>{move || tr("nav.activity")}</span>
                                    </A>
                                    <A href="/settings" attr:class="settings-menu-link">
                                        <Icon kind="gear" />
                                        <span>{move || tr("nav.settings")}</span>
                                    </A>
                                    <A href="/settings#storage" attr:class="settings-menu-link settings-menu-storage-link">
                                        <Icon kind="storage" />
                                        <span>{move || tr("settings.storage")}</span>
                                        <span class="menu-storage-summary">
                                            {move || format_size(storage.get().map(|s| s.used_bytes).unwrap_or(0))}
                                        </span>
                                        <Icon kind="chevron-right" />
                                    </A>
                                </div>

                                <Show when=move || session.get().is_some() fallback=|| view! { <></> }>
                                    <div class="settings-menu-section">
                                        <button
                                            type="button"
                                            class="btn btn-signout"
                                            data-testid="settings-menu-logout"
                                            on:click=do_logout
                                        >
                                            <Icon kind="logout" />
                                            <span>{move || tr("nav.logout")}</span>
                                        </button>
                                    </div>
                                </Show>
                            </div>
                            }.into_any()}
                        </Show>
                    </div>
                </div>
            </nav>
        </header>

        <Show when=move || help_open.get() fallback=|| view! { <></> }>
            {move || view! {
            <div class="dialog-overlay" on:click=move |_| help_open.set(false)>
                <div
                    class="dialog help-dialog"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || tr("help.title")
                    on:click=move |ev| ev.stop_propagation()
                    on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                        if ev.key() == "Escape" {
                            help_open.set(false);
                        }
                    }
                >
                    <div class="dialog-header-row">
                        <h2>{move || tr("help.title")}</h2>
                        <button type="button" class="btn btn-icon" aria-label=move || tr("common.close") on:click=move |_| help_open.set(false)>
                            <Icon kind="close" />
                        </button>
                    </div>
                    <dl class="shortcuts-list">
                        <div>
                            <dt><kbd>"Ctrl K"</kbd></dt>
                            <dd>{move || tr("help.shortcut_search")}</dd>
                        </div>
                        <div>
                            <dt><kbd>"← / →"</kbd></dt>
                            <dd>{move || tr("help.shortcut_lightbox")}</dd>
                        </div>
                        <div>
                            <dt><kbd>"Esc"</kbd></dt>
                            <dd>{move || tr("help.shortcut_escape")}</dd>
                        </div>
                    </dl>
                    <p class="hint">{move || tr("files.upload_hint")}</p>
                </div>
            </div>
            }.into_any()}
        </Show>
        </>
    }
    .into_any()
}
