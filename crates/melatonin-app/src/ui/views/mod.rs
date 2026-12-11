//! The pages shown in the content area. Each `build` returns a [`Page`](super::router::Page).

pub mod album_detail;
pub mod albums;

use adw::prelude::*;

use super::router::Page;

/// A page that is not written yet.
pub fn placeholder(title: &str) -> Page {
    let w = adw::StatusPage::builder()
        .title(title)
        .description("Not implemented yet")
        .build();
    Page {
        widget: w.upcast(),
        scroll: None,
    }
}
