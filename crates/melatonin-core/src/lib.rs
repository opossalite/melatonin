//! Melatonin core: platform-independent, I/O-light logic shared by every subsystem.
//!
//! Nothing in this crate depends on GTK, GStreamer, SQLite or the network.
//! Filesystem MUTATION is only allowed through [`fs_safety::AppFs`] (spec §18).

// Test fixtures may create files freely.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod artwork;
pub mod cache;
pub mod config;
pub mod config_migrate;
pub mod edit_session;
pub mod fs_safety;
pub mod grouping;
pub mod issues;
pub mod lyrics;
pub mod m3u;
pub mod model;
pub mod numbering;
pub mod paths;
pub mod profile;
pub mod queue;
pub mod replaygain;
pub mod search;
pub mod tag_labels;
pub mod tagedit;
pub mod tagmodel;
pub mod text;
pub mod theme;
pub mod verify_model;
