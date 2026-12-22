//! Rebuild when the web app's build output changes: rust-embed embeds `web/dist`, but cargo
//! only tracks Rust sources, so after `npm run build` alone the old app would stay in the binary.
fn main() {
    println!("cargo:rerun-if-changed=../../web/dist");
    println!("cargo:rerun-if-changed=build.rs");
}
