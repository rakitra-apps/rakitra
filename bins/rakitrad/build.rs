//! Rebuilds when the web UI is built again: a new file in `web/build`
//! is not one the embedding macro already tracks.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../web/build");
}
