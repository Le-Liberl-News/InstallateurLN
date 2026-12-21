fn main() {
    // The executable's icon and version information (Windows only).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon.ico");
        resource.set("ProductName", "Installateur du Liberl News");
        resource.set("FileDescription", "Installateur des patchs français du Liberl News");
        // As the user, never as administrator: without it Windows takes a 32-bit "Installateur….exe" for a
        // setup, asks for elevation (an update could not restart it) and redirects its writes.
        resource.set_manifest(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#,
        );
        resource.compile().expect("ressources Windows");
        // Windows 7 has no combase.dll (WebView2's bindings import it): loaded on first use only, and
        // video.rs never gets there without it. The same exe thus starts from Windows 7 on.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:combase.dll");
            println!("cargo:rustc-link-arg-bins=delayimp.lib");
        }
        // The Windows exe is 32-bit, for Windows XP and later: YY-Thunks (YY_Thunks_for_WinXP.obj, path in
        // YY_THUNKS_OBJ, see build.yml) gives what XP and Vista lack, and the header says XP's version.
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86") && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rerun-if-env-changed=YY_THUNKS_OBJ");
            let thunks = std::env::var("YY_THUNKS_OBJ").expect("YY_THUNKS_OBJ : chemin de YY_Thunks_for_WinXP.obj");
            println!("cargo:rustc-link-arg-bins={thunks}");
            println!("cargo:rustc-link-arg-bins=/SUBSYSTEM:WINDOWS,5.01");
            // XP lacks a few of their functions, only used by the trailer (not tried there): on first use.
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:shell32.dll");
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:shlwapi.dll");
        }
    }
}
