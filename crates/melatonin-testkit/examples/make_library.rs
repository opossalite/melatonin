//! `cargo run -p melatonin-testkit --example make_library -- <dir>`: write the fixture library
//! into `<dir>` (for trying the app by hand, never inside a real music folder).
fn main() {
    let dir = std::env::args().nth(1).expect("usage: make_library <dir>");
    let lib = melatonin_testkit::build_library(std::path::Path::new(&dir));
    println!("fixture library written to {}", lib.root.display());
}
