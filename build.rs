//! Puts the icon and the name into the exe, which is where Windows looks for a pinned app.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("assets/icon.ico").set("ProductName", "Paraglide").set("FileDescription", "Paraglide").set("OriginalFilename", "Paraglide.exe");
        r.compile().expect("could not add the icon");
    }
}
