//! Embeds the application icon and version details into the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon.ico");
        resource.set("ProductName", "Jewelcase");
        resource.set("FileDescription", "Jewelcase");
        resource
            .compile()
            .expect("embedding the icon failed (is windres from MinGW on the PATH?)");
    }
}
