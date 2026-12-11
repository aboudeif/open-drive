//! Comments panel: one-level threads, replies, @mentions input,
//! resolve/reopen, edit, delete tombstone, unread markers
//! (doc 02 FR-M1–M6).
//!
//! Resolve/reopen is an action on a reply, never a direct PATCH of the
//! `resolved` field (FR-M3). Edit is author-only and sets `edited_at`
//! (FR-M4). Delete is a soft delete rendering as a tombstone; replies
//! stay visible under it (FR-M4). @mentions are plain text in the MVP
//! input; the server parses them at write time (FR-M2).

use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::api::{
    ApiError, Comment, delete_comment, edit_comment, list_comments, post_comment, post_reply,
    use_session,
};
use crate::constants::COMMENT_MAX_CHARS;
use crate::format::format_datetime_ms;
use crate::i18n::tr;

/// Comments panel for one file.
#[component]
pub fn CommentsPanel(file_id: String) -> impl IntoView {
    let session = use_session();
    let comments: RwSignal<Vec<Comment>> = RwSignal::new(Vec::new());
    let new_body: RwSignal<String> = RwSignal::new(String::new());
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let file_id_for_load = file_id.clone();

    // `Callback` (Copy, `Send + Sync`) so the initial call, the submit
    // handler and every thread's `on_changed` can each own a handle to
    // the same loader, and the loader converts into the `Callback<()>`
    // `on_changed` prop with no `Rc` in the view's children closure.
    let load: Callback<()> = Callback::new(move |_| {
        let file_id = file_id_for_load.clone();
        spawn_local(async move {
            match list_comments(&file_id).await {
                Ok(response) => {
                    // B1b: listing advances the read marker
                    // (forward-only), so opening the Comments tab is
                    // already marking read — no explicit mark-read
                    // call here. Unread state comes from each
                    // comment's server `is_unread` flag (see
                    // CommentRow), not from the pre-read marker.
                    comments.set(response.comments);
                }
                Err(err) => error.set(Some(err)),
            }
        });
    });
    load.run(());

    // `Callback` for the same reason as `load` above: the submit
    // button sits inside the panel view, whose children closure must
    // stay `Fn`, so the handler owns a `Copy` handle, not the closure.
    // The submit closure gets its own clone so the component-scope
    // `file_id` stays available for the view below.
    let file_id_for_submit = file_id.clone();
    let submit = Callback::new(move |_| {
        let body = new_body.get();
        if body.trim().is_empty() || body.chars().count() > COMMENT_MAX_CHARS {
            error.set(Some(ApiError {
                status: 0,
                code: "validation_failed".to_string(),
                request_id: None,
            }));
            return;
        }
        let file_id = file_id_for_submit.clone();
        spawn_local(async move {
            match post_comment(&file_id, &body).await {
                Ok(_) => {
                    new_body.set(String::new());
                    error.set(None);
                    load.run(());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    });

    let remaining = move || COMMENT_MAX_CHARS.saturating_sub(new_body.get().chars().count());
    let my_id = move || session.get().map(|user| user.id);
    // The thread list sits inside a `<Show>` whose children closure
    // must stay `Fn`: passing the plain `String` prop into the `<For>`
    // children would move it out of that closure on first call. A
    // `RwSignal` handle is `Copy`, so the children copy the handle
    // and read the id per thread instead.
    let file_id_for_list = RwSignal::new(file_id.clone());

    view! {
        <section class="comments" aria-label=move || tr("comments.title") data-testid="comments-panel">
            <h2>{move || tr("comments.title")}</h2>
            <Show
                when=move || !comments.get().is_empty()
                fallback=|| view! { <p>{move || tr("comments.empty")}</p> }
            >
                <ul class="comment-threads">
                    <For
                        each={move || comments.get().into_iter().filter(|comment| comment.parent_comment_id.is_none()).collect::<Vec<Comment>>()}
                        key=|comment| comment.id.clone()
                        let:thread
                    >
                        <CommentThread
                            thread=thread
                            comments=comments
                            my_id=my_id()
                            file_id=file_id_for_list.get_untracked()
                            on_changed=load
                        />
                    </For>
                </ul>
            </Show>
            <div class="comment-form">
                <label class="form-field">
                    <span>{move || tr("comments.add")}</span>
                    <textarea
                        data-testid="comment-input"
                        maxlength=COMMENT_MAX_CHARS.to_string()
                        prop:value=move || new_body.get()
                        on:input=move |ev| new_body.set(event_target_value(&ev))
                    />
                </label>
                <p class="hint">
                    {move || tr("comments.mention_hint")} " · " {remaining()} " / " {COMMENT_MAX_CHARS}
                </p>
                <button type="button" class="btn btn-primary" data-testid="comment-submit" on:click=move |_| submit.run(())>
                    {move || tr("comments.send")}
                </button>
            </div>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
        </section>
    }
}

/// One top-level thread with its replies.
#[component]
fn CommentThread(
    thread: Comment,
    comments: RwSignal<Vec<Comment>>,
    my_id: Option<String>,
    file_id: String,
    #[prop(into)] on_changed: Callback<()>,
) -> impl IntoView {
    let reply_body: RwSignal<String> = RwSignal::new(String::new());
    let replying: RwSignal<bool> = RwSignal::new(false);
    // Each handler gets its own clone of the ids, so no handler moves
    // the value another handler (or the view) still needs.
    let thread_id_for_reply = thread.id.clone();
    let file_id_for_reply = file_id.clone();
    let thread_id_for_resolve = thread.id.clone();
    let file_id_for_resolve = file_id.clone();
    let thread_for_replies = thread.clone();
    // The thread's `resolved` flag must be read from the shared
    // `comments` signal on every render, not snapshotted from the
    // `thread` prop: `<For>` reuses this component for a thread id
    // across reloads, so a snapshot taken at creation never reflects
    // a later resolve/reopen (the reopen button never appeared and
    // the reply toggle never disappeared).
    let is_resolved_initial = thread.resolved;
    let thread_id_for_resolved = RwSignal::new(thread.id.clone());
    let is_resolved = move || {
        let id = thread_id_for_resolved.get();
        comments
            .get()
            .into_iter()
            .find(|comment| comment.id == id)
            .map(|comment| comment.resolved)
            .unwrap_or(is_resolved_initial)
    };
    let thread_for_view = thread.clone();

    // `Callback` (Copy, `Send + Sync`) for the same reason as the
    // resolve action below: the reply button sits inside a `Show`,
    // whose children closure must stay `Fn`.
    let submit_reply = Callback::new(move |_| {
        let body = reply_body.get();
        if body.trim().is_empty() || body.chars().count() > COMMENT_MAX_CHARS {
            return;
        }
        let file_id = file_id_for_reply.clone();
        let thread_id = thread_id_for_reply.clone();
        let on_changed = on_changed;
        spawn_local(async move {
            if post_reply(&file_id, &thread_id, Some(&body), None)
                .await
                .is_ok()
            {
                reply_body.set(String::new());
                replying.set(false);
                on_changed.run(());
            }
        });
    });

    // One `Callback` for both actions (`Callback` is `Copy`, so each
    // button handler owns its own handle). The previous `Rc` closure
    // made the thread view's children closure neither `Fn` (each
    // handler moved the `Rc` out of it) nor `Send`/`Sync` (`Rc` is
    // neither), which Leptos 0.8 requires of component children.
    let resolve_action: Callback<&'static str> = Callback::new(move |action: &'static str| {
        let file_id = file_id_for_resolve.clone();
        let thread_id = thread_id_for_resolve.clone();
        let on_changed = on_changed;
        spawn_local(async move {
            if post_reply(&file_id, &thread_id, None, Some(action))
                .await
                .is_ok()
            {
                on_changed.run(());
            }
        });
    });
    let reopen_action = resolve_action;

    let replies = move || {
        comments
            .get()
            .into_iter()
            .filter(|comment| {
                comment.parent_comment_id.as_deref() == Some(thread_for_replies.id.as_str())
            })
            .collect::<Vec<Comment>>()
    };
    view! {
        <li class="comment-thread" class:resolved=move || is_resolved() data-testid="comment-thread">
            <CommentRow
                comment=thread_for_view
                comments=comments
                my_id=my_id.clone()
                file_id=file_id.clone()
                on_changed=on_changed
            />
            <ul class="comment-replies">
                <For each=replies key=|reply| reply.id.clone() let:reply>
                    <li>
                        <CommentRow
                            comment=reply
                            comments=comments
                            my_id=my_id.clone()
                            file_id=file_id.clone()
                            on_changed=on_changed
                        />
                    </li>
                </For>
            </ul>
            <Show when=move || !is_resolved() fallback=|| view! { <p class="hint">{move || tr("comments.resolved")}</p> }>
                <div class="comment-actions">
                    <button
                        type="button"
                        class="btn"
                        data-testid="comment-reply-toggle"
                        on:click=move |_| replying.set(true)
                    >{move || tr("comments.reply")}</button>
                    <button
                        type="button"
                        class="btn"
                        data-testid="comment-resolve"
                        on:click=move |_| resolve_action.run("resolve")
                    >{move || tr("comments.resolve")}</button>
                </div>
            </Show>
            <Show when=move || is_resolved() fallback=|| view! { <></> }>
                <div class="comment-actions">
                    <button
                        type="button"
                        class="btn"
                        data-testid="comment-reopen"
                        on:click=move |_| reopen_action.run("reopen")
                    >{move || tr("comments.reopen")}</button>
                </div>
            </Show>
            <Show when=move || replying.get() fallback=|| view! { <></> }>
                <div class="comment-form">
                    <label class="form-field">
                        <span>{move || tr("comments.reply")}</span>
                        <textarea
                            data-testid="comment-reply-input"
                            maxlength=COMMENT_MAX_CHARS.to_string()
                            prop:value=move || reply_body.get()
                            on:input=move |ev| reply_body.set(event_target_value(&ev))
                        />
                    </label>
                    <button type="button" class="btn btn-primary" data-testid="comment-reply-submit" on:click=move |_| submit_reply.run(())>
                        {move || tr("comments.send")}
                    </button>
                    <button type="button" class="btn" on:click=move |_| replying.set(false)>
                        {move || tr("common.cancel")}
                    </button>
                </div>
            </Show>
        </li>
    }
}

/// One comment row: body or tombstone, edit/delete for the author,
/// unread marker from the server `is_unread` flag (FR-M5).
/// B1b: `is_unread` is true for the caller's own just-posted comment
/// until the next listing, so the badge is suppressed on the
/// author's own comments.
#[component]
fn CommentRow(
    comment: Comment,
    comments: RwSignal<Vec<Comment>>,
    my_id: Option<String>,
    file_id: String,
    #[prop(into)] on_changed: Callback<()>,
) -> impl IntoView {
    let editing: RwSignal<bool> = RwSignal::new(false);
    let edit_body: RwSignal<String> = RwSignal::new(comment.body.clone().unwrap_or_default());
    let error: RwSignal<Option<ApiError>> = RwSignal::new(None);
    let is_author = my_id.as_deref() == Some(comment.author_id.as_str());
    // The row's display state (body, deleted flag, edited flag) must
    // be read from the shared `comments` signal on every render, not
    // snapshotted from the `comment` prop: `<For>` reuses this row for
    // a comment id across reloads, so a snapshot taken at creation
    // never reflects a later edit or delete.
    let is_deleted_initial = comment.deleted;
    let was_edited_initial = comment.edited_at.is_some();
    let body_initial = RwSignal::new(comment.body.clone().unwrap_or_default());
    let comment_id_for_current = RwSignal::new(comment.id.clone());
    let current_body = move || {
        let id = comment_id_for_current.get();
        comments
            .get()
            .into_iter()
            .find(|item| item.id == id)
            .and_then(|item| item.body)
            .unwrap_or_else(|| body_initial.get())
    };
    let current_deleted = move || {
        let id = comment_id_for_current.get();
        comments
            .get()
            .into_iter()
            .find(|item| item.id == id)
            .map(|item| item.deleted)
            .unwrap_or(is_deleted_initial)
    };
    let current_edited = move || {
        let id = comment_id_for_current.get();
        comments
            .get()
            .into_iter()
            .find(|item| item.id == id)
            .map(|item| item.edited_at.is_some())
            .unwrap_or(was_edited_initial)
    };
    // Live reads from the shared `comments` signal (same pattern as
    // body/deleted/edited above): the row re-renders from the latest
    // listing, so unread/author/avatar never go stale.
    let is_unread = move || {
        let id = comment_id_for_current.get();
        let flagged = comments
            .get()
            .into_iter()
            .find(|item| item.id == id)
            .map(|item| item.is_unread)
            .unwrap_or(comment.is_unread);
        // B1b: suppress the badge on the author's own comments.
        flagged && !is_author
    };
    let author_name = move || {
        let id = comment_id_for_current.get();
        comments
            .get()
            .into_iter()
            .find(|item| item.id == id)
            .and_then(|item| item.author_label.clone())
            .unwrap_or_else(|| tr("comments.unknown_user"))
    };
    let avatar_broken: RwSignal<bool> = RwSignal::new(false);
    let avatar_url = move || {
        let id = comment_id_for_current.get();
        comments
            .get()
            .into_iter()
            .find(|item| item.id == id)
            .and_then(|item| item.author_avatar_url.clone())
    };
    // Precomputed display values: the view's `move` closures each take
    // their own copy, so none of them moves the `comment` itself.
    // The timestamp uses the locale date formatting — never raw ISO.
    let created_at = format_datetime_ms(comment.created_at);
    let comment_id_for_edit = comment.id.clone();
    let comment_id_for_delete = comment.id.clone();
    let file_id_for_edit = file_id.clone();
    let file_id_for_delete = file_id.clone();

    // `Callback` (Copy, `Send + Sync`) for the same reason as `load`
    // above: the save button sits inside a `Show` fallback, whose
    // children closure must stay `Fn`, so the handler owns a `Copy`
    // handle, not the closure itself.
    let save_edit = Callback::new(move |_| {
        let body = edit_body.get();
        if body.trim().is_empty() || body.chars().count() > COMMENT_MAX_CHARS {
            return;
        }
        let file_id = file_id_for_edit.clone();
        let comment_id = comment_id_for_edit.clone();
        let on_changed = on_changed;
        spawn_local(async move {
            match edit_comment(&file_id, &comment_id, &body).await {
                Ok(_) => {
                    editing.set(false);
                    on_changed.run(());
                }
                Err(err) => error.set(Some(err)),
            }
        });
    });
    let delete = Callback::new(move |_| {
        let file_id = file_id_for_delete.clone();
        let comment_id = comment_id_for_delete.clone();
        let on_changed = on_changed;
        spawn_local(async move {
            if delete_comment(&file_id, &comment_id).await.is_ok() {
                on_changed.run(());
            }
        });
    });

    view! {
        <div class="comment" class:unread=is_unread data-testid="comment">
            <p class="comment-meta">
                <Show when=move || avatar_url().is_some() && !avatar_broken.get() fallback=|| view! { <></> }>
                    <img
                        class="comment-avatar"
                        src=move || avatar_url().unwrap_or_default()
                        alt=""
                        on:error=move |_| avatar_broken.set(true)
                    />
                </Show>
                <span>{author_name}</span>
                <span>{created_at}</span>
                <Show when=move || current_edited() fallback=|| view! { <></> }>
                    <span>{move || tr("comments.edited")}</span>
                </Show>
                <Show when=is_unread fallback=|| view! { <></> }>
                    <span class="badge">{move || tr("comments.unread")}</span>
                </Show>
            </p>
            <Show
                when=move || current_deleted()
                fallback=move || view! {
                    <Show
                        when=move || editing.get()
                        fallback=move || view! { <p class="comment-body">{current_body}</p> }
                    >
                        // The current body stays visible above the edit
                        // form: without it the row's text disappears
                        // while editing (a textarea's value is not text
                        // content), so the row can no longer be found
                        // by its text.
                        <p class="comment-body">{current_body}</p>
                        <label class="form-field">
                                <span>{move || tr("comments.edit")}</span>
                                <textarea
                                    data-testid="comment-edit-input"
                                    maxlength=COMMENT_MAX_CHARS.to_string()
                                    prop:value=move || edit_body.get()
                                    on:input=move |ev| edit_body.set(event_target_value(&ev))
                                />
                            </label>
                            <button type="button" class="btn btn-primary" data-testid="comment-edit-save" on:click=move |_| save_edit.run(())>
                                {move || tr("common.save")}
                            </button>
                            <button type="button" class="btn" on:click=move |_| editing.set(false)>
                                {move || tr("common.cancel")}
                            </button>
                        </Show>
                    }
                >
                <p class="comment-deleted" data-testid="comment-deleted">{move || tr("comments.deleted")}</p>
            </Show>
            <Show when=move || is_author && !current_deleted() fallback=|| view! { <></> }>
                <div class="comment-actions">
                    <button type="button" class="btn" data-testid="comment-edit" on:click=move |_| { edit_body.set(current_body()); editing.set(true); }>
                        {move || tr("comments.edit")}
                    </button>
                    <button type="button" class="btn btn-danger" data-testid="comment-delete" on:click=move |_| delete.run(())>
                        {move || tr("comments.delete")}
                    </button>
                </div>
            </Show>
            <Show when=move || error.get().is_some() fallback=|| view! { <></> }>
                <p class="error" role="alert">
                    {move || error.get().map(|err| err.message()).unwrap_or_default()}
                </p>
            </Show>
        </div>
    }
}
