fn main() {
	println!("cargo:rerun-if-env-changed=TEAS_BUILD_LABEL");
	println!("cargo:rerun-if-env-changed=TEAS_BUILD_COMMIT");
	println!("cargo:rerun-if-env-changed=TEAS_UPDATE_REPO");
	// Pick the widget style that looks most at home on each platform.
	let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
	let style = match target_os.as_str() {
		"macos" | "ios" => "cupertino",
		"android" => "material",
		_ => "fluent",
	};
	let config = slint_build::CompilerConfiguration::new().with_style(style.into());
	slint_build::compile_with_config("ui/app.slint", config).expect("Slint build failed");
}
