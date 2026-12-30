//! Shared library of the daemon, the CLI and the window. It has two sides.
//!
//! Node side (top-level modules): code that runs on the machine that holds the projects,
//! next to its daemon: the on-disk state (`paths`, `store`, `project`, `stats`), agent
//! profiles and roles (`profiles`, `roles`, `budgets`), session-id detection and artifact
//! extraction (`detect`, `extract`) and GitHub (`github`). `menu` (parsing an agent's
//! on-screen menu) has no I/O and sits here too. A local client may read these files
//! directly; what it may write is said in each module.
//!
//! Client side ([`client`]): code that runs wherever a client talks to a daemon, local or
//! remote: typed requests over a socket ([`client::daemon`]), the known remote nodes
//! ([`client::nodes`]) and the SSH tunnel to one of them ([`client::tunnel`]).
//!
//! Rule: node-side modules must not depend on `client`. The client side may use node-side
//! types (the wire carries `store::Assignment`, `project::ProjectSnapshot`, ...).

pub mod acp;
pub mod activity;
pub mod agent;
pub mod backend;
pub mod budgets;
pub mod client;
pub mod command_tracker;
pub mod detect;
pub mod driver;
pub mod extract;
pub mod favicon;
pub mod feed;
pub mod github;
pub mod handoff;
pub mod linear;
pub mod menu;
pub mod paths;
pub mod pipeline;
pub mod policy;
pub mod pricing;
pub mod profiles;
pub mod project;
pub mod project_config;
pub mod roles;
pub mod stats;
pub mod storage;
pub mod store;
pub mod summary;
pub mod time;
pub mod update;
