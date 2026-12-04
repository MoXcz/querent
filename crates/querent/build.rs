//! Embeds the app icon in the Windows executable, as resource 1, which gpui
//! loads for the window and Windows shows in Explorer and the taskbar.

fn main() {
    println!("cargo::rerun-if-changed=assets/icon/querent.ico");
    #[cfg(windows)]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/icon/querent.ico");
        if let Err(error) = resource.compile() {
            println!("cargo::error=could not embed the app icon: {error}");
        }
    }
}
