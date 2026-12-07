fn main() {
    slint_build::compile("ui/app.slint").expect("failed to compile ui/app.slint");

    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/icons/lunatify.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icons/lunatify.ico");
        res.set("ProductName", "Lunatify");
        res.set("FileDescription", "Lunatify");
        res.set("LegalCopyright", "GPL-3.0-only");
        res.compile().expect("failed to embed Windows executable icon");
    }
}
