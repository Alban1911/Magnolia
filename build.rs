fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/magnolia.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/magnolia.ico");
        res.set("ProductName", "Magnolia");
        res.set("FileDescription", "Magnolia — League of Legends Mod Manager");
        res.compile().expect("failed to embed Windows icon resource");
    }
}
