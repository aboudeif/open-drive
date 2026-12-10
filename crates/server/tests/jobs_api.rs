//! Phase 2 item 2.7 integration tests: job backoff, dead-letter
//! handling, and the job-status endpoints.
//!
//! Every test runs the real router over a real SQLite database with
//! the full migration set (including 0025), and drives the real
//! `JobQueue` — no HTTP stub, no in-memory fake. The worker loop
//! itself runs forever, so the tests drive its steps directly
//! (`claim_next` / `fail` / `complete`) instead of calling
//! `run_worker`.

mod stream4_common;

use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use axum::http::StatusCode;
use open_drive_core::config::MILLIS_PER_SECOND;
use open_drive_core::db::now_epoch_ms;
use open_drive_core::error::{AppError, AppResult};
use open_drive_core::jobs::{Job, JobHandler, JobKind, JobQueue};
use stream4_common::{Stream4App, call, seed_fixture, stream4_app};

const OWNER: (&str, bool) = ("user-owner", false);
const OTHER: (&str, bool) = ("user-other", false);

/// One `jobs` row, as the queue tests need it.
#[derive(Debug, sqlx::FromRow)]
struct JobStateRow {
    status: String,
    attempts: i64,
    max_attempts: i64,
    next_retry_at: Option<i64>,
    last_error: Option<String>,
    owner_id: Option<String>,
}

async fn job_state(app: &Stream4App, job_id: &str) -> JobStateRow {
    sqlx::query_as(
        "SELECT status, attempts, max_attempts, next_retry_at, last_error, owner_id \
         FROM jobs WHERE id = ?",
    )
    .bind(job_id)
    .fetch_one(app.db.pool())
    .await
    .expect("read job row")
}

/// Move a job's scheduled retry into the past, so the worker may
/// claim it again immediately (the test equivalent of waiting out
/// the backoff).
async fn make_due(app: &Stream4App, job_id: &str) {
    sqlx::query("UPDATE jobs SET next_retry_at = ? WHERE id = ?")
        .bind(now_epoch_ms() - MILLIS_PER_SECOND)
        .bind(job_id)
        .execute(app.db.pool())
        .await
        .expect("advance retry time");
}

/// Drive one job to `dead` with `fail_count` failures, advancing the
/// retry time between attempts so each claim succeeds.
async fn drive_to_dead(app: &Stream4App, queue: &JobQueue, job_id: &str, fail_count: u32) {
    for _ in 0..fail_count {
        let job = queue
            .claim_next()
            .await
            .expect("claim")
            .expect("a due job must be claimable");
        assert_eq!(job.id, job_id);
        queue
            .fail(
                &job,
                &AppError::validation_failed("test.persistent_failure"),
            )
            .await
            .expect("fail");
        make_due(app, job_id).await;
    }
}

/// A handler that fails its first call, then succeeds — the transient
/// fault the retry path exists for.
struct FailOnceHandler {
    failed: AtomicBool,
}

impl FailOnceHandler {
    fn new() -> Self {
        Self {
            failed: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl JobHandler for FailOnceHandler {
    fn kind(&self) -> JobKind {
        JobKind::GcBlobs
    }

    async fn handle(&self, _job: &Job) -> AppResult<()> {
        if self.failed.swap(true, Ordering::SeqCst) {
            Ok(())
        } else {
            Err(AppError::validation_failed("test.transient_failure"))
        }
    }
}

#[tokio::test]
async fn prune_thumbnails_enqueue_succeeds() {
    // Regression test for the latent 0012 bug: the `kind` CHECK
    // admitted only six kinds, so the hourly maintenance enqueue of
    // `prune_thumbnails` failed with a CHECK violation and the
    // orphan-thumbnail sweep never ran as a job. Migration 0025
    // widens the CHECK; the enqueue (and a claim) must succeed.
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let queue = JobQueue::new(app.db.clone());
    let id = queue
        .enqueue(JobKind::PruneThumbnails, serde_json::json!({}))
        .await
        .expect("prune_thumbnails must enqueue");
    let claimed = queue.claim_next().await.expect("claim").expect("job due");
    assert_eq!(claimed.id, id);
    assert_eq!(claimed.kind, JobKind::PruneThumbnails);
}

#[tokio::test]
async fn fail_schedules_retry_with_backoff_then_claims_when_due() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let queue = JobQueue::new(app.db.clone());
    let handler = FailOnceHandler::new();
    let id = queue
        .enqueue_owned(JobKind::GcBlobs, serde_json::json!({}), Some("user-owner"))
        .await
        .expect("enqueue");

    // First attempt: the handler fails, so the job goes to `failed`
    // with a retry 30 s out (attempt 1 → 30 s) and the stable message
    // key stored — not the error text.
    let job = queue.claim_next().await.expect("claim").expect("job due");
    assert_eq!(job.attempts, 1);
    assert_eq!(job.max_attempts, 3);
    let err = handler
        .handle(&job)
        .await
        .expect_err("handler must fail once");
    queue.fail(&job, &err).await.expect("fail");
    let state = job_state(&app, &id).await;
    assert_eq!(state.status, "failed");
    assert_eq!(state.attempts, 1);
    assert_eq!(state.max_attempts, 3);
    assert_eq!(state.last_error.as_deref(), Some("test.transient_failure"));
    let next_retry_at = state.next_retry_at.expect("retry must be scheduled");
    let delay_secs = (next_retry_at - now_epoch_ms()) / 1000;
    assert!(
        (25_i64..=35_i64).contains(&delay_secs),
        "attempt-1 backoff must be ~30 s, got {delay_secs} s"
    );

    // Not yet due: the worker must not claim it, and a not-yet-due
    // job must not block due jobs (here: nothing else is queued, so
    // the claim is simply empty).
    assert!(queue.claim_next().await.expect("claim").is_none());

    // Once the retry time passes, the claim succeeds and the second
    // attempt completes the job.
    make_due(&app, &id).await;
    let job = queue.claim_next().await.expect("claim").expect("job due");
    assert_eq!(job.id, id);
    assert_eq!(job.attempts, 2);
    assert_eq!(job.next_retry_at_ms, None);
    handler
        .handle(&job)
        .await
        .expect("handler must succeed now");
    queue.complete(&job.id).await.expect("complete");
    assert_eq!(job_state(&app, &id).await.status, "completed");

    // The endpoint shows the completed job to its owner, with every
    // documented field.
    let (status, body) = call(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/v1/jobs/{id}"),
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], id);
    assert_eq!(body["kind"], "gc_blobs");
    assert_eq!(body["status"], "completed");
    assert_eq!(body["attempts"], 2);
    assert_eq!(body["max_attempts"], 3);
    assert_eq!(body["next_retry_at_ms"], serde_json::Value::Null);
    assert_eq!(body["last_error"], "test.transient_failure");
    assert!(body["created_at_ms"].is_number());
    assert!(body["updated_at_ms"].is_number());
}

#[tokio::test]
async fn second_failure_waits_sixty_seconds_then_third_failure_is_dead() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let queue = JobQueue::new(app.db.clone());
    let id = queue
        .enqueue_owned(JobKind::GcBlobs, serde_json::json!({}), Some("user-owner"))
        .await
        .expect("enqueue");

    // Attempt 1 fails → retry 30 s out.
    let job = queue.claim_next().await.expect("claim").expect("job due");
    queue
        .fail(
            &job,
            &AppError::validation_failed("test.persistent_failure"),
        )
        .await
        .expect("fail");
    let first_retry = job_state(&app, &id).await.next_retry_at.expect("retry set");
    assert!(
        (25_i64..=35_i64).contains(&((first_retry - now_epoch_ms()) / 1000)),
        "attempt-1 backoff must be ~30 s"
    );

    // Attempt 2 fails → retry 60 s out.
    make_due(&app, &id).await;
    let job = queue.claim_next().await.expect("claim").expect("job due");
    assert_eq!(job.attempts, 2);
    queue
        .fail(
            &job,
            &AppError::validation_failed("test.persistent_failure"),
        )
        .await
        .expect("fail");
    let state = job_state(&app, &id).await;
    assert_eq!(state.status, "failed");
    assert_eq!(state.attempts, 2);
    let second_retry = state.next_retry_at.expect("retry set");
    assert!(
        (55_i64..=65_i64).contains(&((second_retry - now_epoch_ms()) / 1000)),
        "attempt-2 backoff must be ~60 s"
    );

    // Attempt 3 fails → dead: no retry scheduled, never claimable
    // again, last error kept.
    make_due(&app, &id).await;
    let job = queue.claim_next().await.expect("claim").expect("job due");
    assert_eq!(job.attempts, 3);
    queue
        .fail(
            &job,
            &AppError::validation_failed("test.persistent_failure"),
        )
        .await
        .expect("fail");
    let state = job_state(&app, &id).await;
    assert_eq!(state.status, "dead");
    assert_eq!(state.attempts, 3);
    assert_eq!(state.max_attempts, 3);
    assert_eq!(state.next_retry_at, None);
    assert_eq!(state.last_error.as_deref(), Some("test.persistent_failure"));
    assert!(queue.claim_next().await.expect("claim").is_none());

    // The endpoint shows the dead job to its owner.
    let (status, body) = call(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/v1/jobs/{id}"),
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "dead");
    assert_eq!(body["last_error"], "test.persistent_failure");
}

#[tokio::test]
async fn job_status_endpoint_is_owner_scoped() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let queue = JobQueue::new(app.db.clone());
    let owned = queue
        .enqueue_owned(JobKind::GcBlobs, serde_json::json!({}), Some("user-owner"))
        .await
        .expect("enqueue owned");
    let system = queue
        .enqueue(JobKind::GcBlobs, serde_json::json!({}))
        .await
        .expect("enqueue system");
    assert_eq!(job_state(&app, &system).await.owner_id, None);

    // The owner sees their own job.
    let (status, _) = call(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/v1/jobs/{owned}"),
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Another user gets 404, not a distinguishable error — no
    // existence oracle.
    let (status, _) = call(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/v1/jobs/{owned}"),
        Some(OTHER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An owner-less system job is 404 for everyone, even its
    // would-be owner.
    let (status, _) = call(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/v1/jobs/{system}"),
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Anonymous callers get 401.
    let (status, _) = call(
        &app.app,
        axum::http::Method::GET,
        &format!("/api/v1/jobs/{owned}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // An unknown id is 404.
    let (status, _) = call(
        &app.app,
        axum::http::Method::GET,
        "/api/v1/jobs/no-such-job",
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn jobs_list_filters_by_status_and_only_shows_the_callers_jobs() {
    let app = stream4_app().await;
    seed_fixture(&app.db).await;
    let queue = JobQueue::new(app.db.clone());
    // Enqueue + drive one job at a time: `claim_next` orders by
    // `COALESCE(next_retry_at, created_at)`, and jobs enqueued within
    // the same millisecond tie-break by id — so with several due jobs
    // queued at once the claim order is not insertion order. Driving
    // each job before the next exists keeps exactly one due job in
    // the queue at every claim.
    let owner_dead = queue
        .enqueue_owned(JobKind::GcBlobs, serde_json::json!({}), Some("user-owner"))
        .await
        .expect("enqueue owner dead");
    drive_to_dead(&app, &queue, &owner_dead, 3).await;
    let other_dead = queue
        .enqueue_owned(JobKind::GcBlobs, serde_json::json!({}), Some("user-other"))
        .await
        .expect("enqueue other dead");
    drive_to_dead(&app, &queue, &other_dead, 3).await;
    let owner_pending = queue
        .enqueue_owned(JobKind::GcBlobs, serde_json::json!({}), Some("user-owner"))
        .await
        .expect("enqueue owner pending");

    // `?status=dead` lists only the caller's dead jobs.
    let (status, body) = call(
        &app.app,
        axum::http::Method::GET,
        "/api/v1/jobs?status=dead",
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], owner_dead);
    assert_eq!(items[0]["status"], "dead");
    assert_eq!(body["next_page_token"], serde_json::Value::Null);

    // Without a filter, the caller sees their own jobs in both
    // states — and never the other user's.
    let (status, body) = call(
        &app.app,
        axum::http::Method::GET,
        "/api/v1/jobs",
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = body["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|item| item["id"].as_str().expect("id string"))
        .collect();
    assert!(ids.contains(&owner_dead.as_str()));
    assert!(ids.contains(&owner_pending.as_str()));
    assert!(!ids.contains(&other_dead.as_str()));

    // An unknown status value is a validation error, never a silent
    // unfiltered list.
    let (status, _) = call(
        &app.app,
        axum::http::Method::GET,
        "/api/v1/jobs?status=bogus",
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
