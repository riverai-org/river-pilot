// The spawn and kill ban, and the reset rule beside it
// (`crates/core/clippy.toml`): a module that changes the disk outside the
// reset paths takes an exception for `clippy::disallowed_methods` in its own
// file, and the spawn types stay refused there (`clippy::disallowed_types`). Tests
// start programs and change the disk directly.
#![cfg_attr(
    all(test, windows),
    allow(
        dead_code,
        unused_imports,
        reason = "Unix-only test hooks whose test suites are gated under #[cfg(all(test, unix))]"
    )
)]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "tests start programs and change the disk directly"
    )
)]

pub mod account_search;
#[cfg(test)]
mod account_search_tests;
pub mod action;
#[cfg(test)]
mod action_tests;
pub mod agent;
#[cfg(test)]
mod agent_tests;
pub mod analytics;
#[cfg(test)]
mod analytics_tests;
#[cfg(test)]
mod answers_tests;
pub mod api_keys;
pub mod app;
#[cfg(test)]
mod approval_grant_tests;
pub mod artifact_shares;
#[cfg(test)]
mod artifact_shares_public_core_tests;
#[cfg(test)]
mod artifact_shares_tests;
#[cfg(test)]
mod background_replies_tests;
pub mod badge;
#[cfg(test)]
mod big_host_load_tests;
pub mod board;
#[cfg(test)]
mod board_tests;
pub mod briefs;
#[cfg(test)]
mod briefs_tests;
/// ChatGPT sign-in, in a build whose `RIVER_PILOT_PROVIDER_SIGNIN` names `openai`
/// (`build_settings.rs`).
#[cfg(river_pilot_chatgpt_sign_in)]
pub mod chatgpt;
pub mod client_view;
pub mod compose;
#[cfg(all(test, unix))]
mod compose_tests;
pub mod config;
#[cfg(all(test, unix))]
mod config_tests;
pub mod credentials;
#[cfg(all(test, unix))]
mod credentials_tests;
pub mod cursor_import;
pub mod daily;
#[cfg(all(test, unix))]
mod daily_tests;
pub mod delegation;
#[cfg(test)]
mod delegation_tests;
#[cfg(test)]
mod delete_tests;
pub(crate) mod dir_watch;
pub mod errors;
#[cfg(all(test, unix))]
mod errors_tests;
pub mod events_archive;
#[cfg(test)]
mod events_archive_tests;
pub mod files;
#[cfg(all(test, unix))]
mod files_tests;
#[cfg(test)]
mod first_run_tests;
pub mod flavor;
#[cfg(unix)]
pub(crate) mod folder_watch;
#[cfg(windows)]
#[path = "folder_watch_windows.rs"]
pub(crate) mod folder_watch;
pub mod fork;
#[cfg(test)]
mod fork_tests;
pub mod gateway;
#[cfg(test)]
mod gateway_tests;
pub mod git;
mod github_cli;
pub mod github_commits;
#[cfg(test)]
mod github_commits_tests;
pub mod github_files;
#[cfg(test)]
mod github_files_tests;
pub mod github_repositories;
#[cfg(test)]
mod github_repositories_tests;
pub mod handoff;
#[cfg(test)]
mod handoff_tests;
#[cfg(test)]
mod hardening_tests;
pub mod host_exec;
#[cfg(all(test, unix))]
mod host_exec_tests;
pub mod host_install;
#[cfg(test)]
mod host_install_tests;
pub mod hosted_search;
#[cfg(test)]
mod hosted_search_tests;
pub(crate) mod http_body;
#[cfg(test)]
mod http_body_tests;
pub mod image_metadata;
#[cfg(test)]
mod image_metadata_tests;
pub mod instance;
pub mod instructions;
#[cfg(all(test, unix))]
mod instructions_tests;
#[cfg(test)]
mod ios_fixtures_tests;
pub mod iroh_hosts;
#[cfg(all(test, unix))]
mod iroh_hosts_tests;
pub mod iroh_key;
#[cfg(all(test, unix))]
mod iroh_key_tests;
pub mod item_pages;
#[cfg(test)]
mod item_pages_tests;
pub(crate) mod journal;
#[cfg(test)]
mod journal_tests;
pub mod keep_awake;
#[cfg(all(test, unix))]
mod keep_awake_tests;
pub mod keybindings;
#[cfg(test)]
mod keybindings_tests;
pub mod launch_offer;
#[cfg(test)]
mod launch_offer_tests;
pub mod legacy;
#[cfg(test)]
mod legacy_tests;
pub mod link;
#[cfg(all(test, unix))]
mod link_tests;
pub mod linked_sign_in;
#[cfg(test)]
mod live_running_tests;
pub mod local_history;
#[cfg(all(test, unix))]
mod local_history_tests;
pub mod log;
#[cfg(test)]
mod log_tests;
pub mod loopback;
pub mod low_disk;
#[cfg(test)]
mod low_disk_tests;
pub mod machine;
pub mod machine_memory;
#[cfg(test)]
mod machine_memory_tests;
pub mod made_images;
#[cfg(test)]
mod made_images_tests;
pub mod markdown_images;
#[cfg(test)]
mod markdown_images_tests;
pub mod memory;
pub mod memory_agent;
pub mod memory_dream;
#[cfg(test)]
mod memory_scenario_tests;
#[cfg(all(test, unix))]
mod memory_tests;
pub mod mentions;
#[cfg(test)]
mod mentions_tests;
pub mod message;
#[cfg(test)]
mod message_tests;
#[cfg(test)]
mod meta_tests;
pub mod migrate;
pub mod mobile_dashboard;
#[cfg(test)]
mod mobile_dashboard_tests;
pub mod mobile_needs;
#[cfg(test)]
mod mobile_needs_tests;
pub mod model;
pub mod modules;
pub mod needs_human;
#[cfg(test)]
mod needs_human_tests;
pub mod staff;
#[cfg(test)]
mod staff_tests;
// Network namespaces are Linux's.
#[cfg(test)]
mod form_tests;
pub(crate) mod hosted_relays;
#[cfg(test)]
mod hosted_relays_tests;
#[cfg(all(test, target_os = "linux"))]
mod netns_tests;
mod next_message;
pub mod notification_text;
pub mod notify;
#[cfg(test)]
mod notify_tests;
pub mod nudge;
#[cfg(test)]
mod nudge_tests;
pub mod oauth;
pub mod open_files;
#[cfg(test)]
mod open_files_tests;
#[cfg(test)]
mod own_credentials_tests;
pub mod page_storage;
#[cfg(test)]
mod peer_answer_tests;
pub mod peer_reads;
#[cfg(test)]
mod peer_reads_tests;
pub mod peer_rows;
#[cfg(test)]
mod peer_rows_tests;
#[cfg(test)]
mod peer_search_tests;
#[cfg(test)]
mod peer_unread_tests;
pub mod peers;
#[cfg(test)]
mod peers_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod persist_tests;
pub mod phone_approval;
#[cfg(test)]
mod phone_approval_tests;
pub mod phone_endpoint;
pub mod phone_feed;
#[cfg(test)]
mod phone_feed_tests;
pub mod phone_identity;
#[cfg(all(test, unix))]
mod phone_identity_tests;
pub mod phone_iroh;
#[cfg(test)]
mod phone_iroh_tests;
pub mod phone_pairing;
#[cfg(test)]
mod phone_pairing_tests;
pub(crate) mod phone_server;
#[cfg(test)]
mod phone_server_tests;
pub mod phones;
#[cfg(test)]
mod phones_live_tests;
#[cfg(test)]
mod phones_tests;
#[cfg(test)]
mod pin_tests;
pub mod placement_undo;
#[cfg(test)]
mod placement_undo_tests;
pub mod plans;
#[cfg(test)]
mod plans_tests;
pub mod pr;
#[cfg(test)]
mod pr_index_fixture_tests;
pub mod pr_mentions;
#[cfg(test)]
mod pr_mentions_tests;
pub mod pr_poller;
#[cfg(test)]
mod pr_poller_tests;
pub mod pr_report;
#[cfg(test)]
mod pr_report_tests;
#[cfg(test)]
mod pr_tests;
pub(crate) mod private_file;
pub mod process;
#[cfg(test)]
mod process_tests;
pub mod project;
pub mod projector;
#[cfg(test)]
mod projector_tests;
#[cfg(test)]
mod prompt_cache_tests;
pub mod provider;
pub mod provider_billing;
pub mod provider_billing_controls;
#[cfg(test)]
mod provider_billing_controls_tests;
#[cfg(test)]
mod provider_billing_tests;
pub mod provider_limits;
#[cfg(test)]
mod provider_limits_tests;
pub mod provider_referral;
#[cfg(test)]
mod provider_referral_tests;
pub mod provider_wallet;
#[cfg(test)]
mod provider_wallet_tests;
pub mod providers;
pub mod purge;
#[cfg(test)]
mod purge_tests;
pub mod questions;
#[cfg(test)]
mod questions_tests;
pub mod queue;
pub mod receipts;
pub mod records;
#[cfg(test)]
mod records_tests;
pub mod redact;
pub mod remote_control;
#[cfg(test)]
mod remote_control_tests;
#[cfg(test)]
mod remote_sync_scale_tests;
#[cfg(test)]
mod reopen_tests;
#[cfg(test)]
mod replay_tests;
pub mod replica;
#[cfg(test)]
mod replica_tests;
pub mod reply_delta;
#[cfg(test)]
mod reply_delta_tests;
pub mod repo_urls;
#[cfg(test)]
mod repo_urls_tests;
mod reset_fs;
#[cfg(test)]
mod reviewer_tests;
pub(crate) mod saved_listing;
mod saved_session;
pub mod script_event;
#[cfg(test)]
mod script_event_tests;
pub mod search;
#[cfg(test)]
mod search_tests;
pub mod session;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod set_parent_tests;
pub mod share_byo;
#[cfg(test)]
mod share_byo_tests;
pub mod share_github;
#[cfg(test)]
mod share_github_tests;
pub(crate) mod share_image_files;
#[cfg(test)]
mod share_image_files_tests;
pub(crate) mod share_paths;
#[cfg(test)]
mod share_paths_tests;
pub mod share_public;
#[cfg(test)]
mod share_public_tests;
pub mod sharing;
#[cfg(all(test, unix))]
mod sharing_tests;
pub mod simulator;
pub mod sleep;
#[cfg(test)]
mod sleep_tests;
pub mod snapshot;
#[cfg(all(test, unix))]
mod snapshot_tests;
pub mod ssh;
pub mod ssh_config;
#[cfg(test)]
mod ssh_config_tests;
pub mod ssh_iroh;
#[cfg(test)]
mod ssh_iroh_tests;
#[cfg(all(test, unix))]
mod ssh_tests;
#[cfg(test)]
mod startup_query_tests;
pub mod state;
#[cfg(test)]
mod state_tests;
pub mod status_board;
#[cfg(test)]
mod status_board_tests;
#[cfg(test)]
mod steer_tests;
#[cfg(test)]
mod stop_all_tests;
pub mod store;
pub mod store_lock;
#[cfg(test)]
mod store_lock_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod streaming_cadence_tests;
pub mod style;
pub mod sync;
#[cfg(test)]
mod sync_tests;
pub mod team_sharing;
#[cfg(test)]
pub(crate) mod test_hooks;
#[cfg(test)]
mod test_process;
pub mod thread_answers;
#[cfg(test)]
mod thread_answers_tests;
pub mod thread_diff;
#[cfg(test)]
mod thread_diff_tests;
pub mod thread_refs;
#[cfg(test)]
mod thread_trace_tests;
pub mod title;
#[cfg(all(test, unix))]
mod tmpdir_tests;
pub mod tools;
#[cfg(test)]
mod tools_tests;
pub mod turn_rows;
#[cfg(test)]
mod turn_rows_tests;
pub mod turns;
#[cfg(test)]
mod turns_tests;
pub mod update_setting;
#[cfg(all(test, unix))]
mod update_setting_tests;
pub mod user_context;
#[cfg(all(test, unix))]
mod user_context_tests;
#[cfg(test)]
mod video_tests;
pub mod waiting;
#[cfg(test)]
mod waiting_tests;
pub mod warp_budgets;
#[cfg(test)]
mod warp_budgets_tests;
pub mod warps;
#[cfg(test)]
mod warps_tests;
pub mod web_search;
#[cfg(all(test, unix))]
mod web_search_tests;
#[cfg(all(test, windows))]
mod windows_no_console_tests;
pub mod workflow;
#[cfg(test)]
mod workflow_tests;
pub mod worktree_cleanup;
#[cfg(all(test, unix))]
mod worktree_cleanup_tests;
