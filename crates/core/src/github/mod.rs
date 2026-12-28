//! Live status of GitHub PRs and issues: artifact URLs and the PRs opened from each session's
//! branch, fetched with one batched GitHub GraphQL query per refresh (see
//! `docs/components/github.md` §2–§5). Blocking: call off the UI thread.
//! The token stays in this process's memory: never logged, never written to disk. Read-only,
//! except the two explicit user actions: merging a PR and fetching a CI job log.

mod actions;
mod auth;
mod poller;
mod pr_full;
mod query;
mod queue;
mod review;
mod status;
mod target;

pub use actions::{
    ci_log, detail_query, job_log, log_tail, merge, merge_method, merge_mutation, parse_detail,
    pr_detail, CiLog, PrDetail,
};
pub use auth::{connect, fetch, token_from, Client, Fetched, Problem, SOURCES};
pub use poller::{client, invalidate, poll, poll_with_changed, Poller, View, Viewer};
pub use pr_full::{
    cap_patch, job_log_tail, overview_query, parse_overview, pr_overview, rest_file_diff,
    PrCheckRun, PrComment, PrCommit, PrFileDiff, PrFileEntry, PrImageDiff, PrLabel, PrOverview,
    PrReview, PrThread, MAX_PATCH_BYTES,
};
pub use query::{
    cache_path, load_cache, parse_response, plan, queries, save_cache, Cache, Entry, Rate,
    MAX_ALIASES, RATE_FLOOR,
};
pub use queue::{list_open_issues, list_open_prs, Queue, QueueIssue, QueuePr, MAX_ITEMS};
pub use review::{build_mutation, pr_action, PendingThread, PrAction};
pub use status::{
    classify, parse, summarize, Checks, Class, Group, Relation, Review, ReviewBy, State, Status,
    Summary,
};
pub use target::{branch_of, git_dot, parse_remote, repo_of, short_ref, Target};
