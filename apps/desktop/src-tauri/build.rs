//! Tauri's build step, and the vendor sign-ins this build offers
//! (`RIVER_PILOT_PROVIDER_SIGNIN`, resolved as river-pilot-core resolves it), so the
//! desktop's own commands for a sign-in exist only where the core has it.

#[path = "../../../crates/core/build_settings.rs"]
#[expect(
    dead_code,
    reason = "the desktop reads only the sign-ins; river-pilot-core's build compiles the presets"
)]
mod build_settings;

const WINDOWS_COMMON_CONTROLS_MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
</assembly>
"#;

fn main() {
    let settings = build_settings::emit();
    build_settings::sign_in_cfgs(&settings["RIVER_PILOT_PROVIDER_SIGNIN"]);
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // `tauri_build` embeds the Common Controls v6 manifest into `bin` targets
        // only (`rustc-link-arg-bins`), leaving `--lib` unit test binaries without
        // it and failing at loader startup with `0xc0000139` (`STATUS_ENTRYPOINT_NOT_FOUND`).
        // Omit the manifest from `resource.lib` and embed the identical manifest
        // via MSVC `/MANIFESTINPUT:` across binaries and test harnesses alike.
        tauri_build::try_build(
            tauri_build::Attributes::new()
                .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest()),
        )
        .expect("failed to run tauri-build");
        let manifest =
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR set by Cargo"))
                .join("common-controls.manifest");
        std::fs::write(&manifest, WINDOWS_COMMON_CONTROLS_MANIFEST)
            .expect("write Windows Common Controls manifest");
        println!("cargo::rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo::rustc-link-arg=/MANIFESTINPUT:{}",
            manifest.display()
        );
    } else {
        tauri_build::build();
    }
}
