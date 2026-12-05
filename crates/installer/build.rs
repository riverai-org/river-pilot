//! Embeds a release's third-party notices (`src/notices.rs`): the file
//! `RIVER_PILOT_THIRD_PARTY_NOTICES` names, which the release scripts write with
//! scripts/third-party-notices.py before they build, or nothing.

use std::{env, fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-env-changed=RIVER_PILOT_THIRD_PARTY_NOTICES");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"))
        .join("THIRD-PARTY-NOTICES.txt");
    let notices =
        match env::var_os("RIVER_PILOT_THIRD_PARTY_NOTICES").filter(|path| !path.is_empty()) {
            Some(path) => {
                let path = PathBuf::from(path);
                println!("cargo::rerun-if-changed={}", path.display());
                let text = fs::read_to_string(&path).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!(
                            "reading RIVER_PILOT_THIRD_PARTY_NOTICES {}: {error}",
                            path.display()
                        ),
                    )
                })?;
                if text.trim().is_empty() {
                    return Err(io::Error::other(format!(
                        "RIVER_PILOT_THIRD_PARTY_NOTICES {} is empty",
                        path.display()
                    )));
                }
                text
            }
            None => String::new(),
        };
    // Rewritten only when it changes, so an unchanged file rebuilds nothing.
    if fs::read_to_string(&out).ok().as_deref() != Some(notices.as_str()) {
        fs::write(&out, notices)?;
    }
    Ok(())
}
