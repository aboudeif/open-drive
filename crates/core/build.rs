//! Build script: tell Cargo to re-run the build when the embedded
//! migrations change, so a new migration file alone (no Rust change)
//! still triggers a rebuild (sqlx docs, `migrate!` recompilation note).
fn main() {
    println!("cargo:rerun-if-changed=../../migrations");
}
