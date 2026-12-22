//! Puts the icon, the manifest and the version into the program.

use std::env;

fn main() {
    let version = ["MAJOR", "MINOR", "PATCH"].map(|part| {
        let number = env::var(format!("CARGO_PKG_VERSION_{part}")).expect("Cargo sets the version");
        format!("{part}={number}")
    });
    // Only for the program: tests must be able to run without administrator rights.
    embed_resource::compile_for("res/app.rc", ["fast-rammap"], version)
        .manifest_required()
        .expect("the Windows SDK's resource compiler is needed to build this");
}
