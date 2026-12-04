// `sqlx::migrate!` embeds the migrations at build time; this rebuilds the
// crate when a file is added to the folder, not only when one changes.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
