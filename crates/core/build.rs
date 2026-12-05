//! Resolves the build-time settings (`build_settings.rs`), and compiles
//! every preset file in `presets/` into the crate, so a preset is added by
//! adding its file (`crate::provider::presets`). A vendor sign-in's preset
//! is compiled in only when `RIVER_PILOT_PROVIDER_SIGNIN` names that sign-in.

use std::{env, fmt::Write, fs, path::Path};

mod build_settings;

fn main() {
    let settings = build_settings::emit();
    let sign_ins = &settings["RIVER_PILOT_PROVIDER_SIGNIN"];
    build_settings::sign_in_cfgs(sign_ins);
    presets(sign_ins);
}

fn presets(sign_ins: &str) {
    let directory = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("presets");
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut files: Vec<_> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "toml")
        })
        .collect();
    files.sort();
    let mut source = String::from("&[\n");
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        let id = path.file_stem().unwrap().to_str().unwrap();
        if !build_settings::preset_included(sign_ins, id) {
            continue;
        }
        writeln!(
            source,
            "    ({id:?}, include_str!({:?})),",
            path.display().to_string()
        )
        .unwrap();
    }
    source.push_str("]\n");
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("presets.rs");
    fs::write(out, source).unwrap();
}
