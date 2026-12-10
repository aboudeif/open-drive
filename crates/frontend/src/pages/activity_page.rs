//! Activity page (`activity.png`).

use leptos::prelude::*;

use crate::api::use_session;
use crate::components::activity::ActivityTimeline;
use crate::components::icons::Icon;
use crate::i18n::tr;

/// Dedicated Activity page with filters and export (admins).
#[component]
pub fn ActivityPage() -> impl IntoView {
    let session = use_session();
    let is_admin = move || {
        session
            .get()
            .is_some_and(|user| user.role.eq_ignore_ascii_case("admin"))
    };

    view! {
        <section class="activity-page" data-testid="activity-page">
            <div class="page-header-row">
                <div class="page-header-title">
                    <span class="page-title-icon" aria-hidden="true">
                        <Icon kind="activity" />
                    </span>
                    <div>
                        <h1>{move || tr("activity.title")}</h1>
                        <p class="page-subtitle">{move || tr("activity.subtitle")}</p>
                    </div>
                </div>
                <Show when=is_admin fallback=|| view! { <></> }>
                    <div class="page-header-actions">
                        <a class="btn" href="/api/v1/activity/export?format=csv" download>
                            <Icon kind="download" />
                            <span>"CSV"</span>
                        </a>
                        <a class="btn" href="/api/v1/activity/export?format=json" download>
                            <Icon kind="download" />
                            <span>"JSON"</span>
                        </a>
                    </div>
                </Show>
            </div>
            <ActivityTimeline file_id=None />
        </section>
    }
}
