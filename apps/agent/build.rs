fn main() {
    // ssc-audio (ScreenCaptureKit) links a Swift bridge that needs the Swift runtime at load
    // time; without this rpath the binary fails to launch with a dyld error.
    // `tests/launch.rs` runs the built binary to check it.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
    // Every app command is listed, so each window gets only the commands its capability grants
    // (without a manifest Tauri lets every window call every command). The settings window gets
    // the settings commands (`capabilities/default.json`), the overlay only `overlay_action`.
    // `tests/security_ipc.rs` checks this list against the invoke handler.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
        "get_state",
        "save_config",
        "set_secret",
        "get_about_me",
        "set_about_me",
        "list_profiles",
        "put_profile",
        "list_docs",
        "upload_doc",
        "delete_doc",
        "list_instructions",
        "add_instruction_text",
        "add_instruction_file",
        "set_instruction_active",
        "update_instruction",
        "delete_instruction",
        "toggle_capture",
        "answer_now",
        "begin_pairing",
        "unpair",
        "debug_stats",
        "permission_checklist",
        "request_permission",
        "set_overlay",
        "toggle_overlay",
        "overlay_action",
        "list_scripts",
        "get_script",
        "add_script_text",
        "add_script_file",
        "import_script_media",
        "update_script",
        "delete_script",
        "set_script_spoken",
        "prompter_open",
    ])))
    .expect("tauri build");
}
