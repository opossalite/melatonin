//! Library subsystem: metadata parsing, scanning, monitoring, artwork resolution.
//!
//! Everything here is READ-ONLY with respect to the user's files (spec §18).
//! Thumbnails and other derived data go to the cache through `AppFs`.

#![cfg_attr(test, allow(clippy::disallowed_methods))]

pub mod artwork;
pub mod duration;
pub mod metadata;
pub mod regroup;
pub mod scanner;
pub mod watch;
