//! Inline SVG icons for icon buttons (file actions, header quick
//! actions, player controls). One component, one path table: the
//! `kind` selects a 24×24 stroke icon rendered in `currentColor`, so
//! buttons keep their text label as an `aria-label` (NFR-C2, NFR-I1)
//! instead of visible text. No emoji are used as UI icons.

use leptos::prelude::*;

/// The SVG path data for one icon kind. Stroke icons, drawn on a
/// 24×24 grid; `fill` icons use a filled path instead (marked below).
fn icon_paths(kind: &str) -> (&'static str, bool) {
    match kind {
        "download" => ("M12 3v12m0 0l-4-4m4 4l4-4M4 21h16", false),
        "share" => (
            "M8.6 10.7l6.8-4M8.6 13.3l6.8 4M18 5a3 3 0 1 0 0-.01M6 12a3 3 0 1 0 0-.01M18 19a3 3 0 1 0 0-.01",
            false,
        ),
        "comments" => ("M4 5h16v11H9l-5 4V5z", false),
        "rename" => ("M4 20l1-4L16.5 4.5a2.1 2.1 0 0 1 3 3L8 19l-4 1z", false),
        "move" => (
            "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7zM12 11v6m0 0l-2-2m2 2l2-2",
            false,
        ),
        "versions" => ("M12 3a9 9 0 1 1-0.01 0M12 7v5l3 3", false),
        "delete" => (
            "M4 7h16M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2m3 0l-1 13a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1L6 7",
            false,
        ),
        "restore" => ("M3 12a9 9 0 1 0 3-6.7M3 4v5h5M12 8v4l3 3", false),
        "play" => ("M8 5v14l11-7z", true),
        "folder" => (
            "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z",
            true,
        ),
        "file" => (
            "M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8l-6-6zM14 2v6h6",
            false,
        ),
        "image" => (
            "M3 5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5zM9 10a1.5 1.5 0 1 0 0-.01M3 17l5-5 4 4 3-3 6 6",
            false,
        ),
        "audio" => (
            "M9 18V5l10-2v13M7 18a2 2 0 1 0 0-.01M17 16a2 2 0 1 0 0-.01",
            false,
        ),
        "video" => (
            "M3 6a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6zM10 9.5v5l4.5-2.5z",
            true,
        ),
        "gear" => (
            "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM12 2v3m0 14v3M2 12h3m14 0h3M4.9 4.9l2.1 2.1m10 10l2.1 2.1m0-14.2l-2.1 2.1m-10 10l-2.1 2.1",
            false,
        ),
        "moon" => ("M20 13A8 8 0 1 1 11 4a6.5 6.5 0 0 0 9 9z", false),
        "sun" => (
            "M12 17a5 5 0 1 0 0-10 5 5 0 0 0 0 10zM12 2v2m0 16v2M2 12h2m16 0h2M4.9 4.9l1.4 1.4m11.4 11.4l1.4 1.4m0-14.2l-1.4 1.4M6.3 17.7l-1.4 1.4",
            false,
        ),
        "language" => (
            "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM3 12h18M12 3c3 3.5 3 14 0 18M12 3c-3 3.5-3 14 0 18",
            false,
        ),
        "search" => ("M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM20 20l-3.5-3.5", false),
        "chevron-down" => ("M6 9l6 6 6-6", false),
        "chevron-up" => ("M6 15l6-6 6 6", false),
        "close" => ("M6 6l12 12M18 6L6 18", false),
        "trash" => (
            "M4 7h16M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2m3 0l-1 13a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1L6 7",
            false,
        ),
        "activity" => ("M3 12h4l2.5-6 4 12 2.5-6H21", false),
        "storage" => (
            "M4 6a8 3 0 0 1 16 0v12a8 3 0 0 1-16 0V6zm0 6a8 3 0 0 0 16 0",
            false,
        ),
        "upload" => ("M12 16V4m0 0L7.5 8.5M12 4l4.5 4.5M5 14v5h14v-5", false),
        "star" => (
            "M12 3.5l2.6 5.3 5.9.9-4.3 4.2 1 5.9-5.2-2.8-5.2 2.8 1-5.9-4.3-4.2 5.9-.9L12 3.5z",
            false,
        ),
        "star-filled" => (
            "M12 3.5l2.6 5.3 5.9.9-4.3 4.2 1 5.9-5.2-2.8-5.2 2.8 1-5.9-4.3-4.2 5.9-.9L12 3.5z",
            true,
        ),
        // Review-fix round item 7: the Music panel marks favorites
        // with a heart, not a star (reference 07-music.png).
        "heart" => (
            "M20.84 4.61a5.5 5.5 0 0 0-7.78 0L12 5.67l-1.06-1.06a5.5 5.5 0 0 0-7.78 7.78l1.06 1.06L12 21.23l7.78-7.78 1.06-1.06a5.5 5.5 0 0 0 0-7.78z",
            false,
        ),
        "heart-filled" => (
            "M20.84 4.61a5.5 5.5 0 0 0-7.78 0L12 5.67l-1.06-1.06a5.5 5.5 0 0 0-7.78 7.78l1.06 1.06L12 21.23l7.78-7.78 1.06-1.06a5.5 5.5 0 0 0 0-7.78z",
            true,
        ),
        // Review-fix round item 10: the Dashboard row in the account
        // menu (bar-chart mark).
        "dashboard" => ("M4 20V10M10 20V4M16 20v-7M2 20h20", false),
        "grid" => (
            "M4 4h6v6H4V4zm10 0h6v6h-6V4zM4 14h6v6H4v-6zm10 0h6v6h-6v-6z",
            false,
        ),
        "list" => ("M9 6h11M9 12h11M9 18h11M4 6h.01M4 12h.01M4 18h.01", false),
        "more-vertical" => (
            "M12 5.5a1 1 0 1 0 0 .01M12 12a1 1 0 1 0 0 .01M12 18.5a1 1 0 1 0 0 .01",
            false,
        ),
        "bell" => (
            "M18 8A6 6 0 0 0 6 8c0 7-3 9-3 9h18s-3-2-3-9M13.73 21a2 2 0 0 1-3.46 0",
            false,
        ),
        "help" => (
            "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM9.1 9a3 3 0 0 1 5.8 1c0 2-3 3-3 3M12 17h.01",
            false,
        ),
        "home" => (
            "M3 10.5L12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1v-9.5z",
            false,
        ),
        "chevron-right" => ("M9 6l6 6-6 6", false),
        "chevron-left" => ("M15 6l-6 6 6 6", false),
        "pause" => ("M8 5h3v14H8zM13 5h3v14h-3z", true),
        "skip-back" => ("M19 5l-9 7 9 7V5zM5 5h2v14H5z", true),
        "skip-forward" => ("M5 5l9 7-9 7V5zM17 5h2v14h-2z", true),
        "shuffle" => ("M16 3h5v5M4 20L21 3M21 16v5h-5M15 15l6 6M4 4l5 5", false),
        "repeat" => (
            "M17 1l4 4-4 4M3 11V9a4 4 0 0 1 4-4h14M7 23l-4-4 4-4M21 13v2a4 4 0 0 1-4 4H3",
            false,
        ),
        "volume" => (
            "M11 5L6 9H2v6h4l5 4V5zM15.5 8.5a5 5 0 0 1 0 7M18.5 5.5a9 9 0 0 1 0 13",
            false,
        ),
        "volume-mute" => ("M11 5L6 9H2v6h4l5 4V5zM22 9l-6 6M16 9l6 6", false),
        // Review-fix round item 5: gear for the custom player's
        // settings (playback speed) menu.
        "settings" => (
            "M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1zM12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z",
            false,
        ),
        "refresh" => ("M21 12a9 9 0 1 1-2.64-6.36M21 4v5h-5", false),
        "zoom-in" => (
            "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM20 20l-3.5-3.5M11 8v6M8 11h6",
            false,
        ),
        "maximize" => ("M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7", false),
        "monitor" => ("M3 4h18v12H3V4zm5 16h8m-4-4v4", false),
        "check" => ("M5 12l5 5L20 7", false),
        // Review-fix round item 7: Genres chip icon.
        "tag" => (
            "M20.59 13.41l-7.17 7.17a2 2 0 0 1-2.83 0L2 12V2h10l8.59 8.59a2 2 0 0 1 0 2.82zM7 7h.01",
            false,
        ),
        "filter" => ("M3 5h18l-7 8v6l-4-2v-4L3 5z", false),
        "calendar" => (
            "M4 5h16a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1zM16 3v4M8 3v4M3 10h18",
            false,
        ),
        "user" => (
            "M20 21v-2a4 4 0 0 0-4-4H8a4 4 0 0 0-4 4v2M12 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8z",
            false,
        ),
        "shield" => ("M12 2l8 4v6c0 5-3.4 9.4-8 10-4.6-.6-8-5-8-10V6l8-4z", false),
        "key" => (
            "M21 2l-2 2m-7.6 7.6a5.5 5.5 0 1 1-7.8 7.8 5.5 5.5 0 0 1 7.8-7.8zm0 0L15.5 7.5m0 0l3 3L22 7l-3-3m-3.5 3.5L19 4",
            false,
        ),
        "clock" => (
            "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM12 6v6l4 2",
            false,
        ),
        "info" => (
            "M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM12 16v-4M12 8h.01",
            false,
        ),
        "external-link" => (
            "M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6M15 3h6v6M10 14L21 3",
            false,
        ),
        "sliders" => (
            "M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6",
            false,
        ),
        "plus" => ("M12 5v14M5 12h14", false),
        "logout" => (
            "M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4M16 17l5-5-5-5M21 12H9",
            false,
        ),
        "folder-plus" => (
            "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7zM12 11v6M9 14h6",
            false,
        ),
        _ => ("M12 5v14M5 12h14", false),
    }
}

/// One inline SVG icon, decorative (`aria-hidden`): the owning button
/// carries the accessible name.
#[component]
pub fn Icon(kind: &'static str) -> impl IntoView {
    let (paths, filled) = icon_paths(kind);
    view! {
        <svg
            viewBox="0 0 24 24"
            width="20"
            height="20"
            aria-hidden="true"
            fill=if filled { "currentColor" } else { "none" }
            stroke=if filled { "none" } else { "currentColor" }
            stroke-width="2"
            stroke-linecap="round"
            stroke-linejoin="round"
        >
            <path d=paths />
        </svg>
    }
}

/// Brand mark (QB-1): a yellow cloud OUTLINE — stroke only, no tile,
/// no fill — matching the v2 mockups exactly. The same geometry as
/// `assets/favicon.svg`, inlined so the header brand matches the
/// favicon. No text inside the SVG (NFR-C2): the brand name next to
/// it comes from the locale file. The `#FFB900` stroke reads on both
/// the light and the dark header.
#[component]
pub fn Logo() -> impl IntoView {
    view! {
        <svg
            class="brand-logo"
            viewBox="0 0 48 48"
            width="28"
            height="28"
            aria-hidden="true"
        >
            <path
                d="M36 20h-2.52A16 16 0 1 0 18 40h18a10 10 0 0 0 0-20z"
                fill="none"
                stroke="#FFB900"
                stroke-width="3"
                stroke-linejoin="round"
            />
        </svg>
    }
}
