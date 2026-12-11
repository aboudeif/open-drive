//! Open Drive web UI — Leptos 0.8 CSR single-page app (Stream 7).
//!
//! Routes (doc 03 §5, D4 = Leptos):
//! `/` and `/files` file browser, `/trash`, `/images`, `/music`,
//! `/videos`, `/activity`, `/settings`, `/login`, `/register`,
//! `/s/{token}` share preview. Search is a box embedded on every
//! files page, not a route. The authenticated shell fetches the
//! session once (`GET /api/v1/auth/session` + `GET /api/v1/me`) and
//! redirects anonymous users to `/login`; share preview and auth
//! pages render without the shell.

mod api;
mod click_outside;
mod components;
mod constants;
mod dom;
mod format;
mod i18n;
mod pages;
mod theme;
mod tus;
mod upload_manager;

use leptos::prelude::*;
use leptos_router::components::{Outlet, ParentRoute, Route, Router, Routes};
use leptos_router::hooks::use_navigate;
use leptos_router::path;
use wasm_bindgen_futures::spawn_local;

use crate::api::{apply_server_preferences, load_session, provide_session};
use crate::components::music_player::provide_audio_player;
use crate::components::nav::{Nav, provide_storage_refresh};
use crate::components::search::provide_current_folder;
use crate::components::upload_zone::{UploadsPanel, provide_uploads};
use crate::i18n::{provide_locale, tr, use_locale};
use crate::theme::{provide_theme, use_theme};
use pages::activity_page::ActivityPage;
use pages::auth::{LoginPage, RegisterPage};
use pages::dashboard::DashboardPage;
use pages::files::{
    DocumentsPage, FavoritesPage, FilesPage, FolderPage, RecentPage, SharedPage, TrashPage,
};
use pages::images::ImagesPage;
use pages::music::MusicPage;
use pages::settings::SettingsPage;
use pages::share_preview::SharePreviewPage;
use pages::shares_page::SharesPage;
use pages::videos::VideosPage;

/// Authenticated shell: nav + outlet. Anonymous users are sent to
/// `/login` (the session check is `load_session` — session
/// introspection, then the typed profile from `/me`; a 401 means
/// anonymous — the UI never invents auth state). The typed profile
/// also carries the server locale/theme, which overwrite the
/// localStorage fallback here (STARTUP-LOAD, decision D-05).
#[component]
fn Shell() -> impl IntoView {
    let session = crate::api::use_session();
    let locale = use_locale();
    let theme = use_theme();
    let navigate = use_navigate();
    spawn_local(async move {
        match load_session().await {
            Ok(user) => {
                apply_server_preferences(locale, theme, &user);
                session.set(Some(user));
            }
            Err(err) if err.code == "unauthorized" => {
                navigate("/login", Default::default());
            }
            Err(_) => {}
        }
    });
    view! {
        <div class="app-shell">
            <Nav />
            <main class="page">
                <Outlet />
            </main>
            <UploadsPanel />
        </div>
    }
}

/// Not-found page.
#[component]
fn NotFoundPage() -> impl IntoView {
    view! {
        <main class="page" data-testid="not-found-page">
            <h1>{move || tr("not_found.title")}</h1>
            <p>{move || tr("not_found.body")}</p>
            <a class="btn" href="/files">{move || tr("not_found.home")}</a>
        </main>
    }
}

#[component]
fn App() -> impl IntoView {
    provide_locale();
    provide_theme();
    provide_session();
    provide_current_folder();
    provide_storage_refresh();
    provide_uploads();
    provide_audio_player();
    view! {
        <Router>
            <Routes fallback=|| view! { <NotFoundPage /> }>
                <ParentRoute path=path!("/") view=Shell>
                    <Route path=path!("") view=FilesPage />
                    <Route path=path!("files") view=FilesPage />
                    <Route path=path!("folders/:id") view=FolderPage />
                    <Route path=path!("recent") view=RecentPage />
                    <Route path=path!("shared-with-me") view=SharedPage />
                    <Route path=path!("documents") view=DocumentsPage />
                    <Route path=path!("shares") view=SharesPage />
                    <Route path=path!("trash") view=TrashPage />
                    <Route path=path!("favorites") view=FavoritesPage />
                    <Route path=path!("images") view=ImagesPage />
                    <Route path=path!("music") view=MusicPage />
                    <Route path=path!("videos") view=VideosPage />
                    <Route path=path!("activity") view=ActivityPage />
                    <Route path=path!("dashboard") view=DashboardPage />
                    <Route path=path!("settings") view=SettingsPage />
                </ParentRoute>
                <Route path=path!("login") view=LoginPage />
                <Route path=path!("register") view=RegisterPage />
                <Route path=path!("s/:token") view=SharePreviewPage />
            </Routes>
        </Router>
    }
}

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(|| view! { <App /> });
}
