//! The job pipeline: render (Ghostscript, from the PPD) → scripted filters → driver (hpcups).

pub mod copies;
pub mod driver;
pub mod filter;
pub mod impose;
pub mod place;
pub mod proc;
pub mod render;
pub mod sheets;

#[cfg(test)]
mod tests;

/// Test scratch space on disk under target/: page rasters are ~100 MB and /tmp may be a small tmpfs.
#[cfg(test)]
pub(crate) fn tests_tmp() -> tempfile::TempDir {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-tmp");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::tempdir_in(base).unwrap()
}
