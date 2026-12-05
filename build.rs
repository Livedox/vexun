use std::fs;
use std::path::Path;

fn has_translations(dir: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .path()
            .join("LC_MESSAGES")
            .join("vexun.po")
            .is_file()
    })
}

fn main() {
    let mut config = slint_build::CompilerConfiguration::new();

    if Path::new("translations").exists() && has_translations("translations") {
        config = config.with_bundled_translations("translations");
    }

    slint_build::compile_with_config("ui/main.slint", config).unwrap();

    #[cfg(target_os = "windows")]
    {
        println!("cargo:rustc-link-lib=strmiids");
        println!("cargo:rustc-link-lib=mfuuid");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "windows" {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("./assets/icon.ico");
        res.compile().unwrap();
    }
    
}