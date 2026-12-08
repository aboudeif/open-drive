//! Activity page: the comprehensive log (doc 02 FR-L6).

use leptos::prelude::*;

use crate::components::activity::ActivityTimeline;
use crate::i18n::tr;

/// Dedicated Activity page with filters (FR-L6).
#[component]
pub fn ActivityPage() -> impl IntoView {
    view! {
        <section data-testid="activity-page">
            <h1>{move || tr("activity.title")}</h1>
            <ActivityTimeline file_id=None />
        </section>
    }
}
