fn main() {
    // The executable's icon and version information (Windows only).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon.ico");
        resource.set("ProductName", "Installateur du Liberl News");
        resource.set("FileDescription", "Installateur des patchs français du Liberl News");
        resource.compile().expect("ressources Windows");
        // Windows 7 has no combase.dll (WebView2's bindings import it): loaded on first use only, and
        // video.rs never gets there without it. The same exe thus starts from Windows 7 on.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:combase.dll");
            println!("cargo:rustc-link-arg-bins=delayimp.lib");
        }
    }
}
